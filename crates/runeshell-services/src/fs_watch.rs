//! `notify` (`inotify`) file & directory watcher with ancestor fallback and async debouncing.
//!
//! Watching parent directories (or nearest existing ancestors) rather than individual inodes ensures
//! atomic temp-file + rename saves (like [`crate::config::ShellConfig::save_atomic`]) and symlink
//! swaps (like Omarchy live theme switching) are detected reliably with ~0% idle CPU.

use std::collections::{HashMap, HashSet};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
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

struct DispatchEntry {
    targets: Vec<WatchTarget>,
    tx: mpsc::UnboundedSender<Vec<PathBuf>>,
}

struct DirWatchEntry {
    ref_count: usize,
    identity: (u64, u64),
}

struct WatchState {
    watcher: RecommendedWatcher,
    dir_watches: HashMap<PathBuf, DirWatchEntry>,
    sub_dirs: HashMap<u64, (Vec<WatchTarget>, HashSet<PathBuf>)>,
}

/// Process-wide shared `notify` multiplexer holding a single OS watcher thread and ref-counted
/// directory watches across all active [`WatchGuard`] subscriptions.
struct SharedNotifyMux {
    #[cfg(test)]
    mux_id: u64,
    next_sub_id: AtomicU64,
    subscribers: Arc<Mutex<HashMap<u64, DispatchEntry>>>,
    watch_state: Mutex<WatchState>,
}

impl SharedNotifyMux {
    fn new() -> Result<Self, ServiceError> {
        let subscribers: Arc<Mutex<HashMap<u64, DispatchEntry>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let weak_subs = Arc::downgrade(&subscribers);
        let watcher = notify::recommended_watcher(move |res: notify::Result<Event>| match res {
            Ok(event) => {
                if !is_actionable_event_kind(&event.kind) {
                    return;
                }
                let Some(subs) = weak_subs.upgrade() else {
                    return;
                };
                let guard = subs
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                for sub in guard.values() {
                    if event.paths.is_empty()
                        || event
                            .paths
                            .iter()
                            .any(|p| sub.targets.iter().any(|t| t.matches_path(p)))
                    {
                        let _ = sub.tx.send(event.paths.clone());
                    }
                }
            }
            Err(err) => {
                tracing::debug!(error = %err, "filesystem watcher reported error");
            }
        })
        .map_err(|err| ServiceError::Watch(err.to_string()))?;

        #[cfg(test)]
        static NEXT_MUX_ID: AtomicU64 = AtomicU64::new(1);

        Ok(Self {
            #[cfg(test)]
            mux_id: NEXT_MUX_ID.fetch_add(1, Ordering::Relaxed),
            next_sub_id: AtomicU64::new(1),
            subscribers,
            watch_state: Mutex::new(WatchState {
                watcher,
                dir_watches: HashMap::new(),
                sub_dirs: HashMap::new(),
            }),
        })
    }

    fn subscribe(&self, targets: Vec<WatchTarget>, tx: mpsc::UnboundedSender<Vec<PathBuf>>) -> u64 {
        let sub_id = self.next_sub_id.fetch_add(1, Ordering::Relaxed);
        {
            let mut subs = self
                .subscribers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            subs.insert(
                sub_id,
                DispatchEntry {
                    targets: targets.clone(),
                    tx,
                },
            );
        }
        {
            let mut state = self
                .watch_state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let desired = desired_dirs(&targets);
            let mut watched = HashSet::with_capacity(desired.len());
            for (dir, identity) in desired {
                if acquire_dir_watch(&mut state, dir.clone(), identity) {
                    watched.insert(dir);
                }
            }
            state.sub_dirs.insert(sub_id, (targets, watched));
        }
        sub_id
    }

    fn unsubscribe(&self, sub_id: u64) {
        {
            let mut subs = self
                .subscribers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            subs.remove(&sub_id);
        }
        {
            let mut state = self
                .watch_state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some((_, watched)) = state.sub_dirs.remove(&sub_id) {
                for dir in watched {
                    release_dir_watch(&mut state, &dir);
                }
            }
        }
    }

    fn sync_subscriber(&self, sub_id: u64) {
        let mut state = self
            .watch_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some((targets, prev_dirs)) = state.sub_dirs.remove(&sub_id) else {
            return;
        };
        let desired = desired_dirs(&targets);
        let mut next_dirs = HashSet::with_capacity(desired.len());

        for old_dir in &prev_dirs {
            if !desired.contains_key(old_dir) {
                release_dir_watch(&mut state, old_dir);
            }
        }

        for (dir, current_id) in desired {
            if prev_dirs.contains(&dir) {
                let needs_rewatch = state
                    .dir_watches
                    .get(&dir)
                    .is_none_or(|entry| entry.identity != current_id);
                if needs_rewatch {
                    let _ = state.watcher.unwatch(&dir);
                    match state.watcher.watch(&dir, RecursiveMode::NonRecursive) {
                        Ok(()) => {
                            if let Some(entry) = state.dir_watches.get_mut(&dir) {
                                entry.identity = current_id;
                            } else {
                                state.dir_watches.insert(
                                    dir.clone(),
                                    DirWatchEntry {
                                        ref_count: 1,
                                        identity: current_id,
                                    },
                                );
                            }
                            next_dirs.insert(dir);
                        }
                        Err(err) => {
                            tracing::debug!(
                                dir = %dir.display(),
                                error = %err,
                                "skipping unwatchable directory during resync"
                            );
                            release_dir_watch(&mut state, &dir);
                        }
                    }
                } else {
                    next_dirs.insert(dir);
                }
            } else if acquire_dir_watch(&mut state, dir.clone(), current_id) {
                next_dirs.insert(dir);
            }
        }

        state.sub_dirs.insert(sub_id, (targets, next_dirs));
    }

    #[cfg(test)]
    fn dir_refcount(&self, dir: &Path) -> usize {
        self.watch_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .dir_watches
            .get(dir)
            .map_or(0, |entry| entry.ref_count)
    }
}

fn shared_mux() -> Result<Arc<SharedNotifyMux>, ServiceError> {
    static GLOBAL_MUX: Mutex<Weak<SharedNotifyMux>> = Mutex::new(Weak::new());
    let mut slot = GLOBAL_MUX
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(existing) = slot.upgrade() {
        return Ok(existing);
    }
    let mux = Arc::new(SharedNotifyMux::new()?);
    *slot = Arc::downgrade(&mux);
    Ok(mux)
}

struct SubscriptionRegistration {
    mux: Arc<SharedNotifyMux>,
    id: u64,
    cleaned: AtomicBool,
}

impl SubscriptionRegistration {
    fn unregister(&self) {
        if !self.cleaned.swap(true, Ordering::AcqRel) {
            self.mux.unsubscribe(self.id);
        }
    }
}

impl Drop for SubscriptionRegistration {
    fn drop(&mut self) {
        self.unregister();
    }
}

/// Handle keeping an active `notify` watcher alive until dropped.
pub struct WatchGuard {
    registration: Arc<SubscriptionRegistration>,
    task: tokio::task::JoinHandle<()>,
}

impl WatchGuard {
    #[cfg(test)]
    fn mux_id(&self) -> u64 {
        self.registration.mux.mux_id
    }

    #[cfg(test)]
    fn mux_dir_refcount(&self, dir: &Path) -> usize {
        self.registration.mux.dir_refcount(dir)
    }
}

impl Drop for WatchGuard {
    fn drop(&mut self) {
        self.registration.unregister();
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
    let mux = shared_mux()?;
    let (tx, mut rx) = mpsc::unbounded_channel::<Vec<PathBuf>>();
    let sub_id = mux.subscribe(targets, tx);
    let registration = Arc::new(SubscriptionRegistration {
        mux,
        id: sub_id,
        cleaned: AtomicBool::new(false),
    });

    let on_change = Arc::new(on_change);
    let rt_for_blocking = runtime.clone();
    let task_reg = Arc::clone(&registration);
    let task = runtime.spawn(async move {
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
                            // Promote ancestor watches if any missing target directories appeared
                            // or re-watch directories whose inode changed across symlink swaps.
                            task_reg.mux.sync_subscriber(task_reg.id);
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
        task_reg.unregister();
    });

    Ok(WatchGuard { registration, task })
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

fn desired_dirs(targets: &[WatchTarget]) -> HashMap<PathBuf, (u64, u64)> {
    let mut desired = HashMap::new();
    for target in targets {
        let Some(dir) = target.watch_dir() else {
            continue;
        };
        let Some(identity) = dir_identity(&dir) else {
            continue;
        };
        desired.insert(dir, identity);
    }
    desired
}

fn acquire_dir_watch(state: &mut WatchState, dir: PathBuf, current_id: (u64, u64)) -> bool {
    if let Some(entry) = state.dir_watches.get_mut(&dir) {
        if entry.identity == current_id {
            entry.ref_count += 1;
            return true;
        }
        let _ = state.watcher.unwatch(&dir);
        match state.watcher.watch(&dir, RecursiveMode::NonRecursive) {
            Ok(()) => {
                entry.identity = current_id;
                entry.ref_count += 1;
                return true;
            }
            Err(err) => {
                tracing::debug!(
                    dir = %dir.display(),
                    error = %err,
                    "skipping unwatchable directory after identity change"
                );
                return false;
            }
        }
    }

    match state.watcher.watch(&dir, RecursiveMode::NonRecursive) {
        Ok(()) => {
            state.dir_watches.insert(
                dir,
                DirWatchEntry {
                    ref_count: 1,
                    identity: current_id,
                },
            );
            true
        }
        Err(err) => {
            tracing::debug!(
                dir = %dir.display(),
                error = %err,
                "skipping unwatchable directory"
            );
            false
        }
    }
}

fn release_dir_watch(state: &mut WatchState, dir: &Path) {
    let remove = if let Some(entry) = state.dir_watches.get_mut(dir) {
        entry.ref_count = entry.ref_count.saturating_sub(1);
        entry.ref_count == 0
    } else {
        false
    };
    if remove {
        state.dir_watches.remove(dir);
        let _ = state.watcher.unwatch(dir);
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
