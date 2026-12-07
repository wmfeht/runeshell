//! Reactive desktop still-background service backed by Omarchy's active background symlink.
//!
//! Tracks the currently selected wallpaper resolved from
//! `$XDG_STATE_HOME/omarchy/current/background` (default `~/.local/state/omarchy/current/background`)
//! with fallback to `~/.config/omarchy/current/background`, watches the symlink parent directory via
//! the shared [`crate::fs_watch::spawn_debounced_watcher`] multiplexer (zero extra notify threads),
//! and coordinates suspension when `owed.service` takes over Layer 0 for animated/video wallpapers.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::ServiceError;
use crate::config::omarchy_config_dir;
use crate::fs_watch::{self, WatchGuard, WatchTarget};

/// File extensions treated as animated/video wallpapers that yield to `owed.service` instead of
/// being decoded as static Layer 0 stills.
pub const BACKGROUND_VIDEO_EXTENSIONS: &[&str] =
    &["mp4", "m4v", "mkv", "webm", "mov", "avi", "gif"];

/// Returns `true` if `path` has a video or animated wallpaper extension (`.mp4`, `.m4v`, `.mkv`,
/// `.webm`, `.mov`, `.avi`, `.gif`) so Layer 0 still rendering yields cleanly to `owed.service`.
#[must_use]
pub fn is_video_path(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    BACKGROUND_VIDEO_EXTENSIONS
        .iter()
        .any(|candidate| ext.eq_ignore_ascii_case(candidate))
}

/// Configurable symlink locations used by [`BackgroundService`] to resolve the active wallpaper.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackgroundPaths {
    /// Primary Omarchy state symlink (`~/.local/state/omarchy/current/background`).
    pub primary_link: PathBuf,
    /// Optional legacy config symlink fallback (`~/.config/omarchy/current/background`).
    pub fallback_link: Option<PathBuf>,
}

impl BackgroundPaths {
    /// Resolves the live Omarchy background symlink locations using XDG environment variables.
    #[must_use]
    pub fn live() -> Self {
        let primary_link = default_state_background_link();
        let fallback_link = Some(omarchy_config_dir().join("current/background"));
        Self {
            primary_link,
            fallback_link,
        }
    }

    /// Creates explicit symlink paths for isolated tests or custom deployments.
    #[must_use]
    pub fn explicit(primary_link: PathBuf, fallback_link: Option<PathBuf>) -> Self {
        Self {
            primary_link,
            fallback_link,
        }
    }

    /// Creates a configuration with a single explicit background symlink and no fallback.
    #[must_use]
    pub fn single(primary_link: PathBuf) -> Self {
        Self {
            primary_link,
            fallback_link: None,
        }
    }

    /// Resolves the currently active background file target from `primary_link`, falling back to
    /// `fallback_link` if `primary_link` is absent or dangling.
    #[must_use]
    pub fn resolve_current(&self) -> Option<PathBuf> {
        if let Some(target) = resolve_link_file(&self.primary_link) {
            return Some(target);
        }
        if let Some(fallback) = &self.fallback_link {
            return resolve_link_file(fallback);
        }
        None
    }

    fn watch_targets(&self) -> Vec<WatchTarget> {
        let mut targets = vec![WatchTarget::file(&self.primary_link)];
        if let Some(fallback) = &self.fallback_link
            && fallback != &self.primary_link
        {
            targets.push(WatchTarget::file(fallback));
        }
        targets
    }
}

/// Resolves the default Omarchy state background symlink path
/// (`$XDG_STATE_HOME/omarchy/current/background` or `~/.local/state/omarchy/current/background`).
#[must_use]
pub fn default_state_background_link() -> PathBuf {
    if let Some(state_home) = std::env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(state_home).join("omarchy/current/background");
    }
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map_or_else(|| PathBuf::from("/"), PathBuf::from);
    home.join(".local/state/omarchy/current/background")
}

fn resolve_link_file(link: &Path) -> Option<PathBuf> {
    let resolved = fs::canonicalize(link).ok()?;
    resolved.is_file().then_some(resolved)
}

fn normalize_input_path(path: PathBuf) -> Option<PathBuf> {
    let raw = path.to_str().map(str::trim);
    let candidate = match raw {
        Some("") => return None,
        Some(trimmed) => PathBuf::from(trimmed),
        None => {
            if path.as_os_str().is_empty() {
                return None;
            }
            path
        }
    };
    Some(fs::canonicalize(&candidate).unwrap_or(candidate))
}

/// Immutable snapshot of desktop still-background state.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackgroundState {
    /// Currently selected background file path (still image or video), if any.
    pub current_path: Option<PathBuf>,
    /// Whether the shell's Layer 0 still background is suspended (e.g. while `owed.service`
    /// renders an animated/video wallpaper).
    pub suspended: bool,
    /// Whether the most recent update requested a smooth crossfade transition rather than an
    /// instant cut.
    pub transition_active: bool,
    /// Monotonic generation counter incremented on every state change or forced instant reload.
    pub generation: u64,
}

impl BackgroundState {
    /// Returns `true` if `current_path` points to a video/animated wallpaper.
    #[must_use]
    pub fn is_video(&self) -> bool {
        self.current_path.as_deref().is_some_and(is_video_path)
    }

    /// Returns the active still-image path when not suspended and not pointing to a video file.
    #[must_use]
    pub fn active_still_path(&self) -> Option<&Path> {
        if self.suspended {
            return None;
        }
        self.current_path
            .as_deref()
            .filter(|path| !is_video_path(path))
    }
}

type BackgroundListener = Arc<dyn Fn(&BackgroundState) + Send + Sync + 'static>;

struct BackgroundServiceInner {
    paths: BackgroundPaths,
    state: RwLock<BackgroundState>,
    subscribers: Mutex<Vec<BackgroundListener>>,
    running: Arc<AtomicBool>,
    watcher: Mutex<Option<WatchGuard>>,
}

impl BackgroundServiceInner {
    fn notify(&self, snapshot: &BackgroundState) {
        let listeners: Vec<BackgroundListener> = self
            .subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        for listener in listeners {
            listener(snapshot);
        }
    }

    fn stop(&self) {
        self.running.store(false, Ordering::Release);
        let _ = self
            .watcher
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
    }

    fn refresh(&self) -> BackgroundState {
        let resolved = self.paths.resolve_current();
        let changed = {
            let mut guard = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.current_path == resolved {
                return guard.clone();
            }
            let is_video = resolved.as_deref().is_some_and(is_video_path);
            guard.current_path = resolved;
            guard.transition_active = guard.current_path.is_some() && !is_video && !guard.suspended;
            guard.generation = guard.generation.saturating_add(1);
            guard.clone()
        };
        self.notify(&changed);
        changed
    }
}

/// Owns watcher lifetime so dropping the last [`BackgroundService`] handle cleanly unregisters
/// from `SharedNotifyMux` without holding a strong reference cycle in the watcher callback.
struct BackgroundServiceOwner {
    inner: Arc<BackgroundServiceInner>,
}

impl Drop for BackgroundServiceOwner {
    fn drop(&mut self) {
        self.inner.stop();
    }
}

/// Reactive still-background state and symlink watcher service.
#[derive(Clone)]
pub struct BackgroundService {
    inner: Arc<BackgroundServiceInner>,
    _owner: Arc<BackgroundServiceOwner>,
}

impl std::fmt::Debug for BackgroundService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BackgroundService")
            .field("paths", &self.inner.paths)
            .field("state", &self.snapshot())
            .finish_non_exhaustive()
    }
}

impl BackgroundService {
    /// Creates a [`BackgroundService`] pinned to explicit symlink locations and immediately
    /// resolves any existing wallpaper symlink without starting a filesystem watcher.
    #[must_use]
    pub fn new(paths: BackgroundPaths) -> Self {
        let current_path = paths.resolve_current();
        let inner = Arc::new(BackgroundServiceInner {
            paths,
            state: RwLock::new(BackgroundState {
                current_path,
                suspended: false,
                transition_active: false,
                generation: 0,
            }),
            subscribers: Mutex::new(Vec::new()),
            running: Arc::new(AtomicBool::new(false)),
            watcher: Mutex::new(None),
        });
        let owner = Arc::new(BackgroundServiceOwner {
            inner: Arc::clone(&inner),
        });
        Self {
            inner,
            _owner: owner,
        }
    }

    /// Creates a [`BackgroundService`] targeting the live Omarchy background symlink paths.
    #[must_use]
    pub fn live() -> Self {
        Self::new(BackgroundPaths::live())
    }

    /// Returns the configured symlink paths backing this service.
    #[must_use]
    pub fn paths(&self) -> &BackgroundPaths {
        &self.inner.paths
    }

    /// Starts a debounced `inotify` watcher on the symlink parent directory via
    /// [`crate::fs_watch::spawn_debounced_watcher`] (`SharedNotifyMux`).
    ///
    /// # Errors
    /// Returns [`ServiceError::Watch`] if the OS watcher cannot be initialized.
    pub fn start_watching(&self, rt: &tokio::runtime::Handle) -> Result<(), ServiceError> {
        self.start_watching_with_debounce(rt, fs_watch::DEFAULT_DEBOUNCE)
    }

    /// Starts a debounced `inotify` watcher with a custom quiet window (useful for fast
    /// deterministic tests).
    ///
    /// # Errors
    /// Returns [`ServiceError::Watch`] if the OS watcher cannot be initialized.
    pub fn start_watching_with_debounce(
        &self,
        rt: &tokio::runtime::Handle,
        debounce: Duration,
    ) -> Result<(), ServiceError> {
        let targets = self.inner.paths.watch_targets();
        let running = Arc::clone(&self.inner.running);
        running.store(true, Ordering::Release);
        let weak_inner = Arc::downgrade(&self.inner);
        let guard = fs_watch::spawn_debounced_watcher(rt, targets, debounce, running, move || {
            if let Some(inner) = weak_inner.upgrade() {
                let _ = inner.refresh();
            }
        })?;
        *self
            .inner
            .watcher
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(guard);
        Ok(())
    }

    /// Stops any active filesystem watcher immediately.
    pub fn stop(&self) {
        self.inner.stop();
    }

    /// Returns a cloned snapshot of the current [`BackgroundState`].
    #[must_use]
    pub fn snapshot(&self) -> BackgroundState {
        self.inner
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Sets the active background path with a smooth transition (when displaying a still image and
    /// not suspended). Ignores empty paths and no-ops when the normalized path matches the current
    /// background.
    pub fn set(&self, path: impl Into<PathBuf>) -> BackgroundState {
        let Some(next_path) = normalize_input_path(path.into()) else {
            return self.snapshot();
        };
        let changed = {
            let mut guard = self
                .inner
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.current_path.as_ref() == Some(&next_path) {
                return guard.clone();
            }
            let is_video = is_video_path(&next_path);
            guard.current_path = Some(next_path);
            guard.transition_active = !is_video && !guard.suspended;
            guard.generation = guard.generation.saturating_add(1);
            guard.clone()
        };
        self.inner.notify(&changed);
        changed
    }

    /// Sets the active background path immediately without crossfade (`transition_active = false`),
    /// always bumping `generation` so even an in-place file replacement forces a re-render.
    pub fn set_instant(&self, path: impl Into<PathBuf>) -> BackgroundState {
        let Some(next_path) = normalize_input_path(path.into()) else {
            return self.snapshot();
        };
        let changed = {
            let mut guard = self
                .inner
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.current_path = Some(next_path);
            guard.transition_active = false;
            guard.generation = guard.generation.saturating_add(1);
            guard.clone()
        };
        self.inner.notify(&changed);
        changed
    }

    /// Re-reads the configured background symlink(s) from disk and updates state if the resolved
    /// target changed.
    pub fn refresh(&self) -> BackgroundState {
        self.inner.refresh()
    }

    /// Suspends or resumes still Layer 0 rendering (used to yield cleanly to `owed.service` while
    /// video/animated wallpapers play).
    pub fn set_suspended(&self, suspended: bool) -> BackgroundState {
        let changed = {
            let mut guard = self
                .inner
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.suspended == suspended {
                return guard.clone();
            }
            guard.suspended = suspended;
            if suspended {
                guard.transition_active = false;
            }
            guard.generation = guard.generation.saturating_add(1);
            guard.clone()
        };
        self.inner.notify(&changed);
        changed
    }

    /// Marks an in-progress transition as completed (`transition_active = false`) without bumping
    /// `generation` when already inactive.
    pub fn mark_transition_complete(&self) -> BackgroundState {
        let changed = {
            let mut guard = self
                .inner
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !guard.transition_active {
                return guard.clone();
            }
            guard.transition_active = false;
            guard.clone()
        };
        self.inner.notify(&changed);
        changed
    }

    /// Returns the currently selected background path (still or video), if any.
    #[must_use]
    pub fn selected_background(&self) -> Option<PathBuf> {
        self.snapshot().current_path
    }

    /// Returns the currently active still-image background path, or `None` when suspended, unset,
    /// or pointing to a video wallpaper.
    #[must_use]
    pub fn selected_still_background(&self) -> Option<PathBuf> {
        let snap = self.snapshot();
        snap.active_still_path().map(Path::to_path_buf)
    }

    /// Subscribes a listener invoked whenever [`BackgroundState`] changes.
    pub fn subscribe(&self, cb: impl Fn(&BackgroundState) + Send + Sync + 'static) {
        self.inner
            .subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(Arc::new(cb));
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::symlink;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use tempfile::TempDir;

    use super::*;

    #[test]
    fn video_path_detection_matches_video_and_gif_extensions() {
        for video in [
            "clip.mp4",
            "CLIP.MP4",
            "/wallpapers/loop.mkv",
            "/wallpapers/rain.webm",
            "/wallpapers/intro.mov",
            "/wallpapers/anim.gif",
            "/wallpapers/scene.M4V",
            "/wallpapers/legacy.avi",
        ] {
            assert!(
                is_video_path(Path::new(video)),
                "expected video path: {video}"
            );
        }

        for still in [
            "wall.png",
            "wall.jpg",
            "wall.JPEG",
            "wall.webp",
            "wall.bmp",
            "wall.avif",
            "no-extension",
            "",
        ] {
            assert!(
                !is_video_path(Path::new(still)),
                "expected still path: {still}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn symlink_resolution_prefers_primary_and_falls_back_to_config_link() {
        let dir = TempDir::new().expect("tempdir");
        let primary_dir = dir.path().join("state/omarchy/current");
        let fallback_dir = dir.path().join("config/omarchy/current");
        fs::create_dir_all(&primary_dir).expect("mkdir primary");
        fs::create_dir_all(&fallback_dir).expect("mkdir fallback");

        let wall_a = dir.path().join("wall-a.png");
        let wall_b = dir.path().join("wall-b.jpg");
        fs::write(&wall_a, b"png").expect("write wall_a");
        fs::write(&wall_b, b"jpg").expect("write wall_b");

        let primary_link = primary_dir.join("background");
        let fallback_link = fallback_dir.join("background");
        symlink(&wall_b, &fallback_link).expect("symlink fallback");

        let paths = BackgroundPaths::explicit(primary_link.clone(), Some(fallback_link.clone()));
        let svc = BackgroundService::new(paths);
        assert_eq!(
            svc.selected_background(),
            Some(fs::canonicalize(&wall_b).expect("canonical b"))
        );

        // Creating primary link takes precedence on refresh.
        symlink(&wall_a, &primary_link).expect("symlink primary");
        let refreshed = svc.refresh();
        assert_eq!(
            refreshed.current_path,
            Some(fs::canonicalize(&wall_a).expect("canonical a"))
        );
        assert_eq!(refreshed.generation, 1);
        assert!(refreshed.transition_active);

        // Dangling primary link falls back cleanly to fallback link.
        fs::remove_file(&primary_link).expect("rm primary");
        symlink(dir.path().join("missing.png"), &primary_link).expect("dangling primary");
        let fallback_snap = svc.refresh();
        assert_eq!(
            fallback_snap.current_path,
            Some(fs::canonicalize(&wall_b).expect("canonical b"))
        );
        assert_eq!(fallback_snap.generation, 2);
    }

    #[test]
    fn state_transitions_set_instant_suspended_and_video_handling() {
        let dir = TempDir::new().expect("tempdir");
        let link = dir.path().join("current/background");
        let wall_a = dir.path().join("a.png");
        let wall_b = dir.path().join("b.webp");
        let video = dir.path().join("loop.mp4");
        fs::write(&wall_a, b"a").expect("write a");
        fs::write(&wall_b, b"b").expect("write b");
        fs::write(&video, b"v").expect("write v");

        let svc = BackgroundService::new(BackgroundPaths::single(link));
        let seen = Arc::new(Mutex::new(Vec::<BackgroundState>::new()));
        let seen_cb = Arc::clone(&seen);
        svc.subscribe(move |state| {
            seen_cb
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(state.clone());
        });

        assert_eq!(svc.snapshot().current_path, None);
        assert_eq!(svc.snapshot().generation, 0);

        // set() enables transition for still images.
        let s1 = svc.set(&wall_a);
        assert_eq!(
            s1.current_path,
            Some(fs::canonicalize(&wall_a).expect("canon a"))
        );
        assert!(s1.transition_active);
        assert_eq!(s1.generation, 1);

        // Duplicate set() is a no-op.
        let s1_dup = svc.set(&wall_a);
        assert_eq!(s1_dup.generation, 1);

        // set_instant() disables transition and forces generation bump even on same path.
        let s2 = svc.set_instant(&wall_a);
        assert!(!s2.transition_active);
        assert_eq!(s2.generation, 2);

        // Switching to a video sets current_path, disables transition, and hides still path.
        let s3 = svc.set(&video);
        assert!(s3.is_video());
        assert!(!s3.transition_active);
        assert_eq!(svc.selected_still_background(), None);
        assert_eq!(svc.selected_background(), s3.current_path);
        assert_eq!(s3.generation, 3);

        // Back to still + suspend/resume.
        let s4 = svc.set(&wall_b);
        assert!(s4.transition_active);
        assert_eq!(svc.selected_still_background(), s4.current_path);

        let s5 = svc.set_suspended(true);
        assert!(s5.suspended);
        assert!(!s5.transition_active);
        assert_eq!(svc.selected_still_background(), None);
        assert_eq!(s5.generation, 5);

        // Duplicate set_suspended(true) is a no-op.
        assert_eq!(svc.set_suspended(true).generation, 5);

        let s6 = svc.set_suspended(false);
        assert!(!s6.suspended);
        assert_eq!(svc.selected_still_background(), s6.current_path);
        assert_eq!(s6.generation, 6);

        let events = seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        assert_eq!(events.len(), 6);
    }

    #[cfg(unix)]
    #[test]
    fn debounced_inotify_watcher_reloads_on_symlink_swap_and_drops_cleanly() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("tokio rt");

        let dir = TempDir::new().expect("tempdir");
        let current_dir = dir.path().join("current");
        fs::create_dir_all(&current_dir).expect("mkdir current");
        let link = current_dir.join("background");

        let wall_1 = dir.path().join("wall-1.png");
        let wall_2 = dir.path().join("wall-2.png");
        fs::write(&wall_1, b"1").expect("write wall 1");
        fs::write(&wall_2, b"2").expect("write wall 2");
        symlink(&wall_1, &link).expect("initial symlink");

        let expected_2 = fs::canonicalize(&wall_2).expect("canon 2");
        let svc = BackgroundService::new(BackgroundPaths::single(link.clone()));
        assert_eq!(
            svc.selected_background(),
            Some(fs::canonicalize(&wall_1).expect("canon 1"))
        );

        let updates = Arc::new(AtomicUsize::new(0));
        let updates_cb = Arc::clone(&updates);
        svc.subscribe(move |_| {
            updates_cb.fetch_add(1, Ordering::AcqRel);
        });

        svc.start_watching_with_debounce(rt.handle(), Duration::from_millis(20))
            .expect("start_watching");

        // Atomically swap symlink (same pattern as `ln -nsf` / temp link + rename).
        let tmp_link = current_dir.join(".background.tmp");
        symlink(&wall_2, &tmp_link).expect("tmp symlink");
        fs::rename(&tmp_link, &link).expect("atomic swap");

        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if svc.selected_background().as_ref() == Some(&expected_2) {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }

        assert_eq!(svc.selected_background(), Some(expected_2));
        assert!(updates.load(Ordering::Acquire) >= 1);

        // Dropping the service cleanly stops the watcher without hanging or panicking.
        drop(svc);
        rt.shutdown_timeout(Duration::from_secs(2));
    }
}
