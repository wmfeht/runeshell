//! Reactive system and compositor services backing `runeshell` surfaces.

pub mod background;
pub mod bluetooth;
pub mod clipboard_history;
pub mod clock;
pub mod config;
pub mod fcitx5;
pub mod fs_watch;
pub mod hokum;
pub mod hyprland;
pub mod idle;
pub mod io_host;
pub mod launcher;
pub mod media;
pub mod network;
pub mod pam;
pub mod pipewire;
pub mod polkit;
pub mod power;
pub mod theme;
pub mod theme_catalog;
pub mod thumbnails;
pub mod tray;
pub mod tz;

use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use background::{BackgroundPaths, BackgroundService, BackgroundState, is_video_path};
pub use clock::ClockSnapshot;
pub use config::{
    BarBackground, BarConfig, BarLayout, BarPosition, BarZone, HyprlandGeometry, IdleConfig,
    ShellConfig, ShellStyleConfig, WidgetEntry,
};
pub use fcitx5::{Fcitx5Group, Fcitx5InputMethod, Fcitx5Profile, Fcitx5Service, Fcitx5Snapshot};
pub use fs_watch::{WatchGuard, WatchTarget};
pub use hokum::{HokumClient, HokumSection, HokumSnapshot};
pub use hyprland::{
    HyprlandClient, HyprlandClientInfo, HyprlandDevices, HyprlandEventBatch, HyprlandKeyboard,
    HyprlandMonitor, HyprlandMouse, HyprlandSnapshot, HyprlandWindow, HyprlandWorkspace,
};
pub use idle::{IdleService, IdleSnapshot};
pub use io_host::{
    HttpHostRequest, HttpHostResponse, ProcessRunResult, ProcessRunSpec, ProcessSpawnSpec,
    TcpSocketManager, UnixSocketManager,
};
pub use launcher::{LauncherClient, LauncherSnapshot};
pub use media::{MediaService, MediaSnapshot, MprisPlayer, PlaybackStatus};
pub use network::{
    ConnectivityState, IfaceByteCounters, NetworkDeviceInfo, NetworkKind, NetworkService,
    NetworkSnapshot, NetworkStats, WifiAccessPoint,
};
pub use pam::{
    DEFAULT_PAM_DIR, DEFAULT_PAM_SERVICE, FALLBACK_PAM_SERVICE, MockPamAuthenticator,
    PamAuthResult, PamAuthenticator, SecretBuffer, SystemPamAuthenticator, current_username,
    is_pam_service_configured, is_pam_service_configured_in, map_pam_status, resolve_pam_service,
    resolve_pam_service_in, resolve_username_with, zeroize_bytes,
};
pub use pipewire::{MicPeakSnapshot, PipeWireNode, PipeWireService, PipeWireSnapshot};
pub use power::{
    BatterySnapshot, BatteryState, BatteryUsageHistory, BatteryUsageSample, HourlyBatteryBucket,
    PowerProfileSnapshot, PowerService, PowerSnapshot,
};
pub use startmenu_style::{
    CornerRoundness, HyprlandBorder, LauncherSettings, ScrollBar, ScrollBarLook, ScrollBarMode,
    ScrollbarHoverWidth, SurfaceEffects, TransparencySettings, bounded_scroll_with_bar,
    hyprland_border_overlay, scrollbar,
};
pub use theme::{LiveOmarchyDisk, ShellTheme, ThemeSource};
pub use theme_catalog::{
    BackgroundEntry, CurrentThemeInfo, ThemeCatalogPaths, ThemeCatalogService, ThemeEntry,
    ThemePalette,
};
pub use thumbnails::{ThumbnailManager, ThumbnailReady};
pub use tray::{TrayItem, TrayMenuItem, TrayPixmapMeta, TrayService, TraySnapshot, TrayStatus};
pub use tz::{
    DaylightKind, DaylightTimes, LunarPhase, LunarPhaseName, SolarPosition, TimezoneInfo,
};

#[cfg(test)]
mod tests;

const RUNTIME_WORKER_THREADS: usize = 2;
const RUNTIME_MAX_BLOCKING_THREADS: usize = 8;
const RUNTIME_BLOCKING_KEEP_ALIVE: Duration = Duration::from_secs(10);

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
    #[error("D-Bus service error: {0}")]
    Dbus(String),
    #[error("HTTP request error: {0}")]
    Http(String),
    #[error("invalid service arguments: {0}")]
    InvalidArgs(String),
    #[error("unsupported service method: {0}")]
    Unsupported(String),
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
    Tray,
    Media,
    Network,
    Power,
    PipeWire,
    Idle,
    Fcitx5,
}

impl ServiceSlice {
    /// All reactive domains in canonical order.
    pub const ALL: [Self; 14] = [
        Self::Hyprland,
        Self::Theme,
        Self::Clock,
        Self::Hokum,
        Self::Launcher,
        Self::Config,
        Self::Geometry,
        Self::Tray,
        Self::Media,
        Self::Network,
        Self::Power,
        Self::PipeWire,
        Self::Idle,
        Self::Fcitx5,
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
    pub tray: u64,
    pub media: u64,
    pub network: u64,
    pub power: u64,
    pub pipewire: u64,
    pub idle: u64,
    pub fcitx5: u64,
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
            tray: 1,
            media: 1,
            network: 1,
            power: 1,
            pipewire: 1,
            idle: 1,
            fcitx5: 1,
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
            ServiceSlice::Tray => &mut self.tray,
            ServiceSlice::Media => &mut self.media,
            ServiceSlice::Network => &mut self.network,
            ServiceSlice::Power => &mut self.power,
            ServiceSlice::PipeWire => &mut self.pipewire,
            ServiceSlice::Idle => &mut self.idle,
            ServiceSlice::Fcitx5 => &mut self.fcitx5,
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
            ServiceSlice::Tray => self.tray,
            ServiceSlice::Media => self.media,
            ServiceSlice::Network => self.network,
            ServiceSlice::Power => self.power,
            ServiceSlice::PipeWire => self.pipewire,
            ServiceSlice::Idle => self.idle,
            ServiceSlice::Fcitx5 => self.fcitx5,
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
    pub tray: TraySnapshot,
    pub media: MediaSnapshot,
    pub network: NetworkSnapshot,
    pub power: PowerSnapshot,
    pub pipewire: PipeWireSnapshot,
    pub idle: IdleSnapshot,
    pub fcitx5: Fcitx5Snapshot,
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
        let idle = IdleService::offline().snapshot();
        let fcitx5 = Fcitx5Service::offline().snapshot();
        let power = PowerService::offline().snapshot();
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
            tray: TraySnapshot::default(),
            media: MediaSnapshot::default(),
            network: NetworkSnapshot::default(),
            power,
            pipewire: PipeWireSnapshot::default(),
            idle,
            fcitx5,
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
            .max_blocking_threads(RUNTIME_MAX_BLOCKING_THREADS)
            .thread_keep_alive(RUNTIME_BLOCKING_KEEP_ALIVE)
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
enum LauncherSettingsSource {
    /// Production: reads `LauncherSettings::load_live()` and watches `LauncherSettings::default_path()`.
    Live,
    /// Explicit path (for isolated tests): reads `LauncherSettings::load_from` and watches it.
    Explicit(PathBuf),
    /// Headless isolated tests without a settings file: always uses `LauncherSettings::default()`.
    DefaultOnly,
}

#[derive(Clone, Debug)]
struct ConfigPaths {
    shell_json: Option<PathBuf>,
    shell_toml: Option<PathBuf>,
    theme_dir: Option<PathBuf>,
    launcher_settings: LauncherSettingsSource,
}

impl ConfigPaths {
    fn default_live() -> Self {
        Self {
            shell_json: None,
            shell_toml: None,
            theme_dir: None,
            launcher_settings: LauncherSettingsSource::Live,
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

    fn watched_launcher_settings_path(&self) -> Option<PathBuf> {
        match &self.launcher_settings {
            LauncherSettingsSource::Live => startmenu_style::LauncherSettings::default_path(),
            LauncherSettingsSource::Explicit(path) => Some(path.clone()),
            LauncherSettingsSource::DefaultOnly => None,
        }
    }

    fn load_launcher_settings(&self) -> startmenu_style::LauncherSettings {
        match &self.launcher_settings {
            LauncherSettingsSource::Live => theme::load_live_shell_settings(),
            LauncherSettingsSource::Explicit(path) => {
                if let Ok(raw) = std::fs::read_to_string(path) {
                    startmenu_style::LauncherSettings::parse_tolerant(&raw)
                } else {
                    theme::default_shell_settings()
                }
            }
            LauncherSettingsSource::DefaultOnly => theme::default_shell_settings(),
        }
    }

    fn load_theme(&self, source: &ThemeSource) -> ShellTheme {
        let theme_dir = self.resolved_theme_dir();
        let settings = self.load_launcher_settings();
        let live_hyprland = (matches!(self.launcher_settings, LauncherSettingsSource::Live)
            && theme::may_use_hyprland_border(&settings))
        .then(startmenu_style::read_live_hyprland_border_raw)
        .flatten();
        ShellTheme::load_from_dir_with_settings_and_hyprland(
            source,
            &theme_dir,
            &settings,
            live_hyprland.as_ref(),
        )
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
    hokum_theme_sync: Arc<AtomicBool>,
    hokum_sync_gen: Arc<AtomicU64>,
    hokum_sync_lock: Arc<Mutex<()>>,
    tray: TrayService,
    media: MediaService,
    network: NetworkService,
    power: PowerService,
    pipewire: PipeWireService,
    idle: IdleService,
    fcitx5: Fcitx5Service,
    theme_catalog: ThemeCatalogService,
    thumbnails: ThumbnailManager,
    preview_theme_slug: Mutex<Option<String>>,
    offline_mode: bool,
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
        self.idle.stop();
        self.fcitx5.stop();
        self.thumbnails.shutdown();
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

    fn sync_hokum_theme_if_enabled(&self, theme: &ShellTheme, reason: &'static str) {
        if !self.hokum_theme_sync.load(Ordering::Acquire) {
            return;
        }
        let sync_gen = self
            .hokum_sync_gen
            .fetch_add(1, Ordering::AcqRel)
            .wrapping_add(1);
        let hokum = self.hokum.clone();
        let hokum_theme_sync = Arc::clone(&self.hokum_theme_sync);
        let hokum_sync_gen = Arc::clone(&self.hokum_sync_gen);
        let hokum_sync_lock = Arc::clone(&self.hokum_sync_lock);
        let theme_for_hokum = theme.clone();
        self.runtime_handle.spawn_blocking(move || {
            let _guard = hokum_sync_lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if sync_gen != hokum_sync_gen.load(Ordering::Acquire)
                || !hokum_theme_sync.load(Ordering::Acquire)
            {
                return;
            }
            if let Err(err) = hokum.sync_theme(&theme_for_hokum) {
                tracing::warn!(error = %err, reason, "failed to sync Hokum theme");
            }
        });
    }

    fn reload_theme(&self) {
        *self
            .preview_theme_slug
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        let source = self.snapshot().theme_source;
        let next = self.config_paths.load_theme(&source);
        self.sync_hokum_theme_if_enabled(&next, "reload");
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
        let tray = TrayService::offline();
        let media = MediaService::offline();
        let network = NetworkService::offline();
        let power = PowerService::offline();
        let pipewire = PipeWireService::offline();
        let idle = IdleService::offline();
        let fcitx5 = Fcitx5Service::offline();
        let catalog_paths = ThemeCatalogPaths::live();
        let thumbnails = ThumbnailManager::new(catalog_paths.thumbnail_cache_dir.clone());
        let theme_catalog = ThemeCatalogService::new(catalog_paths);
        let mut initial = ShellSnapshot::capture(theme_source, demo_if_disconnected);
        initial.power = power.snapshot();
        initial.idle = idle.snapshot();
        initial.fcitx5 = fcitx5.snapshot();
        let inner = Arc::new(ServiceHubInner {
            state: RwLock::new(initial),
            subscribers: Mutex::new(Vec::new()),
            hyprland,
            launcher,
            hokum,
            hokum_theme_sync: Arc::new(AtomicBool::new(true)),
            hokum_sync_gen: Arc::new(AtomicU64::new(0)),
            hokum_sync_lock: Arc::new(Mutex::new(())),
            tray,
            media,
            network,
            power,
            pipewire,
            idle,
            fcitx5,
            theme_catalog,
            thumbnails,
            preview_theme_slug: Mutex::new(None),
            offline_mode: false,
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
    /// live host Hyprland, D-Bus, PipeWire, launcher, or Hokum sockets/binaries (ideal for
    /// deterministic headless tests even when run inside a live Hyprland session).
    #[must_use]
    pub fn with_explicit_paths(
        theme_source: ThemeSource,
        demo_if_disconnected: bool,
        shell_json: PathBuf,
        shell_toml: PathBuf,
        theme_dir: PathBuf,
    ) -> Self {
        Self::with_explicit_paths_and_settings(
            theme_source,
            demo_if_disconnected,
            shell_json,
            shell_toml,
            theme_dir,
            None,
        )
    }

    /// Creates an offline [`ServiceHub`] pinned to explicit config, theme, and optional launcher
    /// `settings.toml` paths. When `settings_path` is `None`, default [`LauncherSettings`] are used
    /// so tests are isolated from the host user's `~/.config/omarchy-startmenu/settings.toml`.
    #[must_use]
    pub fn with_explicit_paths_and_settings(
        theme_source: ThemeSource,
        demo_if_disconnected: bool,
        shell_json: PathBuf,
        shell_toml: PathBuf,
        theme_dir: PathBuf,
        settings_path: Option<PathBuf>,
    ) -> Self {
        Self::with_explicit_paths_inner(
            theme_source,
            demo_if_disconnected,
            shell_json,
            shell_toml,
            theme_dir,
            settings_path,
            None,
            None,
        )
    }

    /// Creates an offline [`ServiceHub`] with explicit config, theme, optional launcher settings,
    /// and explicit [`ThemeCatalogPaths`] (for deterministic tests of theme catalog & preview).
    #[must_use]
    pub fn with_explicit_paths_and_catalog(
        theme_source: ThemeSource,
        demo_if_disconnected: bool,
        shell_json: PathBuf,
        shell_toml: PathBuf,
        settings_path: Option<PathBuf>,
        catalog_paths: ThemeCatalogPaths,
    ) -> Self {
        let theme_dir = catalog_paths.current_dir.clone();
        Self::with_explicit_paths_inner(
            theme_source,
            demo_if_disconnected,
            shell_json,
            shell_toml,
            theme_dir,
            settings_path,
            None,
            Some(catalog_paths),
        )
    }

    #[cfg(test)]
    pub(crate) fn with_explicit_paths_catalog_and_hokum(
        theme_source: ThemeSource,
        demo_if_disconnected: bool,
        shell_json: PathBuf,
        shell_toml: PathBuf,
        settings_path: Option<PathBuf>,
        catalog_paths: ThemeCatalogPaths,
        hokum_config_home: Option<PathBuf>,
    ) -> Self {
        let theme_dir = catalog_paths.current_dir.clone();
        Self::with_explicit_paths_inner(
            theme_source,
            demo_if_disconnected,
            shell_json,
            shell_toml,
            theme_dir,
            settings_path,
            hokum_config_home,
            Some(catalog_paths),
        )
    }

    #[cfg(test)]
    pub(crate) fn with_explicit_paths_and_hokum_config_home(
        theme_source: ThemeSource,
        demo_if_disconnected: bool,
        shell_json: PathBuf,
        shell_toml: PathBuf,
        theme_dir: PathBuf,
        settings_path: Option<PathBuf>,
        hokum_config_home: Option<PathBuf>,
    ) -> Self {
        Self::with_explicit_paths_inner(
            theme_source,
            demo_if_disconnected,
            shell_json,
            shell_toml,
            theme_dir,
            settings_path,
            hokum_config_home,
            None,
        )
    }

    #[expect(clippy::too_many_arguments, reason = "internal test-isolation builder")]
    fn with_explicit_paths_inner(
        theme_source: ThemeSource,
        demo_if_disconnected: bool,
        shell_json: PathBuf,
        shell_toml: PathBuf,
        theme_dir: PathBuf,
        settings_path: Option<PathBuf>,
        hokum_config_home: Option<PathBuf>,
        explicit_catalog: Option<ThemeCatalogPaths>,
    ) -> Self {
        let (owned_rt, handle) = OwnedRuntime::new();
        let launcher = LauncherClient::from_paths(None, false, None);
        let hokum = HokumClient::from_paths(None, hokum_config_home);
        let state_root = shell_json
            .parent()
            .unwrap_or_else(|| std::path::Path::new("."))
            .join(".offline-state");
        let tray = TrayService::offline();
        let media = MediaService::offline();
        let network = NetworkService::with_sys_net_root(state_root.join("sys-net"));
        let power = PowerService::with_usage_path(state_root.join("battery/usage.json"));
        let pipewire = PipeWireService::offline();
        let idle = IdleService::with_flag_path(state_root.join("indicators/stay-awake"));
        let fcitx5 = Fcitx5Service::with_profile_path(state_root.join("fcitx5/profile"));
        let catalog_paths = explicit_catalog
            .unwrap_or_else(|| ThemeCatalogPaths::isolated(&state_root, theme_dir.clone()));
        let thumbnails = ThumbnailManager::new(catalog_paths.thumbnail_cache_dir.clone());
        let theme_catalog = ThemeCatalogService::new(catalog_paths);
        let hypr_snap = if demo_if_disconnected {
            HyprlandSnapshot::preview_demo()
        } else {
            HyprlandSnapshot::disconnected()
        };
        let geometry = HyprlandGeometry::default();
        let config = ShellConfig::load_from_path(&shell_json).unwrap_or_default();
        let style = ShellStyleConfig::load_from_path(&shell_toml).unwrap_or_default();
        let config_paths = ConfigPaths {
            shell_json: Some(shell_json),
            shell_toml: Some(shell_toml),
            theme_dir: Some(theme_dir),
            launcher_settings: match settings_path {
                Some(path) => LauncherSettingsSource::Explicit(path),
                None => LauncherSettingsSource::DefaultOnly,
            },
        };
        let theme = config_paths.load_theme(&theme_source);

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
            tray: tray.snapshot(),
            media: media.snapshot(),
            network: network.snapshot(),
            power: power.snapshot(),
            pipewire: pipewire.snapshot(),
            idle: idle.snapshot(),
            fcitx5: fcitx5.snapshot(),
            slices: SliceRevisions::initial(),
            revision: 1,
        };

        let inner = Arc::new(ServiceHubInner {
            state: RwLock::new(initial),
            subscribers: Mutex::new(Vec::new()),
            hyprland: None,
            launcher,
            hokum,
            hokum_theme_sync: Arc::new(AtomicBool::new(true)),
            hokum_sync_gen: Arc::new(AtomicU64::new(0)),
            hokum_sync_lock: Arc::new(Mutex::new(())),
            tray,
            media,
            network,
            power,
            pipewire,
            idle,
            fcitx5,
            theme_catalog,
            thumbnails,
            preview_theme_slug: Mutex::new(None),
            offline_mode: true,
            running: Arc::new(AtomicBool::new(false)),
            runtime_handle: handle,
            config_paths,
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

        // 3. Omarchy live theme + launcher `settings.toml` `inotify` watcher
        {
            let inner = Arc::clone(&self.inner);
            let theme_dir = self.inner.config_paths.resolved_theme_dir();
            let settings_path = self.inner.config_paths.watched_launcher_settings_path();
            let last_disk = Arc::new(Mutex::new(LiveOmarchyDisk::read_from(&theme_dir)));
            let last_background = Arc::new(Mutex::new(inner.theme_catalog.current_background()));
            let last_settings = Arc::new(Mutex::new(
                settings_path
                    .as_deref()
                    .and_then(|p| std::fs::read_to_string(p).ok()),
            ));
            let targets =
                fs_watch::theme_watch_targets_with_settings(&theme_dir, settings_path.as_deref());

            match fs_watch::spawn_debounced_watcher(
                &rt,
                targets,
                fs_watch::DEFAULT_DEBOUNCE,
                Arc::clone(&self.inner.running),
                move || {
                    let settings_changed = if let Some(path) = settings_path.as_deref() {
                        let current_settings = std::fs::read_to_string(path).ok();
                        if let Some(ref raw) = current_settings
                            && let Err(err) = toml::from_str::<toml::Table>(raw)
                        {
                            tracing::warn!(
                                path = %path.display(),
                                error = %err,
                                "ignoring malformed settings.toml during live theme reload"
                            );
                            false
                        } else {
                            let mut guard = last_settings
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            if *guard != current_settings {
                                *guard = current_settings;
                                true
                            } else {
                                false
                            }
                        }
                    } else {
                        false
                    };

                    // Ignore transient `None` mid-write (e.g. `theme.name` written before
                    // `theme/colors.toml` is readable) to avoid flashing the fallback theme.
                    let disk_changed =
                        if let Some(current_disk) = LiveOmarchyDisk::read_from(&theme_dir) {
                            let mut guard = last_disk
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            if guard.as_ref() != Some(&current_disk) {
                                *guard = Some(current_disk);
                                matches!(inner.snapshot().theme_source, ThemeSource::OmarchyLive)
                            } else {
                                false
                            }
                        } else {
                            false
                        };

                    let background_changed = {
                        let current_bg = inner.theme_catalog.current_background();
                        let mut guard = last_background
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        if *guard != current_bg {
                            *guard = current_bg;
                            true
                        } else {
                            false
                        }
                    };

                    if settings_changed || disk_changed {
                        if disk_changed {
                            inner.theme_catalog.invalidate_cache();
                        }
                        inner.reload_theme();
                    } else if background_changed {
                        inner.theme_catalog.invalidate_cache();
                        inner.mutate_slice(ServiceSlice::Theme, |_| true);
                    }
                },
            ) {
                Ok(guard) => self.record_watcher(guard),
                Err(err) => {
                    tracing::warn!(error = %err, "failed to start inotify theme watcher");
                }
            }
        }

        // 3b. Theme & background catalog directory watcher (`user_themes`, `system_themes`, `user_backgrounds`)
        {
            let inner = Arc::clone(&self.inner);
            let targets = fs_watch::theme_catalog_watch_targets(self.inner.theme_catalog.paths());
            match fs_watch::spawn_debounced_watcher(
                &rt,
                targets,
                fs_watch::DEFAULT_DEBOUNCE,
                Arc::clone(&self.inner.running),
                move || {
                    inner.theme_catalog.invalidate_cache();
                    inner.mutate_slice(ServiceSlice::Theme, |_| true);
                },
            ) {
                Ok(guard) => self.record_watcher(guard),
                Err(err) => {
                    tracing::warn!(error = %err, "failed to start inotify theme catalog watcher");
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

        // 5. Launcher readiness watcher (async, offloads socket check to blocking pool; backs off
        //    to 30s when no standalone external startmenu daemon socket is present).
        {
            let inner = Arc::clone(&self.inner);
            let running = Arc::clone(&self.inner.running);
            let rt_blocking = rt.clone();
            let task = rt.spawn(async move {
                let mut offline_backoff = Duration::from_secs(3);
                while running.load(Ordering::Acquire) {
                    let inner_check = Arc::clone(&inner);
                    let _ = rt_blocking
                        .spawn_blocking(move || inner_check.refresh_launcher())
                        .await;
                    let delay = if inner.snapshot().launcher.daemon_ready {
                        offline_backoff = Duration::from_secs(3);
                        Duration::from_secs(5)
                    } else {
                        let d = offline_backoff;
                        offline_backoff = (offline_backoff * 2).min(Duration::from_secs(30));
                        d
                    };
                    tokio::time::sleep(delay).await;
                }
            });
            self.record_task(task);
        }

        // 6. Hokum initial theme sync (non-blocking) & DND watcher
        if !self.inner.offline_mode {
            {
                let theme = self.snapshot().theme;
                self.inner.sync_hokum_theme_if_enabled(&theme, "initial");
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

            // 7. Native D-Bus & system host services (skipped in `with_explicit_paths` offline mode)
            {
                let inner = Arc::clone(&self.inner);
                let task =
                    self.inner
                        .tray
                        .start(&rt, Arc::clone(&self.inner.running), move |next| {
                            inner.mutate_slice(ServiceSlice::Tray, |snap| {
                                if snap.tray != next {
                                    snap.tray = next;
                                    true
                                } else {
                                    false
                                }
                            });
                        });
                self.record_task(task);
            }
            {
                let inner = Arc::clone(&self.inner);
                let task =
                    self.inner
                        .media
                        .start(&rt, Arc::clone(&self.inner.running), move |next| {
                            inner.mutate_slice(ServiceSlice::Media, |snap| {
                                if snap.media != next {
                                    snap.media = next;
                                    true
                                } else {
                                    false
                                }
                            });
                        });
                self.record_task(task);
            }
            {
                let inner = Arc::clone(&self.inner);
                let task =
                    self.inner
                        .network
                        .start(&rt, Arc::clone(&self.inner.running), move |next| {
                            inner.mutate_slice(ServiceSlice::Network, |snap| {
                                if snap.network != next {
                                    snap.network = next;
                                    true
                                } else {
                                    false
                                }
                            });
                        });
                self.record_task(task);
            }
            {
                let inner = Arc::clone(&self.inner);
                let task =
                    self.inner
                        .power
                        .start(&rt, Arc::clone(&self.inner.running), move |next| {
                            inner.mutate_slice(ServiceSlice::Power, |snap| {
                                if snap.power != next {
                                    snap.power = next;
                                    true
                                } else {
                                    false
                                }
                            });
                        });
                self.record_task(task);
            }
            {
                let inner = Arc::clone(&self.inner);
                let task =
                    self.inner
                        .pipewire
                        .start(&rt, Arc::clone(&self.inner.running), move |next| {
                            let active_apps = next.active_playback_apps.clone();
                            inner.mutate_slice(ServiceSlice::PipeWire, |snap| {
                                if snap.pipewire != next {
                                    snap.pipewire = next;
                                    true
                                } else {
                                    false
                                }
                            });
                            if let Some(media_next) = inner.media.set_active_audio_apps(active_apps)
                            {
                                inner.mutate_slice(ServiceSlice::Media, |snap| {
                                    if snap.media != media_next {
                                        snap.media = media_next;
                                        true
                                    } else {
                                        false
                                    }
                                });
                            }
                        });
                self.record_task(task);
            }
            {
                let inner = Arc::clone(&self.inner);
                let task = self.inner.idle.start(
                    &rt,
                    Arc::clone(&self.inner.running),
                    true,
                    move |next| {
                        inner.mutate_slice(ServiceSlice::Idle, |snap| {
                            if snap.idle != next {
                                snap.idle = next;
                                true
                            } else {
                                false
                            }
                        });
                    },
                );
                self.record_task(task);
            }
            {
                let inner = Arc::clone(&self.inner);
                let task = self.inner.fcitx5.start(
                    &rt,
                    Arc::clone(&self.inner.running),
                    true,
                    move |next| {
                        inner.mutate_slice(ServiceSlice::Fcitx5, |snap| {
                            if snap.fcitx5 != next {
                                snap.fcitx5 = next;
                                true
                            } else {
                                false
                            }
                        });
                    },
                );
                self.record_task(task);
            }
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

    /// Enables or disables live synchronization of RuneShell's theme into Hokum's
    /// `themes/runeshell.kdl`. Enabling immediately writes the real active theme (never a
    /// transient in-memory preview theme).
    pub fn set_hokum_theme_sync(&self, enabled: bool) {
        self.inner
            .hokum_theme_sync
            .store(enabled, Ordering::Release);
        if enabled {
            let theme = if self.preview_theme_slug().is_some() {
                let source = self.snapshot().theme_source;
                self.inner.config_paths.load_theme(&source)
            } else {
                self.snapshot().theme
            };
            self.inner.sync_hokum_theme_if_enabled(&theme, "enable");
        } else {
            self.inner.hokum_sync_gen.fetch_add(1, Ordering::AcqRel);
        }
    }

    /// Returns whether live Hokum theme synchronization is currently enabled.
    #[must_use]
    pub fn hokum_theme_sync(&self) -> bool {
        self.inner.hokum_theme_sync.load(Ordering::Acquire)
    }

    /// Switches to a new [`ThemeSource`] and broadcasts immediately across all surfaces.
    pub fn set_theme_source(&self, source: ThemeSource) {
        *self
            .inner
            .preview_theme_slug
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        let next = self.inner.config_paths.load_theme(&source);
        self.inner.sync_hokum_theme_if_enabled(&next, "switch");
        self.inner.mutate_slice(ServiceSlice::Theme, |snap| {
            snap.theme_source = source;
            snap.theme = next;
            true
        });
    }

    /// Applies or clears a transient in-memory theme preview without mutating any files on disk
    /// (nor writing Hokum's theme file).
    ///
    /// - `Some(slug)` loads the previewed theme's `colors.toml` from [`ThemeCatalogService`] into
    ///   [`ShellTheme`] and publishes a [`ServiceSlice::Theme`] update.
    /// - `None` clears the preview, immediately restores the real active theme, and publishes a
    ///   [`ServiceSlice::Theme`] update.
    ///
    /// # Errors
    /// Returns [`ServiceError::InvalidArgs`] if `slug` is invalid or cannot be loaded/parsed.
    pub fn set_theme_preview(&self, slug: Option<&str>) -> Result<(), ServiceError> {
        match slug {
            Some(raw_slug) => {
                let valid_slug = theme_catalog::validate_theme_slug(raw_slug)?;
                let colors_toml = self
                    .inner
                    .theme_catalog
                    .read_theme_colors_toml(valid_slug)
                    .ok_or_else(|| {
                        ServiceError::InvalidArgs(format!(
                            "theme `{valid_slug}` has no readable colors.toml"
                        ))
                    })?;
                let settings = self.inner.config_paths.load_launcher_settings();
                let preview_theme =
                    ShellTheme::from_omarchy_colors_toml(valid_slug, &colors_toml, &settings, None)
                        .ok_or_else(|| {
                            ServiceError::InvalidArgs(format!(
                                "failed to parse colors.toml for preview theme `{valid_slug}`"
                            ))
                        })?;
                *self
                    .inner
                    .preview_theme_slug
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) =
                    Some(valid_slug.to_owned());
                self.inner.mutate_slice(ServiceSlice::Theme, |snap| {
                    snap.theme = preview_theme;
                    true
                });
                Ok(())
            }
            None => {
                *self
                    .inner
                    .preview_theme_slug
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
                let source = self.snapshot().theme_source;
                let restored = self.inner.config_paths.load_theme(&source);
                self.inner.mutate_slice(ServiceSlice::Theme, |snap| {
                    snap.theme = restored;
                    true
                });
                Ok(())
            }
        }
    }

    /// Returns the currently previewed theme slug if a transient in-memory preview is active.
    #[must_use]
    pub fn preview_theme_slug(&self) -> Option<String> {
        self.inner
            .preview_theme_slug
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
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

    /// Returns `true` when constructed via [`Self::with_explicit_paths`] (offline/headless mode).
    #[must_use]
    pub fn is_offline(&self) -> bool {
        self.inner.offline_mode
    }

    /// Returns a handle to the [`TrayService`].
    #[must_use]
    pub fn tray(&self) -> &TrayService {
        &self.inner.tray
    }

    /// Returns a handle to the [`MediaService`].
    #[must_use]
    pub fn media(&self) -> &MediaService {
        &self.inner.media
    }

    /// Returns a handle to the [`NetworkService`].
    #[must_use]
    pub fn network(&self) -> &NetworkService {
        &self.inner.network
    }

    /// Returns a handle to the [`PowerService`].
    #[must_use]
    pub fn power(&self) -> &PowerService {
        &self.inner.power
    }

    /// Returns a handle to the [`PipeWireService`].
    #[must_use]
    pub fn pipewire(&self) -> &PipeWireService {
        &self.inner.pipewire
    }

    /// Returns a handle to the [`IdleService`].
    #[must_use]
    pub fn idle(&self) -> &IdleService {
        &self.inner.idle
    }

    /// Returns a handle to the [`Fcitx5Service`].
    #[must_use]
    pub fn fcitx5(&self) -> &Fcitx5Service {
        &self.inner.fcitx5
    }

    /// Returns a handle to the native Rust [`ThemeCatalogService`].
    #[must_use]
    pub fn theme_catalog(&self) -> &ThemeCatalogService {
        &self.inner.theme_catalog
    }

    /// Returns a handle to the 3-tier [`ThumbnailManager`].
    #[must_use]
    pub fn thumbnail_manager(&self) -> &ThumbnailManager {
        &self.inner.thumbnails
    }

    fn run_async<F, T>(&self, fut: F) -> T
    where
        F: Future<Output = T> + Send,
        T: Send,
    {
        if tokio::runtime::Handle::try_current().is_ok() {
            let handle = self.inner.runtime_handle.clone();
            std::thread::scope(|s| s.spawn(move || handle.block_on(fut)).join())
                .expect("runeshell async service dispatch thread panicked")
        } else {
            self.inner.runtime_handle.block_on(fut)
        }
    }

    /// Dispatches a JSON domain call matching `runeshell-luau::ServiceDomain` (`hyprland`,
    /// `launcher`, `hokum`, `tray`, `mpris`, `network`, `upower`, `power_profiles`, `pipewire`,
    /// `idle`, `fcitx5`).
    ///
    /// # Errors
    /// Returns [`ServiceError`] if the domain or method is unsupported, arguments are invalid, or
    /// the underlying host service fails.
    pub fn query_domain(
        &self,
        domain_name: &str,
        method: &str,
        args: serde_json::Value,
    ) -> Result<serde_json::Value, ServiceError> {
        let domain = domain_name.trim().to_ascii_lowercase();
        let method = method.trim();
        match domain.as_str() {
            "hyprland" => self.query_hyprland(method, &args),
            "launcher" => self.query_launcher(method, &args),
            "hokum" => self.query_hokum(method, &args),
            "tray" => self.query_tray(method, &args),
            "mpris" | "media" => self.query_media(method, &args),
            "network" => self.query_network(method, &args),
            "upower" | "power" => self.query_upower(method, &args),
            "power_profiles" | "power-profiles" => self.query_power_profiles(method, &args),
            "pipewire" => self.query_pipewire(method, &args),
            "idle" => self.query_idle(method, &args),
            "fcitx5" => self.query_fcitx5(method, &args),
            "theme" => self.query_theme(method, &args),
            _ => Err(ServiceError::Unsupported(format!(
                "unknown service domain: {domain_name}"
            ))),
        }
    }

    fn query_hyprland(
        &self,
        method: &str,
        args: &serde_json::Value,
    ) -> Result<serde_json::Value, ServiceError> {
        let snap = self.snapshot().hyprland;
        match method {
            "workspaces" => Ok(serde_json::to_value(&snap.workspaces)?),
            "monitors" => Ok(serde_json::to_value(&snap.monitors)?),
            "active_window" => Ok(serde_json::to_value(&snap.active_window)?),
            "clients" => {
                let Some(client) = &self.inner.hyprland else {
                    return Ok(serde_json::Value::Array(Vec::new()));
                };
                Ok(serde_json::to_value(client.clients()?)?)
            }
            "devices" => {
                let Some(client) = &self.inner.hyprland else {
                    return Ok(serde_json::to_value(HyprlandDevices::default())?);
                };
                Ok(serde_json::to_value(client.devices()?)?)
            }
            "dispatch" => {
                let dispatcher = arg_str(args, 0, "dispatcher").ok_or_else(|| {
                    ServiceError::InvalidArgs("hyprland.dispatch requires dispatcher".to_owned())
                })?;
                let rest = arg_str(args, 1, "arg").unwrap_or_default();
                let cmd = if rest.is_empty() {
                    dispatcher
                } else {
                    format!("{dispatcher} {rest}")
                };
                let client = self
                    .inner
                    .hyprland
                    .as_ref()
                    .ok_or(ServiceError::HyprlandUnavailable)?;
                client.dispatch(&cmd)?;
                Ok(serde_json::Value::Bool(true))
            }
            "focus_window" => {
                let addr = arg_str(args, 0, "address").ok_or_else(|| {
                    ServiceError::InvalidArgs("hyprland.focus_window requires address".to_owned())
                })?;
                let client = self
                    .inner
                    .hyprland
                    .as_ref()
                    .ok_or(ServiceError::HyprlandUnavailable)?;
                client.focus_window(&addr)?;
                Ok(serde_json::Value::Bool(true))
            }
            "get_option" => {
                let key = arg_str(args, 0, "key").ok_or_else(|| {
                    ServiceError::InvalidArgs("hyprland.get_option requires key".to_owned())
                })?;
                let client = self
                    .inner
                    .hyprland
                    .as_ref()
                    .ok_or(ServiceError::HyprlandUnavailable)?;
                client.get_option(&key)
            }
            "switch_xkb_layout" => {
                let device = arg_str(args, 0, "device").ok_or_else(|| {
                    ServiceError::InvalidArgs(
                        "hyprland.switch_xkb_layout requires device".to_owned(),
                    )
                })?;
                let cmd = arg_str(args, 1, "cmd").unwrap_or_else(|| "next".to_owned());
                let client = self
                    .inner
                    .hyprland
                    .as_ref()
                    .ok_or(ServiceError::HyprlandUnavailable)?;
                client.switch_xkb_layout(&device, &cmd)?;
                Ok(serde_json::Value::Bool(true))
            }
            "eval" => {
                let expr = arg_str(args, 0, "cmd").ok_or_else(|| {
                    ServiceError::InvalidArgs("hyprland.eval requires command".to_owned())
                })?;
                let client = self
                    .inner
                    .hyprland
                    .as_ref()
                    .ok_or(ServiceError::HyprlandUnavailable)?;
                Ok(serde_json::Value::String(client.eval(&expr)?))
            }
            _ => Err(ServiceError::Unsupported(format!("hyprland.{method}"))),
        }
    }

    fn query_launcher(
        &self,
        method: &str,
        args: &serde_json::Value,
    ) -> Result<serde_json::Value, ServiceError> {
        match method {
            "toggle" | "summon" => {
                let route = arg_str(args, 0, "route").unwrap_or_else(|| "root".to_owned());
                let out = self.toggle_launcher(&route)?;
                Ok(serde_json::Value::String(out))
            }
            "settings" => {
                self.open_launcher_settings()?;
                Ok(serde_json::Value::Bool(true))
            }
            "is_visible" => Ok(serde_json::Value::Bool(false)),
            "close" => Ok(serde_json::Value::Bool(true)),
            _ => Err(ServiceError::Unsupported(format!("launcher.{method}"))),
        }
    }

    fn query_hokum(
        &self,
        method: &str,
        args: &serde_json::Value,
    ) -> Result<serde_json::Value, ServiceError> {
        match method {
            "state" => Ok(serde_json::to_value(self.snapshot().hokum)?),
            "is_dnd" => Ok(serde_json::Value::Bool(self.snapshot().hokum.dnd)),
            "toggle_dnd" => Ok(serde_json::Value::Bool(self.toggle_dnd()?)),
            "set_dnd" => {
                let want = arg_bool(args, 0, "enabled").ok_or_else(|| {
                    ServiceError::InvalidArgs("hokum.set_dnd requires boolean".to_owned())
                })?;
                if self.snapshot().hokum.dnd != want {
                    let next = self.toggle_dnd()?;
                    return Ok(serde_json::Value::Bool(next));
                }
                Ok(serde_json::Value::Bool(want))
            }
            "notify" => {
                self.send_test_notification()?;
                Ok(serde_json::Value::Bool(true))
            }
            _ => Err(ServiceError::Unsupported(format!("hokum.{method}"))),
        }
    }

    fn query_tray(
        &self,
        method: &str,
        args: &serde_json::Value,
    ) -> Result<serde_json::Value, ServiceError> {
        match method {
            "state" => Ok(self.inner.tray.snapshot().to_json()),
            "items" => Ok(self.inner.tray.snapshot().items_json()),
            "activate" => {
                let id = arg_str(args, 0, "id").ok_or_else(|| {
                    ServiceError::InvalidArgs("tray.activate requires id".to_owned())
                })?;
                let x = arg_i32(args, 1, "x").unwrap_or(0);
                let y = arg_i32(args, 2, "y").unwrap_or(0);
                self.run_async(self.inner.tray.activate(&id, x, y))?;
                Ok(serde_json::Value::Bool(true))
            }
            "secondary_activate" => {
                let id = arg_str(args, 0, "id").ok_or_else(|| {
                    ServiceError::InvalidArgs("tray.secondary_activate requires id".to_owned())
                })?;
                let x = arg_i32(args, 1, "x").unwrap_or(0);
                let y = arg_i32(args, 2, "y").unwrap_or(0);
                self.run_async(self.inner.tray.secondary_activate(&id, x, y))?;
                Ok(serde_json::Value::Bool(true))
            }
            "scroll" => {
                let id = arg_str(args, 0, "id").ok_or_else(|| {
                    ServiceError::InvalidArgs("tray.scroll requires id".to_owned())
                })?;
                let delta = arg_i32(args, 1, "delta").unwrap_or(0);
                let orient =
                    arg_str(args, 2, "orientation").unwrap_or_else(|| "vertical".to_owned());
                self.run_async(self.inner.tray.scroll(&id, delta, &orient))?;
                Ok(serde_json::Value::Bool(true))
            }
            "open_dbusmenu" => {
                let id = arg_str(args, 0, "id").ok_or_else(|| {
                    ServiceError::InvalidArgs("tray.open_dbusmenu requires id".to_owned())
                })?;
                let tree = self.run_async(self.inner.tray.open_dbusmenu(&id))?;
                Ok(serde_json::to_value(tree)?)
            }
            "click_menu_item" => {
                let id = arg_str(args, 0, "id").ok_or_else(|| {
                    ServiceError::InvalidArgs("tray.click_menu_item requires id".to_owned())
                })?;
                let menu_id = arg_i32(args, 1, "menu_id").ok_or_else(|| {
                    ServiceError::InvalidArgs("tray.click_menu_item requires menu_id".to_owned())
                })?;
                self.run_async(self.inner.tray.click_menu_item(&id, menu_id))?;
                Ok(serde_json::Value::Bool(true))
            }
            "context_menu_fallback" => {
                let id = arg_str(args, 0, "id").ok_or_else(|| {
                    ServiceError::InvalidArgs("tray.context_menu_fallback requires id".to_owned())
                })?;
                let x = arg_i32(args, 1, "x").unwrap_or(0);
                let y = arg_i32(args, 2, "y").unwrap_or(0);
                self.run_async(self.inner.tray.context_menu_fallback(&id, x, y))?;
                Ok(serde_json::Value::Bool(true))
            }
            _ => Err(ServiceError::Unsupported(format!("tray.{method}"))),
        }
    }

    fn query_media(
        &self,
        method: &str,
        args: &serde_json::Value,
    ) -> Result<serde_json::Value, ServiceError> {
        match method {
            "state" => Ok(serde_json::to_value(self.inner.media.snapshot())?),
            "players" => Ok(serde_json::to_value(self.inner.media.snapshot().players)?),
            "active" => Ok(serde_json::to_value(self.inner.media.snapshot().active)?),
            "select" | "select_player" => {
                let key = arg_str(args, 0, "key").ok_or_else(|| {
                    ServiceError::InvalidArgs("mpris.select requires player key".to_owned())
                })?;
                let next = self.inner.media.select_player(&key)?;
                self.inner.mutate_slice(ServiceSlice::Media, |snap| {
                    snap.media = next.clone();
                    true
                });
                Ok(serde_json::to_value(next.active)?)
            }
            "source_next" => {
                let next = self.inner.media.source_next();
                self.inner.mutate_slice(ServiceSlice::Media, |snap| {
                    snap.media = next.clone();
                    true
                });
                Ok(serde_json::to_value(next.active)?)
            }
            "source_previous" => {
                let next = self.inner.media.source_previous();
                self.inner.mutate_slice(ServiceSlice::Media, |snap| {
                    snap.media = next.clone();
                    true
                });
                Ok(serde_json::to_value(next.active)?)
            }
            "play_pause" => {
                self.run_async(self.inner.media.play_pause())?;
                Ok(serde_json::Value::Bool(true))
            }
            "play" => {
                self.run_async(self.inner.media.play())?;
                Ok(serde_json::Value::Bool(true))
            }
            "pause" => {
                self.run_async(self.inner.media.pause())?;
                Ok(serde_json::Value::Bool(true))
            }
            "next" => {
                self.run_async(self.inner.media.next())?;
                Ok(serde_json::Value::Bool(true))
            }
            "previous" => {
                self.run_async(self.inner.media.previous())?;
                Ok(serde_json::Value::Bool(true))
            }
            _ => Err(ServiceError::Unsupported(format!("mpris.{method}"))),
        }
    }

    fn query_network(
        &self,
        method: &str,
        args: &serde_json::Value,
    ) -> Result<serde_json::Value, ServiceError> {
        match method {
            "status" | "state" => Ok(serde_json::to_value(self.inner.network.snapshot())?),
            "wifi_list" => Ok(serde_json::to_value(
                self.inner.network.snapshot().access_points,
            )?),
            "scan" => {
                self.run_async(self.inner.network.request_scan())?;
                Ok(serde_json::Value::Bool(true))
            }
            "check_connectivity" => {
                let conn = self.run_async(self.inner.network.check_connectivity())?;
                Ok(serde_json::to_value(conn)?)
            }
            "set_radio" => {
                let enabled = arg_bool(args, 0, "enabled").ok_or_else(|| {
                    ServiceError::InvalidArgs("network.set_radio requires boolean".to_owned())
                })?;
                self.run_async(self.inner.network.set_wireless_enabled(enabled))?;
                Ok(serde_json::Value::Bool(enabled))
            }
            "stats" => {
                let iface = arg_str(args, 0, "iface");
                let stats = self.inner.network.sample_stats(iface.as_deref())?;
                Ok(serde_json::to_value(stats)?)
            }
            "connect" => {
                let ssid = arg_str(args, 0, "ssid").ok_or_else(|| {
                    ServiceError::InvalidArgs("network.connect requires ssid".to_owned())
                })?;
                let password = arg_str(args, 1, "password");
                let bssid = arg_str(args, 2, "bssid");
                let band = arg_str(args, 3, "band");
                let out = self.run_async(self.inner.network.wifi_connect(
                    &ssid,
                    password.as_deref(),
                    bssid.as_deref(),
                    band.as_deref(),
                ))?;
                Ok(serde_json::Value::String(out))
            }
            "disconnect" => {
                let iface = arg_str(args, 0, "iface");
                self.run_async(self.inner.network.disconnect(iface.as_deref()))?;
                Ok(serde_json::Value::Bool(true))
            }
            "forget" => {
                let ssid = arg_str(args, 0, "ssid").ok_or_else(|| {
                    ServiceError::InvalidArgs("network.forget requires ssid".to_owned())
                })?;
                let out = self.run_async(self.inner.network.wifi_forget(&ssid))?;
                Ok(serde_json::Value::String(out))
            }
            "set_band" => {
                let band = arg_str(args, 0, "band").ok_or_else(|| {
                    ServiceError::InvalidArgs("network.set_band requires band".to_owned())
                })?;
                let out = self.run_async(self.inner.network.set_band(&band))?;
                Ok(serde_json::Value::String(out))
            }
            "set_dns" => {
                let mode = arg_str(args, 0, "mode").ok_or_else(|| {
                    ServiceError::InvalidArgs("network.set_dns requires mode".to_owned())
                })?;
                let custom = arg_str(args, 1, "custom");
                let out = self.run_async(self.inner.network.set_dns(&mode, custom.as_deref()))?;
                Ok(serde_json::Value::String(out))
            }
            "open_captive_portal" => {
                let out = self.run_async(self.inner.network.open_captive_portal())?;
                Ok(serde_json::Value::String(out))
            }
            _ => Err(ServiceError::Unsupported(format!("network.{method}"))),
        }
    }

    fn query_upower(
        &self,
        method: &str,
        args: &serde_json::Value,
    ) -> Result<serde_json::Value, ServiceError> {
        match method {
            "state" => Ok(serde_json::to_value(self.inner.power.snapshot())?),
            "usage_24h" => Ok(serde_json::to_value(self.inner.power.snapshot().usage_24h)?),
            "set_charge_limit" => {
                let enabled = arg_bool(args, 0, "enabled").ok_or_else(|| {
                    ServiceError::InvalidArgs("upower.set_charge_limit requires enabled".to_owned())
                })?;
                let percent = arg_i32(args, 1, "percent").and_then(|v| u8::try_from(v).ok());
                let out = self.run_async(self.inner.power.set_charge_limit(enabled, percent))?;
                let snap_next = self.inner.power.snapshot();
                self.inner.mutate_slice(ServiceSlice::Power, |snap| {
                    snap.power = snap_next;
                    true
                });
                Ok(serde_json::Value::String(out))
            }
            "top_up_once" => {
                let out = self.run_async(self.inner.power.top_up_once())?;
                Ok(serde_json::Value::String(out))
            }
            _ => Err(ServiceError::Unsupported(format!("upower.{method}"))),
        }
    }

    fn query_power_profiles(
        &self,
        method: &str,
        args: &serde_json::Value,
    ) -> Result<serde_json::Value, ServiceError> {
        match method {
            "active" => Ok(serde_json::Value::String(
                self.inner.power.snapshot().power_profiles.active_profile,
            )),
            "list" => Ok(serde_json::to_value(
                self.inner.power.snapshot().power_profiles.profiles,
            )?),
            "set" => {
                let profile = arg_str(args, 0, "profile").ok_or_else(|| {
                    ServiceError::InvalidArgs("power_profiles.set requires profile name".to_owned())
                })?;
                self.run_async(self.inner.power.set_power_profile(&profile))?;
                let snap_next = self.inner.power.snapshot();
                self.inner.mutate_slice(ServiceSlice::Power, |snap| {
                    snap.power = snap_next;
                    true
                });
                Ok(serde_json::Value::String(profile))
            }
            _ => Err(ServiceError::Unsupported(format!(
                "power_profiles.{method}"
            ))),
        }
    }

    fn query_pipewire(
        &self,
        method: &str,
        _args: &serde_json::Value,
    ) -> Result<serde_json::Value, ServiceError> {
        let snap = self.inner.pipewire.snapshot();
        match method {
            "state" => Ok(serde_json::to_value(snap)?),
            "nodes" => Ok(serde_json::to_value(snap.nodes)?),
            "peak_level" => Ok(serde_json::to_value(snap.mic_peak)?),
            "mv7plus" => Ok(serde_json::json!({
                "connected": snap.mv7plus_connected,
                "node_id": snap.mv7plus_node_id,
            })),
            "active_playback_apps" => Ok(serde_json::to_value(snap.active_playback_apps)?),
            _ => Err(ServiceError::Unsupported(format!("pipewire.{method}"))),
        }
    }

    fn query_idle(
        &self,
        method: &str,
        args: &serde_json::Value,
    ) -> Result<serde_json::Value, ServiceError> {
        match method {
            "state" => Ok(serde_json::to_value(self.inner.idle.snapshot())?),
            "is_inhibited" => Ok(serde_json::Value::Bool(
                self.inner.idle.snapshot().is_inhibited(),
            )),
            "set_inhibited" => {
                let enabled = arg_bool(args, 0, "inhibited")
                    .or_else(|| arg_bool(args, 0, "enabled"))
                    .ok_or_else(|| {
                        ServiceError::InvalidArgs("idle.set_inhibited requires boolean".to_owned())
                    })?;
                let next = self.run_async(self.inner.idle.set_inhibited(enabled))?;
                self.inner.mutate_slice(ServiceSlice::Idle, |snap| {
                    snap.idle = next.clone();
                    true
                });
                Ok(serde_json::to_value(next)?)
            }
            "toggle" => {
                let next = self.run_async(self.inner.idle.toggle())?;
                self.inner.mutate_slice(ServiceSlice::Idle, |snap| {
                    snap.idle = next.clone();
                    true
                });
                Ok(serde_json::to_value(next)?)
            }
            _ => Err(ServiceError::Unsupported(format!("idle.{method}"))),
        }
    }

    fn query_fcitx5(
        &self,
        method: &str,
        args: &serde_json::Value,
    ) -> Result<serde_json::Value, ServiceError> {
        match method {
            "state" => Ok(serde_json::to_value(self.inner.fcitx5.snapshot())?),
            "cycle" | "next_input_method" => {
                let next = self.run_async(self.inner.fcitx5.next_input_method())?;
                self.inner.mutate_slice(ServiceSlice::Fcitx5, |snap| {
                    snap.fcitx5 = next.clone();
                    true
                });
                Ok(serde_json::to_value(next)?)
            }
            "toggle" => {
                let next = self.run_async(self.inner.fcitx5.toggle())?;
                self.inner.mutate_slice(ServiceSlice::Fcitx5, |snap| {
                    snap.fcitx5 = next.clone();
                    true
                });
                Ok(serde_json::to_value(next)?)
            }
            "set_im" => {
                let im = arg_str(args, 0, "im").ok_or_else(|| {
                    ServiceError::InvalidArgs("fcitx5.set_im requires input method name".to_owned())
                })?;
                let next = self.run_async(self.inner.fcitx5.set_current_im(&im))?;
                self.inner.mutate_slice(ServiceSlice::Fcitx5, |snap| {
                    snap.fcitx5 = next.clone();
                    true
                });
                Ok(serde_json::to_value(next)?)
            }
            _ => Err(ServiceError::Unsupported(format!("fcitx5.{method}"))),
        }
    }

    fn query_theme(
        &self,
        method: &str,
        args: &serde_json::Value,
    ) -> Result<serde_json::Value, ServiceError> {
        match method {
            "list" => Ok(serde_json::to_value(
                self.inner.theme_catalog.list_themes(),
            )?),
            "current" => Ok(serde_json::to_value(
                self.inner.theme_catalog.current_info(),
            )?),
            "backgrounds" => {
                let theme = arg_str(args, 0, "theme");
                let all_themes = arg_bool(args, 1, "all_themes").unwrap_or(false);
                Ok(serde_json::to_value(
                    self.inner
                        .theme_catalog
                        .list_backgrounds(theme.as_deref(), all_themes),
                )?)
            }
            "current_background" => Ok(serde_json::to_value(
                self.inner.theme_catalog.current_background(),
            )?),
            "preview_colors" => {
                let slug = arg_str(args, 0, "slug").filter(|s| !s.trim().is_empty());
                self.set_theme_preview(slug.as_deref())?;
                Ok(serde_json::Value::Bool(true))
            }
            "apply" => {
                let slug = arg_str(args, 0, "slug").ok_or_else(|| {
                    ServiceError::InvalidArgs("theme.apply requires slug".to_owned())
                })?;
                self.run_async(self.inner.theme_catalog.apply_theme(&slug))?;
                Ok(serde_json::Value::Bool(true))
            }
            "set_background" => {
                let path = arg_str(args, 0, "path").ok_or_else(|| {
                    ServiceError::InvalidArgs("theme.set_background requires path".to_owned())
                })?;
                self.run_async(
                    self.inner
                        .theme_catalog
                        .set_background(std::path::Path::new(&path)),
                )?;
                Ok(serde_json::Value::Bool(true))
            }
            "next_background" => {
                self.run_async(self.inner.theme_catalog.next_background())?;
                Ok(serde_json::Value::Bool(true))
            }
            "remove" => {
                let slug = arg_str(args, 0, "slug").ok_or_else(|| {
                    ServiceError::InvalidArgs("theme.remove requires slug".to_owned())
                })?;
                self.run_async(self.inner.theme_catalog.remove_theme(&slug))?;
                Ok(serde_json::Value::Bool(true))
            }
            "install_prompt" => {
                self.run_async(self.inner.theme_catalog.install_theme_prompt())?;
                Ok(serde_json::Value::Bool(true))
            }
            "prefetch_thumbnails" => {
                let paths: Vec<PathBuf> = match arg_value(args, 0, "paths") {
                    Some(serde_json::Value::Array(arr)) => arr
                        .iter()
                        .filter_map(serde_json::Value::as_str)
                        .map(PathBuf::from)
                        .collect(),
                    _ => Vec::new(),
                };
                let max_px = arg_i32(args, 1, "max_px")
                    .and_then(|v| u32::try_from(v).ok())
                    .unwrap_or(thumbnails::DEFAULT_THUMBNAIL_MAX_PX);
                self.inner.thumbnails.prefetch(paths, max_px, |_| {});
                Ok(serde_json::Value::Bool(true))
            }
            _ => Err(ServiceError::Unsupported(format!("theme.{method}"))),
        }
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

fn arg_value<'a>(
    args: &'a serde_json::Value,
    pos: usize,
    key: &str,
) -> Option<&'a serde_json::Value> {
    match args {
        serde_json::Value::Array(arr) => arr.get(pos),
        serde_json::Value::Object(map) => map.get(key),
        serde_json::Value::Null => None,
        other if pos == 0 => Some(other),
        _ => None,
    }
}

fn arg_str(args: &serde_json::Value, pos: usize, key: &str) -> Option<String> {
    arg_value(args, pos, key)
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
}

fn arg_bool(args: &serde_json::Value, pos: usize, key: &str) -> Option<bool> {
    arg_value(args, pos, key).and_then(serde_json::Value::as_bool)
}

fn arg_i32(args: &serde_json::Value, pos: usize, key: &str) -> Option<i32> {
    arg_value(args, pos, key)
        .and_then(serde_json::Value::as_i64)
        .and_then(|v| i32::try_from(v).ok())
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
