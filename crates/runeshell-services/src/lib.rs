//! Reactive system and compositor services backing `runeshell` surfaces.

pub mod clock;
pub mod config;
pub mod fs_watch;
pub mod hokum;
pub mod hyprland;
pub mod launcher;
pub mod theme;
pub mod tz;

use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use clock::ClockSnapshot;
pub use config::{
    BarBackground, BarConfig, BarLayout, BarPosition, BarZone, HyprlandGeometry, IdleConfig,
    ShellConfig, ShellStyleConfig, WidgetEntry,
};
pub use fs_watch::{WatchGuard, WatchTarget};
pub use hokum::{HokumClient, HokumSection, HokumSnapshot};
pub use hyprland::{
    HyprlandClient, HyprlandClientInfo, HyprlandDevices, HyprlandEventBatch, HyprlandKeyboard,
    HyprlandMonitor, HyprlandMouse, HyprlandSnapshot, HyprlandWindow, HyprlandWorkspace,
};
pub use launcher::{LauncherClient, LauncherSnapshot};
pub use theme::{LiveOmarchyDisk, ShellTheme, ThemeSource};
pub use tz::{
    DaylightKind, DaylightTimes, LunarPhase, LunarPhaseName, SolarPosition, TimezoneInfo,
};

#[cfg(test)]
mod tests;

const RUNTIME_WORKER_THREADS: usize = 2;

/// Errors returned by service operations.
#[derive(Debug, Error)]
pub enum ServiceError {
    #[error("Hyprland IPC is unavailable in this session")]
    HyprlandUnavailable,
    #[error("service I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Hyprland returned an unexpected reply: {0}")]
    HyprlandReply(String),
    #[error("startmenu-concept launcher is unavailable")]
    LauncherUnavailable,
    #[error("launcher returned an error: {0}")]
    LauncherReply(String),
    #[error("Hokum binary is unavailable")]
    HokumUnavailable,
    #[error("Hokum command failed: {0}")]
    HokumReply(String),
    #[error("JSON serialization/deserialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("TOML parse error: {0}")]
    Toml(#[from] toml::de::Error),
    #[error("TOML serialize error: {0}")]
    TomlSerialize(#[from] toml::ser::Error),
    #[error("filesystem watcher error: {0}")]
    Watch(String),
    #[error("configuration error: {0}")]
    Config(String),
}

/// Identifies a single reactive data domain inside [`ShellSnapshot`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ServiceSlice {
    Hyprland,
    Theme,
    Clock,
    Hokum,
    Launcher,
    Config,
    Geometry,
}

impl ServiceSlice {
    /// All reactive domains in canonical order.
    pub const ALL: [Self; 7] = [
        Self::Hyprland,
        Self::Theme,
        Self::Clock,
        Self::Hokum,
        Self::Launcher,
        Self::Config,
        Self::Geometry,
    ];
}

/// Per-domain monotonic revision counters enabling selective wakeups of visible surfaces.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SliceRevisions {
    pub hyprland: u64,
    pub theme: u64,
    pub clock: u64,
    pub hokum: u64,
    pub launcher: u64,
    pub config: u64,
    pub geometry: u64,
}

impl SliceRevisions {
    /// Returns initial revision counters (all set to `1`).
    #[must_use]
    pub const fn initial() -> Self {
        Self {
            hyprland: 1,
            theme: 1,
            clock: 1,
            hokum: 1,
            launcher: 1,
            config: 1,
            geometry: 1,
        }
    }

    /// Increments the revision counter for `slice`.
    pub const fn bump(&mut self, slice: ServiceSlice) {
        let slot = match slice {
            ServiceSlice::Hyprland => &mut self.hyprland,
            ServiceSlice::Theme => &mut self.theme,
            ServiceSlice::Clock => &mut self.clock,
            ServiceSlice::Hokum => &mut self.hokum,
            ServiceSlice::Launcher => &mut self.launcher,
            ServiceSlice::Config => &mut self.config,
            ServiceSlice::Geometry => &mut self.geometry,
        };
        *slot = slot.saturating_add(1);
    }

    /// Returns the revision counter for `slice`.
    #[must_use]
    pub const fn get(&self, slice: ServiceSlice) -> u64 {
        match slice {
            ServiceSlice::Hyprland => self.hyprland,
            ServiceSlice::Theme => self.theme,
            ServiceSlice::Clock => self.clock,
            ServiceSlice::Hokum => self.hokum,
            ServiceSlice::Launcher => self.launcher,
            ServiceSlice::Config => self.config,
            ServiceSlice::Geometry => self.geometry,
        }
    }

    /// Returns every [`ServiceSlice`] whose revision differs from `since`.
    #[must_use]
    pub fn changed_slices(&self, since: &Self) -> Vec<ServiceSlice> {
        ServiceSlice::ALL
            .into_iter()
            .filter(|&slice| self.get(slice) != since.get(slice))
            .collect()
    }

    /// Returns `true` if any slice listed in `interest` changed relative to `since`.
    #[must_use]
    pub fn any_changed(&self, since: &Self, interest: &[ServiceSlice]) -> bool {
        interest
            .iter()
            .any(|&slice| self.get(slice) != since.get(slice))
    }
}

/// Immutable reactive state snapshot shared across all mounted shell surfaces.
#[derive(Clone, Debug)]
pub struct ShellSnapshot {
    pub hyprland: HyprlandSnapshot,
    pub clock: ClockSnapshot,
    pub launcher: LauncherSnapshot,
    pub hokum: HokumSnapshot,
    pub theme: ShellTheme,
    pub theme_source: ThemeSource,
    pub config: ShellConfig,
    pub style: ShellStyleConfig,
    pub geometry: HyprlandGeometry,
    pub slices: SliceRevisions,
    pub revision: u64,
}

impl ShellSnapshot {
    /// Captures a fresh initial snapshot from the live environment (or demo fallback if outside
    /// Hyprland).
    #[must_use]
    pub fn capture(theme_source: ThemeSource, demo_if_disconnected: bool) -> Self {
        let client = HyprlandClient::discover();
        let (hyprland, geometry) = match client {
            Some(c) => (c.snapshot(), c.geometry()),
            None if demo_if_disconnected => (
                HyprlandSnapshot::preview_demo(),
                HyprlandGeometry::default(),
            ),
            None => (
                HyprlandSnapshot::disconnected(),
                HyprlandGeometry::default(),
            ),
        };
        let launcher = LauncherClient::discover().snapshot();
        let hokum = HokumClient::discover().snapshot();
        let theme = ShellTheme::load(&theme_source);
        let config = ShellConfig::load_default();
        let style = ShellStyleConfig::load_default();
        Self {
            hyprland,
            clock: ClockSnapshot::now(),
            launcher,
            hokum,
            theme,
            theme_source,
            config,
            style,
            geometry,
            slices: SliceRevisions::initial(),
            revision: 1,
        }
    }
}

type Subscriber = Arc<dyn Fn(&ShellSnapshot) + Send + Sync>;

struct SubscriberEntry {
    interest: Option<&'static [ServiceSlice]>,
    listener: Subscriber,
}

/// Owns the shared background Tokio runtime and stops watchers/tasks + shuts down the runtime
/// non-blockingly when the last [`ServiceHub`] handle is dropped.
struct OwnedRuntime {
    runtime: Mutex<Option<tokio::runtime::Runtime>>,
    inner: Mutex<Weak<ServiceHubInner>>,
}

impl OwnedRuntime {
    fn new() -> (Self, tokio::runtime::Handle) {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(RUNTIME_WORKER_THREADS)
            .thread_name("runeshell-svc")
            .enable_all()
            .build()
            .expect("failed to initialize runeshell background tokio runtime");
        let handle = rt.handle().clone();
        (
            Self {
                runtime: Mutex::new(Some(rt)),
                inner: Mutex::new(Weak::new()),
            },
            handle,
        )
    }

    fn attach(&self, inner: &Arc<ServiceHubInner>) {
        *self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Arc::downgrade(inner);
    }
}

impl Drop for OwnedRuntime {
    fn drop(&mut self) {
        if let Some(inner) = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .upgrade()
        {
            inner.stop();
        }
        if let Some(rt) = self
            .runtime
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            rt.shutdown_background();
        }
    }
}

#[derive(Clone, Debug)]
struct ConfigPaths {
    shell_json: Option<PathBuf>,
    shell_toml: Option<PathBuf>,
    theme_dir: Option<PathBuf>,
}

impl ConfigPaths {
    fn default_live() -> Self {
        Self {
            shell_json: None,
            shell_toml: None,
            theme_dir: None,
        }
    }

    fn resolved_shell_json(&self) -> PathBuf {
        self.shell_json
            .clone()
            .unwrap_or_else(config::resolve_shell_json_path)
    }

    fn resolved_shell_toml(&self) -> PathBuf {
        self.shell_toml
            .clone()
            .unwrap_or_else(config::resolve_shell_toml_path)
    }

    fn resolved_theme_dir(&self) -> PathBuf {
        self.theme_dir
            .clone()
            .unwrap_or_else(theme::omarchy_current_dir)
    }

    fn watched_config_files(&self) -> Vec<PathBuf> {
        let mut out = Vec::new();
        if let Some(path) = &self.shell_json {
            out.push(path.clone());
        }
        if let Some(path) = &self.shell_toml {
            out.push(path.clone());
        }
        if out.is_empty() {
            config::watched_config_paths()
        } else {
            out
        }
    }
}

/// Shared inner hub state held by background workers without owning the Tokio runtime, preventing
/// accidental `Runtime::drop` on a worker thread.
struct ServiceHubInner {
    state: RwLock<ShellSnapshot>,
    subscribers: Mutex<Vec<SubscriberEntry>>,
    hyprland: Option<HyprlandClient>,
    launcher: LauncherClient,
    hokum: HokumClient,
    running: Arc<AtomicBool>,
    runtime_handle: tokio::runtime::Handle,
    config_paths: ConfigPaths,
    config_write_lock: Mutex<()>,
    watchers: Mutex<Vec<WatchGuard>>,
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

impl ServiceHubInner {
    fn stop(&self) {
        self.running.store(false, Ordering::Release);
        for task in self
            .tasks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain(..)
        {
            task.abort();
        }
        self.watchers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }

    fn snapshot(&self) -> ShellSnapshot {
        self.state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn refresh_hyprland(&self) {
        let Some(client) = &self.hyprland else {
            return;
        };
        let next = client.snapshot();
        self.mutate_slice(ServiceSlice::Hyprland, |snap| {
            if snap.hyprland != next {
                snap.hyprland = next;
                true
            } else {
                false
            }
        });
    }

    fn refresh_geometry(&self) {
        let Some(client) = &self.hyprland else {
            return;
        };
        let next = client.geometry();
        self.mutate_slice(ServiceSlice::Geometry, |snap| {
            if snap.geometry != next {
                snap.geometry = next;
                true
            } else {
                false
            }
        });
    }

    fn refresh_clock(&self) {
        let next = ClockSnapshot::now();
        self.mutate_slice(ServiceSlice::Clock, |snap| {
            if snap.clock != next {
                snap.clock = next;
                true
            } else {
                false
            }
        });
    }

    fn refresh_launcher(&self) {
        let next = self.launcher.snapshot();
        self.mutate_slice(ServiceSlice::Launcher, |snap| {
            if snap.launcher != next {
                snap.launcher = next;
                true
            } else {
                false
            }
        });
    }

    fn reload_config(&self) {
        let json_path = self.config_paths.resolved_shell_json();
        let toml_path = self.config_paths.resolved_shell_toml();
        let next_config = match ShellConfig::load_from_path(&json_path) {
            Ok(cfg) => Some(cfg),
            Err(err) => {
                tracing::warn!(
                    path = %json_path.display(),
                    error = %err,
                    "ignoring invalid shell.json during reload"
                );
                None
            }
        };
        let next_style = match ShellStyleConfig::load_from_path(&toml_path) {
            Ok(style) => Some(style),
            Err(err) => {
                tracing::warn!(
                    path = %toml_path.display(),
                    error = %err,
                    "ignoring invalid shell.toml during reload"
                );
                None
            }
        };

        self.mutate_slice(ServiceSlice::Config, |snap| {
            let mut changed = false;
            if let Some(cfg) = next_config
                && snap.config != cfg
            {
                snap.config = cfg;
                changed = true;
            }
            if let Some(style) = next_style
                && snap.style != style
            {
                snap.style = style;
                changed = true;
            }
            changed
        });
    }

    fn reload_theme(&self) {
        let source = self.snapshot().theme_source;
        let theme_dir = self.config_paths.resolved_theme_dir();
        let next = ShellTheme::load_from_dir(&source, &theme_dir);
        let hokum = self.hokum.clone();
        let theme_for_hokum = next.clone();
        self.runtime_handle.spawn_blocking(move || {
            if let Err(err) = hokum.sync_theme(&theme_for_hokum) {
                tracing::warn!(error = %err, "failed to sync Hokum theme on reload");
            }
        });
        self.mutate_slice(ServiceSlice::Theme, |snap| {
            snap.theme = next;
            true
        });
    }

    fn mutate_slice(&self, slice: ServiceSlice, update: impl FnOnce(&mut ShellSnapshot) -> bool) {
        let updated = {
            let mut guard = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !update(&mut guard) {
                return;
            }
            guard.slices.bump(slice);
            guard.revision = guard.revision.saturating_add(1);
            guard.clone()
        };

        let listeners: Vec<Subscriber> = self
            .subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|entry| entry.interest.is_none_or(|wanted| wanted.contains(&slice)))
            .map(|entry| Arc::clone(&entry.listener))
            .collect();
        for listener in listeners {
            listener(&updated);
        }
    }
}

/// Thread-safe reactive service bus coordinating Hyprland IPC, config & theme `inotify` watchers,
/// launcher IPC, Hokum D-Bus notifications/control center, and local clock on a lean background
/// Tokio runtime.
#[derive(Clone)]
pub struct ServiceHub {
    inner: Arc<ServiceHubInner>,
    _runtime: Arc<OwnedRuntime>,
}

impl ServiceHub {
    /// Creates a new [`ServiceHub`] capturing initial compositor, config, launcher, Hokum, clock,
    /// and theme state.
    #[must_use]
    pub fn new(theme_source: ThemeSource, demo_if_disconnected: bool) -> Self {
        let (owned_rt, handle) = OwnedRuntime::new();
        let hyprland = HyprlandClient::discover();
        let launcher = LauncherClient::discover();
        let hokum = HokumClient::discover();
        let initial = ShellSnapshot::capture(theme_source, demo_if_disconnected);
        let inner = Arc::new(ServiceHubInner {
            state: RwLock::new(initial),
            subscribers: Mutex::new(Vec::new()),
            hyprland,
            launcher,
            hokum,
            running: Arc::new(AtomicBool::new(false)),
            runtime_handle: handle,
            config_paths: ConfigPaths::default_live(),
            config_write_lock: Mutex::new(()),
            watchers: Mutex::new(Vec::new()),
            tasks: Mutex::new(Vec::new()),
        });
        owned_rt.attach(&inner);
        Self {
            inner,
            _runtime: Arc::new(owned_rt),
        }
    }

    /// Creates an offline [`ServiceHub`] pinned to explicit config/theme paths without probing
    /// live host Hyprland, launcher, or Hokum sockets/binaries (ideal for deterministic headless
    /// tests even when run inside a live Hyprland session).
    #[must_use]
    pub fn with_explicit_paths(
        theme_source: ThemeSource,
        demo_if_disconnected: bool,
        shell_json: PathBuf,
        shell_toml: PathBuf,
        theme_dir: PathBuf,
    ) -> Self {
        let (owned_rt, handle) = OwnedRuntime::new();
        let launcher = LauncherClient::from_paths(None, false, None);
        let hokum = HokumClient::from_paths(None, None);
        let hypr_snap = if demo_if_disconnected {
            HyprlandSnapshot::preview_demo()
        } else {
            HyprlandSnapshot::disconnected()
        };
        let geometry = HyprlandGeometry::default();
        let config = ShellConfig::load_from_path(&shell_json).unwrap_or_default();
        let style = ShellStyleConfig::load_from_path(&shell_toml).unwrap_or_default();
        let theme = ShellTheme::load_from_dir(&theme_source, &theme_dir);

        let initial = ShellSnapshot {
            hyprland: hypr_snap,
            clock: ClockSnapshot::now(),
            launcher: launcher.snapshot(),
            hokum: hokum.snapshot(),
            theme,
            theme_source,
            config,
            style,
            geometry,
            slices: SliceRevisions::initial(),
            revision: 1,
        };

        let inner = Arc::new(ServiceHubInner {
            state: RwLock::new(initial),
            subscribers: Mutex::new(Vec::new()),
            hyprland: None,
            launcher,
            hokum,
            running: Arc::new(AtomicBool::new(false)),
            runtime_handle: handle,
            config_paths: ConfigPaths {
                shell_json: Some(shell_json),
                shell_toml: Some(shell_toml),
                theme_dir: Some(theme_dir),
            },
            config_write_lock: Mutex::new(()),
            watchers: Mutex::new(Vec::new()),
            tasks: Mutex::new(Vec::new()),
        });
        owned_rt.attach(&inner);
        Self {
            inner,
            _runtime: Arc::new(owned_rt),
        }
    }

    /// Returns a handle to the shared background Tokio runtime (2 worker threads).
    #[must_use]
    pub fn runtime_handle(&self) -> tokio::runtime::Handle {
        self.inner.runtime_handle.clone()
    }

    /// Spawns an asynchronous task onto the shared background Tokio runtime.
    pub fn spawn_task<F>(&self, future: F) -> tokio::task::JoinHandle<F::Output>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        self.inner.runtime_handle.spawn(future)
    }

    /// Runs a blocking closure on the Tokio blocking thread pool so the Rune UI thread never
    /// stalls on filesystem, subprocess, or synchronous socket operations.
    pub fn spawn_blocking<F, R>(&self, f: F) -> tokio::task::JoinHandle<R>
    where
        F: FnOnce() -> R + Send + 'static,
        R: Send + 'static,
    {
        self.inner.runtime_handle.spawn_blocking(f)
    }

    /// Returns the discovered [`HyprlandClient`], if running inside a Hyprland session.
    #[must_use]
    pub fn hyprland_client(&self) -> Option<&HyprlandClient> {
        self.inner.hyprland.as_ref()
    }

    /// Returns a cloned copy of the latest [`ShellSnapshot`].
    #[must_use]
    pub fn snapshot(&self) -> ShellSnapshot {
        self.inner.snapshot()
    }

    /// Registers a reactive listener invoked whenever any service updates the snapshot.
    pub fn subscribe(&self, listener: impl Fn(&ShellSnapshot) + Send + Sync + 'static) {
        self.inner
            .subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(SubscriberEntry {
                interest: None,
                listener: Arc::new(listener),
            });
    }

    /// Registers a selective reactive listener invoked only when one of the specified
    /// [`ServiceSlice`] domains changes.
    pub fn subscribe_slices(
        &self,
        interest: &'static [ServiceSlice],
        listener: impl Fn(&ShellSnapshot) + Send + Sync + 'static,
    ) {
        self.inner
            .subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(SubscriberEntry {
                interest: Some(interest),
                listener: Arc::new(listener),
            });
    }

    /// Starts background service workers (coalesced Hyprland `.socket2.sock` stream, aligned clock
    /// ticker, `inotify` theme and config watchers, launcher readiness, Hokum DND). Safe to call
    /// once; subsequent calls are no-ops.
    pub fn start(&self) {
        if self.inner.running.swap(true, Ordering::AcqRel) {
            return;
        }

        let rt = self.inner.runtime_handle.clone();

        // 1. Coalesced live Hyprland event stream (.socket2.sock)
        if let Some(client) = self.inner.hyprland.clone() {
            let inner = Arc::clone(&self.inner);
            let task = client.spawn_event_listener_async(
                &rt,
                Arc::clone(&self.inner.running),
                move |batch| {
                    inner.refresh_hyprland();
                    if batch.config_reloaded {
                        inner.refresh_geometry();
                    }
                },
            );
            self.record_task(task);
        }

        // 2. Second-aligned wall-clock ticker (~0% idle CPU, zero 500ms busy polling)
        {
            let inner = Arc::clone(&self.inner);
            let running = Arc::clone(&self.inner.running);
            let task = rt.spawn(async move {
                while running.load(Ordering::Acquire) {
                    tokio::time::sleep(duration_until_next_second()).await;
                    if !running.load(Ordering::Acquire) {
                        break;
                    }
                    inner.refresh_clock();
                }
            });
            self.record_task(task);
        }

        // 3. Omarchy live theme `inotify` watcher (replaces 400ms disk polling)
        {
            let inner = Arc::clone(&self.inner);
            let theme_dir = self.inner.config_paths.resolved_theme_dir();
            let last_disk = Arc::new(Mutex::new(LiveOmarchyDisk::read_from(&theme_dir)));
            let targets = fs_watch::theme_watch_targets(&theme_dir);

            match fs_watch::spawn_debounced_watcher(
                &rt,
                targets,
                fs_watch::DEFAULT_DEBOUNCE,
                Arc::clone(&self.inner.running),
                move || {
                    // Ignore transient `None` mid-write (e.g. `theme.name` written before
                    // `theme/colors.toml` is readable) to avoid flashing the fallback theme.
                    let Some(current_disk) = LiveOmarchyDisk::read_from(&theme_dir) else {
                        return;
                    };
                    let changed = {
                        let mut guard = last_disk
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        if guard.as_ref() != Some(&current_disk) {
                            *guard = Some(current_disk);
                            true
                        } else {
                            false
                        }
                    };
                    if changed && matches!(inner.snapshot().theme_source, ThemeSource::OmarchyLive)
                    {
                        inner.reload_theme();
                    }
                },
            ) {
                Ok(guard) => self.record_watcher(guard),
                Err(err) => {
                    tracing::warn!(error = %err, "failed to start inotify theme watcher");
                }
            }
        }

        // 4. `shell.json` & `shell.toml` `inotify` live config watcher
        {
            let inner = Arc::clone(&self.inner);
            let config_files = self.inner.config_paths.watched_config_files();
            let targets = fs_watch::config_watch_targets(&config_files);

            match fs_watch::spawn_debounced_watcher(
                &rt,
                targets,
                fs_watch::DEFAULT_DEBOUNCE,
                Arc::clone(&self.inner.running),
                move || {
                    inner.reload_config();
                },
            ) {
                Ok(guard) => self.record_watcher(guard),
                Err(err) => {
                    tracing::warn!(error = %err, "failed to start inotify config watcher");
                }
            }
        }

        // 5. Launcher readiness watcher (async, offloads socket check to blocking pool)
        {
            let inner = Arc::clone(&self.inner);
            let running = Arc::clone(&self.inner.running);
            let rt_blocking = rt.clone();
            let task = rt.spawn(async move {
                while running.load(Ordering::Acquire) {
                    let inner_check = Arc::clone(&inner);
                    let _ = rt_blocking
                        .spawn_blocking(move || inner_check.refresh_launcher())
                        .await;
                    let delay = if inner.snapshot().launcher.daemon_ready {
                        Duration::from_secs(3)
                    } else {
                        Duration::from_millis(500)
                    };
                    tokio::time::sleep(delay).await;
                }
            });
            self.record_task(task);
        }

        // 6. Hokum initial theme sync (non-blocking) & DND watcher
        {
            let hokum = self.inner.hokum.clone();
            let theme = self.snapshot().theme;
            self.spawn_blocking(move || {
                if let Err(err) = hokum.sync_theme(&theme) {
                    tracing::warn!(error = %err, "failed to sync initial Hokum theme");
                }
            });
        }
        {
            let inner = Arc::clone(&self.inner);
            self.inner
                .hokum
                .spawn_dnd_watcher(Arc::clone(&self.inner.running), move |next| {
                    inner.mutate_slice(ServiceSlice::Hokum, |snap| {
                        if snap.hokum != next {
                            snap.hokum = next;
                            true
                        } else {
                            false
                        }
                    });
                });
        }
    }

    /// Signals background service tasks and filesystem watchers to terminate.
    pub fn stop(&self) {
        self.inner.stop();
    }

    /// Re-queries Hyprland state and broadcasts if changed.
    pub fn refresh_hyprland(&self) {
        self.inner.refresh_hyprland();
    }

    /// Re-queries Hyprland visual geometry (`j/getoption`) and broadcasts if changed.
    pub fn refresh_geometry(&self) {
        self.inner.refresh_geometry();
    }

    /// Updates the local clock and broadcasts if the formatted time changed.
    pub fn refresh_clock(&self) {
        self.inner.refresh_clock();
    }

    /// Reloads `shell.json` and `shell.toml` from disk and broadcasts if changed.
    pub fn reload_config(&self) {
        self.inner.reload_config();
    }

    /// Patches inline settings for `widget_id` in [`ShellConfig`], saves `shell.json` atomically,
    /// and notifies [`ServiceSlice::Config`] subscribers.
    ///
    /// Concurrent callers are serialized so simultaneous patches never clobber one another.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if saving `shell.json` atomically fails.
    pub fn update_widget_config(
        &self,
        widget_id: &str,
        patch: &serde_json::Map<String, serde_json::Value>,
    ) -> Result<bool, ServiceError> {
        let _write_guard = self
            .inner
            .config_write_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut next = self.snapshot().config;
        if !next.update_entry_inline(widget_id, patch) {
            return Ok(false);
        }
        let target = self.inner.config_paths.resolved_shell_json();
        next.save_atomic(&target)?;
        self.inner.mutate_slice(ServiceSlice::Config, |snap| {
            if snap.config != next {
                snap.config = next;
                true
            } else {
                false
            }
        });
        Ok(true)
    }

    /// Reloads the active theme from its current [`ThemeSource`].
    pub fn reload_theme(&self) {
        self.inner.reload_theme();
    }

    /// Switches to a new [`ThemeSource`] and broadcasts immediately across all surfaces.
    pub fn set_theme_source(&self, source: ThemeSource) {
        let theme_dir = self.inner.config_paths.resolved_theme_dir();
        let next = ShellTheme::load_from_dir(&source, &theme_dir);
        let hokum = self.inner.hokum.clone();
        let theme_for_hokum = next.clone();
        self.spawn_blocking(move || {
            if let Err(err) = hokum.sync_theme(&theme_for_hokum) {
                tracing::warn!(error = %err, "failed to sync Hokum theme on switch");
            }
        });
        self.inner.mutate_slice(ServiceSlice::Theme, |snap| {
            snap.theme_source = source;
            snap.theme = next;
            true
        });
    }

    /// Cycles to the next theme source (`OmarchyLive` -> bundled Strata themes -> `OmarchyLive`).
    pub fn cycle_theme(&self) -> ThemeSource {
        let current = self.snapshot().theme_source;
        let next = theme::next_theme_source(&current);
        self.set_theme_source(next.clone());
        next
    }

    /// Switches the active Hyprland workspace (or updates preview state when disconnected).
    ///
    /// # Errors
    /// Returns [`ServiceError`] if Hyprland rejects the workspace dispatch.
    pub fn switch_workspace(&self, workspace_id: i32) -> Result<(), ServiceError> {
        if let Some(client) = &self.inner.hyprland {
            client.dispatch_workspace(workspace_id)?;
            self.refresh_hyprland();
            return Ok(());
        }
        // Preview/demo fallback so the interactive workspace strip works standalone too.
        self.inner.mutate_slice(ServiceSlice::Hyprland, |snap| {
            if snap.hyprland.active_workspace_id == workspace_id {
                return false;
            }
            snap.hyprland.active_workspace_id = workspace_id;
            if let Some(mon) = snap.hyprland.monitors.first_mut() {
                mon.active_workspace_id = workspace_id;
            }
            snap.hyprland.active_window = Some(HyprlandWindow {
                address: format!("0xdemo{workspace_id}"),
                class: "runeshell-preview".to_owned(),
                title: format!("Workspace {workspace_id} — Preview Mode"),
                workspace_id,
            });
            true
        });
        Ok(())
    }

    /// Executes a command via Hyprland `dispatch exec` (or directly via `sh -c` in preview mode).
    ///
    /// # Errors
    /// Returns [`ServiceError`] if spawning fails.
    pub fn spawn_command(&self, command: &str) -> Result<(), ServiceError> {
        if let Some(client) = &self.inner.hyprland {
            client.dispatch_exec(command)
        } else {
            std::process::Command::new("sh")
                .arg("-c")
                .arg(command)
                .spawn()?;
            Ok(())
        }
    }

    /// Reloads the live Hyprland configuration when connected.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if Hyprland is unavailable or rejects the reload.
    pub fn reload_hyprland(&self) -> Result<(), ServiceError> {
        let client = self
            .inner
            .hyprland
            .as_ref()
            .ok_or(ServiceError::HyprlandUnavailable)?;
        client.reload()
    }

    /// Refreshes the `omarchy-startmenu` launcher daemon availability snapshot.
    pub fn refresh_launcher(&self) {
        self.inner.refresh_launcher();
    }

    /// Toggles the `../startmenu-concept` launcher at `route` (`"root"`, `"apps"`, etc.).
    ///
    /// # Errors
    /// Returns [`ServiceError`] if the launcher daemon and binary are both unavailable.
    pub fn toggle_launcher(&self, route: &str) -> Result<String, ServiceError> {
        let res = self.inner.launcher.toggle(route);
        self.refresh_launcher();
        res
    }

    /// Opens the `omarchy-startmenu` Settings window.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if the launcher cannot open Settings.
    pub fn open_launcher_settings(&self) -> Result<(), ServiceError> {
        self.inner.launcher.open_settings()
    }

    /// Asks the running `omarchy-startmenu` daemon to refresh its menus and live theme.
    pub fn notify_launcher_refresh(&self) {
        let _ = self.inner.launcher.refresh();
    }

    /// Shuts down the launcher daemon if this session owns an isolated dev socket.
    pub fn quit_isolated_launcher(&self) {
        self.inner.launcher.quit_if_isolated();
    }

    /// Toggles Hokum Do Not Disturb and broadcasts the updated state immediately.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if Hokum is unavailable or rejects the toggle.
    pub fn toggle_dnd(&self) -> Result<bool, ServiceError> {
        let next_dnd = self.inner.hokum.toggle_dnd()?;
        self.inner.mutate_slice(ServiceSlice::Hokum, |snap| {
            let next = HokumSnapshot {
                available: true,
                daemon_ready: true,
                dnd: next_dnd,
            };
            if snap.hokum != next {
                snap.hokum = next;
                true
            } else {
                false
            }
        });
        Ok(next_dnd)
    }

    /// Dismisses the newest Hokum notification card, or all cards when `all` is `true`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if Hokum cannot be reached.
    pub fn dismiss_notification(&self, all: bool) -> Result<(), ServiceError> {
        self.inner.hokum.dismiss(all)
    }

    /// Invokes the newest Hokum notification card's default action.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if Hokum cannot be reached.
    pub fn invoke_notification(&self) -> Result<(), ServiceError> {
        self.inner.hokum.invoke()
    }

    /// Opens Hokum's Control Center window on `section` (`Notifications`, `Sound`, `Bluetooth`).
    ///
    /// # Errors
    /// Returns [`ServiceError`] if Hokum is unavailable or fails to spawn.
    pub fn open_hokum(&self, section: HokumSection) -> Result<(), ServiceError> {
        self.inner.hokum.open(section)
    }

    /// Sends a sample notification via `notify-send` for testing Hokum cards.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if `notify-send` fails.
    pub fn send_test_notification(&self) -> Result<(), ServiceError> {
        self.inner.hokum.send_test_notification()
    }

    fn record_watcher(&self, guard: WatchGuard) {
        self.inner
            .watchers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(guard);
    }

    fn record_task(&self, task: tokio::task::JoinHandle<()>) {
        self.inner
            .tasks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(task);
    }
}

fn duration_until_next_second() -> Duration {
    let subsec_nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    let remaining_nanos = 1_000_000_000u64
        .saturating_sub(u64::from(subsec_nanos))
        .max(20_000_000);
    // Add 10ms grace so Local::now() has definitively rolled past the boundary.
    Duration::from_nanos(remaining_nanos + 10_000_000)
}
