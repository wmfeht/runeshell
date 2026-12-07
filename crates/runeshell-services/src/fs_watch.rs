//! `notify` (`inotify`) file & directory watcher with ancestor fallback and async debouncing.
//!
//! Watching parent directories (or nearest existing ancestors) rather than individual inodes ensures
//! atomic temp-file + rename saves (like [`crate::config::ShellConfig::save_atomic`]) and symlink
//! swaps (like Omarchy live theme switching) are detected reliably with ~0% idle CPU.

use std::collections::BTreeMap;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::mpsc;

use crate::ServiceError;

#[cfg(test)]
mod tests;

/// Default quiet-window debounce applied to filesystem event bursts.
pub const DEFAULT_DEBOUNCE: Duration = Duration::from_millis(50);

/// Describes a target path to watch for modifications, creations, removals, or atomic renames.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatchTarget {
    pub path: PathBuf,
    pub is_dir: bool,
}

impl WatchTarget {
    /// Creates a watch target for a single file (survives atomic rename via parent dir watch).
    #[must_use]
    pub fn file(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            is_dir: false,
        }
    }

    /// Creates a watch target for a directory and its immediate children.
    #[must_use]
    pub fn dir(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            is_dir: true,
        }
    }

    /// Returns the directory that should be registered with `inotify`, falling back to the nearest
    /// existing ancestor if the target does not exist yet.
    #[must_use]
    pub fn watch_dir(&self) -> Option<PathBuf> {
        let preferred = if self.is_dir {
            self.path.as_path()
        } else {
            self.path.parent()?
        };
        nearest_existing_dir(preferred)
    }

    /// Returns `true` if `event_path` could affect this target (including symlink/parent creation
    /// when the target does not exist yet).
    #[must_use]
    pub fn matches_path(&self, event_path: &Path) -> bool {
        if event_path == self.path {
            return true;
        }
        if self.is_dir {
            if event_path.starts_with(&self.path) {
                return true;
            }
            // Catch creation/swap of the target directory itself or a missing parent directory.
            if self.path.starts_with(event_path) {
                return true;
            }
        } else {
            // Catch creation of a missing parent directory along the way to the target file.
            if self.path.starts_with(event_path) {
                return true;
            }
        }
        false
    }
}

/// Handle keeping an active `notify` watcher alive until dropped.
pub struct WatchGuard {
    task: tokio::task::JoinHandle<()>,
}

impl Drop for WatchGuard {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Spawns a debounced `notify` watcher on `runtime` for `targets`.
///
/// Whenever any relevant path changes (file write, atomic rename, symlink swap, or directory
/// creation), `on_change` is invoked once after `debounce` quiet time on a blocking pool thread
/// so callers can perform synchronous file reads without blocking Tokio worker threads.
///
/// Missing target paths gracefully fall back to watching their nearest existing ancestor
/// directory, automatically promoting watches as missing subdirectories appear.
///
/// # Errors
/// Returns [`ServiceError::Watch`] if the OS watcher cannot be initialized.
pub fn spawn_debounced_watcher(
    runtime: &tokio::runtime::Handle,
    targets: Vec<WatchTarget>,
    debounce: Duration,
    running: Arc<AtomicBool>,
    on_change: impl Fn() + Send + Sync + 'static,
) -> Result<WatchGuard, ServiceError> {
    let (tx, mut rx) = mpsc::unbounded_channel::<Vec<PathBuf>>();
    let targets_for_cb = targets.clone();

    let mut watcher = notify::recommended_watcher(move |res: notify::Result<Event>| match res {
        Ok(event) => {
            if !is_actionable_event_kind(&event.kind) {
                return;
            }
            if event.paths.is_empty()
                || event
                    .paths
                    .iter()
                    .any(|p| targets_for_cb.iter().any(|t| t.matches_path(p)))
            {
                let _ = tx.send(event.paths);
            }
        }
        Err(err) => {
            tracing::debug!(error = %err, "filesystem watcher reported error");
        }
    })
    .map_err(|err| ServiceError::Watch(err.to_string()))?;

    let mut watched_dirs: BTreeMap<PathBuf, (u64, u64)> = BTreeMap::new();
    sync_watches(&mut watcher, &targets, &mut watched_dirs);

    let on_change = Arc::new(on_change);
    let rt_for_blocking = runtime.clone();
    let task = runtime.spawn(async move {
        let mut watcher = watcher;
        let mut watched_dirs = watched_dirs;
        let mut pending = false;
        let sleep = tokio::time::sleep(Duration::from_secs(3600));
        tokio::pin!(sleep);

        loop {
            if !running.load(Ordering::Acquire) {
                break;
            }
            tokio::select! {
                msg = rx.recv() => {
                    match msg {
                        Some(_paths) => {
                            // Promote ancestor watches if any missing target directories appeared.
                            sync_watches(&mut watcher, &targets, &mut watched_dirs);
                            pending = true;
                            sleep.as_mut().reset(tokio::time::Instant::now() + debounce);
                        }
                        None => break,
                    }
                }
                () = &mut sleep, if pending => {
                    pending = false;
                    if !running.load(Ordering::Acquire) {
                        break;
                    }
                    let cb = Arc::clone(&on_change);
                    let _ = rt_for_blocking.spawn_blocking(move || cb()).await;
                }
            }
        }
        drop(watcher);
    });

    Ok(WatchGuard { task })
}

/// Resolves the watch targets for Omarchy live theming (`current/`, `current/theme/`, and
/// `current/theme/colors.toml`).
#[must_use]
pub fn theme_watch_targets(current_dir: &Path) -> Vec<WatchTarget> {
    theme_watch_targets_with_settings(current_dir, None)
}

/// Resolves the watch targets for Omarchy live theming plus an optional launcher `settings.toml`
/// path so edits to appearance settings reload [`crate::ShellTheme`] live.
#[must_use]
pub fn theme_watch_targets_with_settings(
    current_dir: &Path,
    settings_path: Option<&Path>,
) -> Vec<WatchTarget> {
    let mut targets = vec![
        WatchTarget::dir(current_dir.to_path_buf()),
        WatchTarget::dir(current_dir.join("theme")),
        WatchTarget::file(current_dir.join("theme.name")),
        WatchTarget::file(current_dir.join("theme/colors.toml")),
    ];
    if let Some(path) = settings_path {
        targets.push(WatchTarget::file(path.to_path_buf()));
    }
    targets
}

/// Resolves the watch targets for `shell.json` and `shell.toml` config files.
#[must_use]
pub fn config_watch_targets(paths: &[PathBuf]) -> Vec<WatchTarget> {
    paths.iter().cloned().map(WatchTarget::file).collect()
}

/// Resolves the watch targets for theme & background catalog directories (`user_themes_dir`,
/// `system_themes_dir`, and `user_backgrounds_dir`).
#[must_use]
pub fn theme_catalog_watch_targets(
    paths: &crate::theme_catalog::ThemeCatalogPaths,
) -> Vec<WatchTarget> {
    vec![
        WatchTarget::dir(paths.user_themes_dir.clone()),
        WatchTarget::dir(paths.system_themes_dir.clone()),
        WatchTarget::dir(paths.user_backgrounds_dir.clone()),
    ]
}

fn sync_watches(
    watcher: &mut RecommendedWatcher,
    targets: &[WatchTarget],
    watched_dirs: &mut BTreeMap<PathBuf, (u64, u64)>,
) {
    // Prune any previously watched paths that vanished or changed inode (symlink swap / recreate).
    let stale_paths: Vec<PathBuf> = watched_dirs
        .iter()
        .filter_map(|(dir, &recorded_id)| match dir_identity(dir) {
            Some(current_id) if current_id == recorded_id => None,
            _ => Some(dir.clone()),
        })
        .collect();
    for dir in stale_paths {
        let _ = watcher.unwatch(&dir);
        watched_dirs.remove(&dir);
    }

    for target in targets {
        let Some(dir) = target.watch_dir() else {
            continue;
        };
        let Some(current_id) = dir_identity(&dir) else {
            continue;
        };
        if watched_dirs.get(&dir) == Some(&current_id) {
            continue;
        }
        if watched_dirs.remove(&dir).is_some() {
            let _ = watcher.unwatch(&dir);
        }
        match watcher.watch(&dir, RecursiveMode::NonRecursive) {
            Ok(()) => {
                watched_dirs.insert(dir, current_id);
            }
            Err(err) => {
                tracing::debug!(
                    dir = %dir.display(),
                    error = %err,
                    "skipping unwatchable directory"
                );
            }
        }
    }
}

#[cfg(unix)]
fn dir_identity(dir: &Path) -> Option<(u64, u64)> {
    let meta = std::fs::metadata(dir).ok()?;
    meta.is_dir().then(|| (meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
fn dir_identity(dir: &Path) -> Option<(u64, u64)> {
    std::fs::metadata(dir)
        .ok()
        .filter(|meta| meta.is_dir())
        .map(|_| (0, 0))
}

fn nearest_existing_dir(start: &Path) -> Option<PathBuf> {
    let mut cursor = Some(start);
    while let Some(dir) = cursor {
        if dir.is_dir() {
            return Some(dir.to_path_buf());
        }
        cursor = dir.parent();
    }
    None
}

fn is_actionable_event_kind(kind: &EventKind) -> bool {
    matches!(
        kind,
        EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_) | EventKind::Any
    )
}
