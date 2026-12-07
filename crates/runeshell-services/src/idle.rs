//! Idle inhibition and native Wayland `ext-idle-notify-v1` monitoring service.
//!
//! Coordinates:
//! - `~/.local/state/omarchy/indicators/stay-awake` with `org.freedesktop.ScreenSaver` D-Bus
//!   `Inhibit` / `UnInhibit` ([`IdleService`]).
//! - Native Wayland `ext_idle_notifier_v1` / `ext_idle_notification_v1` timers for screensaver
//!   and lock transitions ([`IdleMonitor`]).
//! - Native `org.freedesktop.ScreenSaver` D-Bus server exported at `/org/freedesktop/ScreenSaver`
//!   and `/ScreenSaver` so browsers, media players, and portals can inhibit idle without
//!   Quickshell or `screensaver.py`.

use std::collections::HashMap;
use std::fs;
use std::io::ErrorKind;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream as StdUnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::{self, JoinHandle};

use chrono::Utc;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::io::Interest;
use tokio::net::UnixStream;
use tokio::sync::{Mutex as AsyncMutex, mpsc};
use wayland_client::protocol::{wl_registry, wl_seat};
use wayland_client::{Connection as WaylandConnection, Dispatch, QueueHandle};
use wayland_protocols::ext::idle_notify::v1::client::{
    ext_idle_notification_v1, ext_idle_notifier_v1,
};
use zbus::fdo::DBusProxy;
use zbus::{Connection, Proxy};

use crate::ServiceError;
use crate::config::{IdleConfig, write_file_atomic};
use crate::fs_watch::{self, WatchGuard, WatchTarget};

pub const DEFAULT_SCREENSAVER_SECS: u64 = 150;
pub const DEFAULT_LOCK_SECS: u64 = 300;

pub const SCREENSAVER_BUS_NAME: &str = "org.freedesktop.ScreenSaver";
pub const SCREENSAVER_OBJECT_PATH: &str = "/org/freedesktop/ScreenSaver";
pub const SCREENSAVER_LEGACY_OBJECT_PATH: &str = "/ScreenSaver";
pub const SCREENSAVER_INTERFACE: &str = "org.freedesktop.ScreenSaver";

const MAX_SCREENSAVER_INHIBITORS: usize = 256;
const MAX_INHIBITOR_TEXT_BYTES: usize = 4096;

/// Reactive idle inhibition state exposed through [`crate::ShellSnapshot`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdleSnapshot {
    /// Whether the persistent Omarchy `stay-awake` indicator flag is enabled.
    pub stay_awake: bool,
    /// Number of active session D-Bus `ScreenSaver` inhibit cookies held by this host.
    pub active_inhibitors: u32,
}

impl IdleSnapshot {
    /// Returns `true` when idle/screensaver is inhibited via either the flag or an active cookie.
    #[must_use]
    pub const fn is_inhibited(&self) -> bool {
        self.stay_awake || self.active_inhibitors > 0
    }
}

/// Resolves the default Omarchy stay-awake indicator file path
/// (`~/.local/state/omarchy/indicators/stay-awake`).
#[must_use]
pub fn default_stay_awake_path() -> PathBuf {
    if let Ok(xdg_state) = std::env::var("XDG_STATE_HOME")
        && !xdg_state.trim().is_empty()
    {
        return PathBuf::from(xdg_state).join("omarchy/indicators/stay-awake");
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.trim().is_empty()
    {
        return PathBuf::from(home).join(".local/state/omarchy/indicators/stay-awake");
    }
    PathBuf::from("/tmp/runeshell-stay-awake")
}

struct IdleServiceInner {
    flag_path: PathBuf,
    snapshot: RwLock<IdleSnapshot>,
    connection: Mutex<Option<Connection>>,
    cookies: AsyncMutex<Vec<u32>>,
    watcher: Mutex<Option<WatchGuard>>,
}

/// Reactive stay-awake & `org.freedesktop.ScreenSaver` idle inhibitor service.
#[derive(Clone)]
pub struct IdleService {
    inner: Arc<IdleServiceInner>,
}

impl IdleService {
    /// Creates an [`IdleService`] pinned to an explicit `stay-awake` flag path (no D-Bus I/O).
    #[must_use]
    pub fn with_flag_path(flag_path: PathBuf) -> Self {
        let stay_awake = flag_path.exists();
        Self {
            inner: Arc::new(IdleServiceInner {
                flag_path,
                snapshot: RwLock::new(IdleSnapshot {
                    stay_awake,
                    active_inhibitors: 0,
                }),
                connection: Mutex::new(None),
                cookies: AsyncMutex::new(Vec::new()),
                watcher: Mutex::new(None),
            }),
        }
    }

    /// Creates an [`IdleService`] using the default Omarchy indicator flag path.
    #[must_use]
    pub fn offline() -> Self {
        Self::with_flag_path(default_stay_awake_path())
    }

    /// Returns the path of the `stay-awake` flag file.
    #[must_use]
    pub fn flag_path(&self) -> &Path {
        &self.inner.flag_path
    }

    /// Returns a cloned copy of the latest [`IdleSnapshot`].
    #[must_use]
    pub fn snapshot(&self) -> IdleSnapshot {
        self.inner
            .snapshot
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Re-reads the `stay-awake` flag file from disk and returns `Some(snapshot)` if changed.
    pub fn refresh_from_disk(&self) -> Option<IdleSnapshot> {
        let stay_awake = self.inner.flag_path.exists();
        let mut guard = self
            .inner
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.stay_awake != stay_awake {
            guard.stay_awake = stay_awake;
            Some(guard.clone())
        } else {
            None
        }
    }

    /// Enables or disables idle inhibition, syncing the `stay-awake` flag file and (when connected
    /// to session D-Bus) calling `org.freedesktop.ScreenSaver.Inhibit` / `UnInhibit`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if updating the flag file fails.
    pub async fn set_inhibited(&self, enabled: bool) -> Result<IdleSnapshot, ServiceError> {
        if enabled {
            write_file_atomic(&self.inner.flag_path, b"1\n")?;
            self.sync_dbus_inhibit(true).await;
        } else {
            if self.inner.flag_path.exists() {
                fs::remove_file(&self.inner.flag_path)?;
            }
            self.sync_dbus_inhibit(false).await;
        }

        let active_inhibitors =
            u32::try_from(self.inner.cookies.lock().await.len()).unwrap_or(u32::MAX);
        let next = IdleSnapshot {
            stay_awake: enabled,
            active_inhibitors,
        };
        *self
            .inner
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = next.clone();
        Ok(next)
    }

    /// Toggles idle inhibition on or off.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if updating the flag file fails.
    pub async fn toggle(&self) -> Result<IdleSnapshot, ServiceError> {
        let currently = self.snapshot().is_inhibited();
        self.set_inhibited(!currently).await
    }

    /// Starts the session D-Bus connection and `inotify` watcher for the `stay-awake` flag file.
    pub fn start(
        &self,
        rt: &tokio::runtime::Handle,
        running: Arc<AtomicBool>,
        connect_dbus: bool,
        on_change: impl Fn(IdleSnapshot) + Send + Sync + 'static,
    ) -> tokio::task::JoinHandle<()> {
        let service = self.clone();
        let on_change = Arc::new(on_change);

        // Start inotify watcher on parent directory of the stay-awake flag.
        let targets = vec![WatchTarget::file(&self.inner.flag_path)];
        let svc_for_watch = self.clone();
        let cb_for_watch = Arc::clone(&on_change);
        let rt_for_watch = rt.clone();
        if let Ok(guard) = fs_watch::spawn_debounced_watcher(
            rt,
            targets,
            fs_watch::DEFAULT_DEBOUNCE,
            Arc::clone(&running),
            move || {
                if let Some(snap) = svc_for_watch.refresh_from_disk() {
                    let want = snap.stay_awake;
                    let svc_sync = svc_for_watch.clone();
                    let cb_sync = Arc::clone(&cb_for_watch);
                    rt_for_watch.spawn(async move {
                        svc_sync.sync_dbus_inhibit(want).await;
                        let count = u32::try_from(svc_sync.inner.cookies.lock().await.len())
                            .unwrap_or(u32::MAX);
                        let updated = {
                            let mut guard = svc_sync
                                .inner
                                .snapshot
                                .write()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            guard.active_inhibitors = count;
                            guard.clone()
                        };
                        cb_sync(updated);
                    });
                }
            },
        ) {
            *self
                .inner
                .watcher
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(guard);
        }

        rt.spawn(async move {
            if !connect_dbus || !running.load(Ordering::Acquire) {
                return;
            }
            let conn = match Connection::session().await {
                Ok(c) => c,
                Err(err) => {
                    tracing::debug!(error = %err, "session D-Bus unavailable; idle service using flag only");
                    return;
                }
            };
            *service
                .inner
                .connection
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(conn);
            if service.snapshot().stay_awake {
                service.sync_dbus_inhibit(true).await;
                let count =
                    u32::try_from(service.inner.cookies.lock().await.len()).unwrap_or(u32::MAX);
                let updated = {
                    let mut guard = service
                        .inner
                        .snapshot
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    guard.active_inhibitors = count;
                    guard.clone()
                };
                on_change(updated);
            }
        })
    }

    /// Stops the filesystem watcher and releases any cached session D-Bus connection.
    pub fn stop(&self) {
        self.inner
            .watcher
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        self.inner
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
    }

    async fn sync_dbus_inhibit(&self, enable: bool) {
        let conn_opt = self
            .inner
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let Some(conn) = conn_opt else {
            return;
        };
        let Ok(proxy) = Proxy::new(
            &conn,
            SCREENSAVER_BUS_NAME,
            SCREENSAVER_OBJECT_PATH,
            SCREENSAVER_INTERFACE,
        )
        .await
        else {
            return;
        };

        let mut cookies = self.inner.cookies.lock().await;
        if enable {
            if cookies.is_empty()
                && let Ok(reply) = proxy
                    .call_method("Inhibit", &("runeshell", "Stay Awake enabled"))
                    .await
                && let Ok(cookie) = reply.body().deserialize::<u32>()
            {
                cookies.push(cookie);
            }
        } else {
            for cookie in cookies.drain(..) {
                let _ = proxy.call_method("UnInhibit", &(cookie,)).await;
            }
        }
    }
}

const fn default_true() -> bool {
    true
}

const fn default_screensaver_secs() -> u64 {
    DEFAULT_SCREENSAVER_SECS
}

const fn default_lock_secs() -> u64 {
    DEFAULT_LOCK_SECS
}

/// Configuration for the native Wayland `ext-idle-notify-v1` monitor, matching `shell.json`'s
/// `"idle": { "screensaver": 150, "lock": 300 }` schema.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdleMonitorConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_screensaver_secs", alias = "screensaver")]
    pub screensaver_secs: u64,
    #[serde(default = "default_lock_secs", alias = "lock")]
    pub lock_secs: u64,
}

impl Default for IdleMonitorConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            screensaver_secs: DEFAULT_SCREENSAVER_SECS,
            lock_secs: DEFAULT_LOCK_SECS,
        }
    }
}

impl From<&IdleConfig> for IdleMonitorConfig {
    fn from(cfg: &IdleConfig) -> Self {
        Self {
            enabled: true,
            screensaver_secs: cfg.screensaver,
            lock_secs: cfg.lock,
        }
    }
}

impl From<IdleConfig> for IdleMonitorConfig {
    fn from(cfg: IdleConfig) -> Self {
        Self::from(&cfg)
    }
}

impl IdleMonitorConfig {
    /// Parses an [`IdleMonitorConfig`] from a JSON string (supports both
    /// `{"screensaver": 150, "lock": 300}` and `{"enabled": true, "screensaver_secs": 150, "lock_secs": 300}`).
    ///
    /// # Errors
    /// Returns [`ServiceError::Json`] if `raw` is not valid JSON.
    pub fn from_json(raw: &str) -> Result<Self, ServiceError> {
        Ok(serde_json::from_str(raw)?)
    }

    /// Converts a timeout in seconds to milliseconds clamped to `u32::MAX` for
    /// `ext_idle_notifier_v1::get_idle_notification`. Returns `None` when disabled (`0`).
    #[must_use]
    pub fn timeout_ms(secs: u64) -> Option<u32> {
        if secs == 0 {
            return None;
        }
        let ms = secs.saturating_mul(1_000);
        Some(u32::try_from(ms).unwrap_or(u32::MAX))
    }

    /// Returns the shortest non-zero timeout (matching Omarchy's `IdleModel.firstIdleTimeout`).
    #[must_use]
    pub const fn first_idle_timeout(&self) -> u64 {
        match (self.screensaver_secs, self.lock_secs) {
            (0, 0) => 0,
            (s, 0) => s,
            (0, l) => l,
            (s, l) => {
                if s < l {
                    s
                } else {
                    l
                }
            }
        }
    }

    /// Returns the delay after `first_idle_timeout()` for a given `timeout_secs` (matching
    /// Omarchy's `IdleModel.delayAfterFirstIdle`).
    #[must_use]
    pub const fn delay_after_first_idle(timeout_secs: u64, first_idle_secs: u64) -> u64 {
        if timeout_secs == 0 {
            return 0;
        }
        timeout_secs.saturating_sub(first_idle_secs)
    }
}

/// Application holding an `org.freedesktop.ScreenSaver` inhibit lease.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppInhibitor {
    pub app: String,
    pub reason: String,
}

/// Timer status block in [`IdleMonitorStatus`] matching Omarchy's `Service.qml::statusJson`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IdleTimersStatus {
    pub idle_monitor_rearm: bool,
    pub screensaver: bool,
    pub lock: bool,
    pub screensaver_launch_grace: bool,
}

/// Running helper process status block in [`IdleMonitorStatus`] matching Omarchy's `Service.qml::statusJson`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IdleProcessesStatus {
    pub screensaver: bool,
    pub lock: bool,
    pub wake: bool,
}

/// JSON-serializable status snapshot matching Omarchy's `/usr/share/omarchy/shell/plugins/services/idle/Service.qml`
/// `statusJson()` schema so `omarchy-shell idle status` and `omarchy-debug-idle` parse it identically.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IdleMonitorStatus {
    /// Effective idle monitoring enabled state (`!stayAwake && !appInhibited && config.enabled`).
    pub enabled: bool,
    pub stay_awake: bool,
    pub stay_awake_state_loaded: bool,
    pub stay_awake_state_path: String,
    pub app_inhibitors: Vec<AppInhibitor>,
    pub idle: bool,
    pub in_idle_cycle: bool,
    pub screensaver_started: bool,
    pub screensaver: u64,
    pub lock: u64,
    pub screensaver_delay: u64,
    pub lock_delay: u64,
    pub timers: IdleTimersStatus,
    pub processes: IdleProcessesStatus,
    pub last_event: String,
    pub last_event_at: String,
}

impl IdleMonitorStatus {
    /// Serializes this status snapshot as compact JSON.
    ///
    /// # Errors
    /// Returns [`ServiceError::Json`] if serialization fails.
    pub fn to_json(&self) -> Result<String, ServiceError> {
        Ok(serde_json::to_string(self)?)
    }

    /// Returns `true` when idle actions are currently suppressed.
    #[must_use]
    pub const fn is_inhibited(&self) -> bool {
        !self.enabled
    }
}

/// In-memory cookie registry backing the native `org.freedesktop.ScreenSaver` D-Bus server.
#[derive(Clone, Debug)]
pub struct ScreenSaverInhibitRegistry {
    entries: HashMap<u32, StoredInhibitor>,
    next_cookie: u32,
}

#[derive(Clone, Debug)]
struct StoredInhibitor {
    app: String,
    reason: String,
    owner: String,
}

impl Default for ScreenSaverInhibitRegistry {
    fn default() -> Self {
        Self::new(1)
    }
}

impl ScreenSaverInhibitRegistry {
    /// Creates a new registry starting cookie allocation at `initial_cookie` (clamped non-zero).
    #[must_use]
    pub fn new(initial_cookie: u32) -> Self {
        Self {
            entries: HashMap::new(),
            next_cookie: if initial_cookie == 0 {
                1
            } else {
                initial_cookie
            },
        }
    }

    /// Allocates a non-zero inhibit cookie owned by `owner`.
    ///
    /// # Errors
    /// Returns [`ServiceError::InvalidArgs`] when the 256-inhibitor cap is reached.
    pub fn inhibit(
        &mut self,
        owner: impl Into<String>,
        app: &str,
        reason: &str,
    ) -> Result<u32, ServiceError> {
        if self.entries.len() >= MAX_SCREENSAVER_INHIBITORS {
            return Err(ServiceError::InvalidArgs(
                "too many outstanding ScreenSaver inhibits".to_owned(),
            ));
        }
        let cookie = self.allocate_cookie();
        self.entries.insert(
            cookie,
            StoredInhibitor {
                app: truncate_utf8(app, MAX_INHIBITOR_TEXT_BYTES),
                reason: truncate_utf8(reason, MAX_INHIBITOR_TEXT_BYTES),
                owner: owner.into(),
            },
        );
        Ok(cookie)
    }

    /// Releases `cookie` only if it is owned by `owner`. Returns `true` if removed.
    pub fn uninhibit(&mut self, owner: &str, cookie: u32) -> bool {
        if self
            .entries
            .get(&cookie)
            .is_some_and(|entry| entry.owner == owner)
        {
            self.entries.remove(&cookie);
            true
        } else {
            false
        }
    }

    /// Releases every inhibit cookie held by a disconnected D-Bus unique `owner`.
    pub fn remove_owner(&mut self, owner: &str) -> bool {
        let before = self.entries.len();
        self.entries.retain(|_, entry| entry.owner != owner);
        self.entries.len() != before
    }

    /// Clears all outstanding inhibits (e.g. when the bus name is lost).
    pub fn clear(&mut self) -> bool {
        if self.entries.is_empty() {
            false
        } else {
            self.entries.clear();
            true
        }
    }

    /// Returns the number of active inhibits.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if no inhibits are active.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns a deterministically ordered list of active [`AppInhibitor`]s.
    #[must_use]
    pub fn list(&self) -> Vec<AppInhibitor> {
        let mut pairs: Vec<(u32, &StoredInhibitor)> =
            self.entries.iter().map(|(&c, v)| (c, v)).collect();
        pairs.sort_by_key(|(c, _)| *c);
        pairs
            .into_iter()
            .map(|(_, v)| AppInhibitor {
                app: v.app.clone(),
                reason: v.reason.clone(),
            })
            .collect()
    }

    fn allocate_cookie(&mut self) -> u32 {
        while self.next_cookie == 0 || self.entries.contains_key(&self.next_cookie) {
            self.next_cookie = self.next_cookie.wrapping_add(1);
            if self.next_cookie == 0 {
                self.next_cookie = 1;
            }
        }
        let cookie = self.next_cookie;
        self.next_cookie = self.next_cookie.wrapping_add(1);
        if self.next_cookie == 0 {
            self.next_cookie = 1;
        }
        cookie
    }
}

fn truncate_utf8(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_owned()
}

/// Identifies which of the two `ext_idle_notification_v1` timers fired.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdleNotificationKind {
    Screensaver,
    Lock,
}

/// Side-effect emitted by [`IdleStateMachine`] transitions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdleAction {
    StartScreensaver,
    StopScreensaver,
    Lock,
}

/// Pure, deterministic state machine for idle screensaver/lock transitions and inhibit suppression.
#[derive(Clone, Debug)]
pub struct IdleStateMachine {
    config: IdleMonitorConfig,
    stay_awake: bool,
    stay_awake_state_loaded: bool,
    stay_awake_state_path: String,
    active_inhibitors: u32,
    app_inhibitors: Vec<AppInhibitor>,
    screensaver_active: bool,
    locked: bool,
    screensaver_idle: bool,
    lock_idle: bool,
    last_event: String,
    last_event_at: String,
}

impl IdleStateMachine {
    /// Creates a new state machine initialized with `config`.
    #[must_use]
    pub fn new(config: IdleMonitorConfig) -> Self {
        Self::with_stay_awake_path(config, default_stay_awake_path())
    }

    /// Creates a new state machine recording an explicit `stay_awake_path` in status output.
    #[must_use]
    pub fn with_stay_awake_path(config: IdleMonitorConfig, stay_awake_path: PathBuf) -> Self {
        Self {
            config,
            stay_awake: false,
            stay_awake_state_loaded: true,
            stay_awake_state_path: stay_awake_path.to_string_lossy().into_owned(),
            active_inhibitors: 0,
            app_inhibitors: Vec::new(),
            screensaver_active: false,
            locked: false,
            screensaver_idle: false,
            lock_idle: false,
            last_event: "service-ready".to_owned(),
            last_event_at: Utc::now().to_rfc3339(),
        }
    }

    /// Returns the active [`IdleMonitorConfig`].
    #[must_use]
    pub const fn config(&self) -> IdleMonitorConfig {
        self.config
    }

    /// Returns `true` when locked.
    #[must_use]
    pub const fn is_locked(&self) -> bool {
        self.locked
    }

    /// Returns `true` when the screensaver or lock screen is active.
    #[must_use]
    pub const fn is_screensaver_or_lock_active(&self) -> bool {
        self.screensaver_active || self.locked
    }

    /// Returns `true` when idle actions must be suppressed (`stay_awake` OR active inhibitors OR
    /// `!config.enabled`).
    #[must_use]
    pub fn is_inhibited(&self) -> bool {
        self.stay_awake
            || self.active_inhibitors > 0
            || !self.app_inhibitors.is_empty()
            || !self.config.enabled
    }

    /// Builds the current [`IdleMonitorStatus`] snapshot matching Omarchy's `Service.qml` schema.
    #[must_use]
    pub fn status(&self) -> IdleMonitorStatus {
        self.status_with_overrides(
            self.stay_awake,
            self.active_inhibitors,
            IdleProcessesStatus::default(),
        )
    }

    /// Builds [`IdleMonitorStatus`] using explicit effective `stay_awake`/`active_inhibitors` and
    /// live process flags without mutating state.
    #[must_use]
    pub fn status_with_overrides(
        &self,
        stay_awake: bool,
        active_inhibitors: u32,
        processes: IdleProcessesStatus,
    ) -> IdleMonitorStatus {
        let app_inhibited = !self.app_inhibitors.is_empty() || active_inhibitors > 0;
        let enabled =
            self.stay_awake_state_loaded && self.config.enabled && !stay_awake && !app_inhibited;
        let first_idle = self.config.first_idle_timeout();
        let screensaver_delay =
            IdleMonitorConfig::delay_after_first_idle(self.config.screensaver_secs, first_idle);
        let lock_delay =
            IdleMonitorConfig::delay_after_first_idle(self.config.lock_secs, first_idle);
        let idle = self.screensaver_idle || self.lock_idle;
        let in_idle_cycle = idle || self.screensaver_active || self.locked;

        IdleMonitorStatus {
            enabled,
            stay_awake,
            stay_awake_state_loaded: self.stay_awake_state_loaded,
            stay_awake_state_path: self.stay_awake_state_path.clone(),
            app_inhibitors: self.app_inhibitors.clone(),
            idle,
            in_idle_cycle,
            screensaver_started: self.screensaver_active,
            screensaver: self.config.screensaver_secs,
            lock: self.config.lock_secs,
            screensaver_delay,
            lock_delay,
            timers: IdleTimersStatus {
                idle_monitor_rearm: false,
                screensaver: enabled
                    && self.config.screensaver_secs > 0
                    && !self.screensaver_active
                    && !self.locked,
                lock: enabled && self.config.lock_secs > 0 && !self.locked,
                screensaver_launch_grace: false,
            },
            processes,
            last_event: self.last_event.clone(),
            last_event_at: self.last_event_at.clone(),
        }
    }

    fn record_event(&mut self, event: impl Into<String>) {
        self.last_event = event.into();
        self.last_event_at = Utc::now().to_rfc3339();
    }

    /// Updates the configuration, returning any immediate action (e.g. stopping an active
    /// screensaver if disabled) and whether Wayland notifications should be recreated.
    pub fn set_config(&mut self, next: IdleMonitorConfig) -> (Option<IdleAction>, bool) {
        let timers_changed = self.config.enabled != next.enabled
            || self.config.screensaver_secs != next.screensaver_secs
            || self.config.lock_secs != next.lock_secs;
        self.config = next;
        let action = if (self.is_inhibited() || self.config.screensaver_secs == 0)
            && self.screensaver_active
        {
            self.screensaver_active = false;
            Some(IdleAction::StopScreensaver)
        } else {
            None
        };
        if timers_changed {
            self.screensaver_idle = false;
            self.lock_idle = false;
            self.record_event(format!(
                "idle-config: enabled={} screensaver={} lock={}",
                next.enabled, next.screensaver_secs, next.lock_secs
            ));
        }
        (action, timers_changed)
    }

    /// Updates `stay_awake` and `active_inhibitors` from [`IdleSnapshot`]. Returns
    /// `(action, changed)`.
    pub fn set_inhibit_state(
        &mut self,
        stay_awake: bool,
        active_inhibitors: u32,
    ) -> (Option<IdleAction>, bool) {
        let changed = self.stay_awake != stay_awake || self.active_inhibitors != active_inhibitors;
        self.stay_awake = stay_awake;
        self.active_inhibitors = active_inhibitors;
        if changed {
            self.record_event(format!(
                "stay-awake: {}",
                if stay_awake { "enabled" } else { "disabled" }
            ));
        }
        let action = if self.is_inhibited() && self.screensaver_active {
            self.screensaver_active = false;
            Some(IdleAction::StopScreensaver)
        } else {
            None
        };
        (action, changed || action.is_some())
    }

    /// Updates the list of active D-Bus `org.freedesktop.ScreenSaver` app inhibitors. Returns
    /// `(action, changed)`.
    pub fn set_app_inhibitors(
        &mut self,
        inhibitors: Vec<AppInhibitor>,
    ) -> (Option<IdleAction>, bool) {
        let changed = self.app_inhibitors != inhibitors;
        if !changed {
            return (None, false);
        }
        let apps = if inhibitors.is_empty() {
            "none".to_owned()
        } else {
            inhibitors
                .iter()
                .map(|i| i.app.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        };
        self.app_inhibitors = inhibitors;
        self.record_event(format!("app-inhibitors: {apps}"));
        let action = if self.is_inhibited() && self.screensaver_active {
            self.screensaver_active = false;
            Some(IdleAction::StopScreensaver)
        } else {
            None
        };
        (action, true)
    }

    /// Updates external lock state (e.g. cleared when the lock screen unlocks). Returns whether
    /// state changed.
    pub fn set_locked(&mut self, locked: bool) -> bool {
        let changed = self.locked != locked || (locked && self.screensaver_active);
        self.locked = locked;
        if locked {
            self.screensaver_active = false;
        }
        if changed {
            self.record_event(if locked { "locked" } else { "unlocked" });
        }
        changed
    }

    /// Handles a Wayland `ext_idle_notification_v1::Event::Idled` or `Resumed` event.
    pub fn handle_notification(
        &mut self,
        kind: IdleNotificationKind,
        idled: bool,
    ) -> Option<IdleAction> {
        match (kind, idled) {
            (IdleNotificationKind::Screensaver, true) => {
                self.screensaver_idle = true;
                if self.is_inhibited()
                    || self.config.screensaver_secs == 0
                    || self.screensaver_active
                    || self.locked
                {
                    return None;
                }
                self.screensaver_active = true;
                self.record_event("screensaver-start");
                Some(IdleAction::StartScreensaver)
            }
            (IdleNotificationKind::Screensaver, false) => {
                self.screensaver_idle = false;
                if self.screensaver_active {
                    self.screensaver_active = false;
                    self.record_event("screensaver-stop");
                    Some(IdleAction::StopScreensaver)
                } else {
                    None
                }
            }
            (IdleNotificationKind::Lock, true) => {
                self.lock_idle = true;
                if self.is_inhibited() || self.config.lock_secs == 0 || self.locked {
                    return None;
                }
                self.screensaver_active = false;
                self.locked = true;
                self.record_event("lock-system");
                Some(IdleAction::Lock)
            }
            (IdleNotificationKind::Lock, false) => {
                self.lock_idle = false;
                None
            }
        }
    }
}

/// Pluggable callbacks invoked by [`IdleMonitor`] when screensaver or lock transitions fire.
#[derive(Clone)]
pub struct IdleMonitorCallbacks {
    pub on_screensaver_start: Arc<dyn Fn() + Send + Sync>,
    pub on_screensaver_stop: Arc<dyn Fn() + Send + Sync>,
    pub on_lock: Arc<dyn Fn() + Send + Sync>,
    pub on_status_change: Option<Arc<dyn Fn(IdleMonitorStatus) + Send + Sync>>,
}

impl Default for IdleMonitorCallbacks {
    fn default() -> Self {
        Self {
            on_screensaver_start: Arc::new(default_spawn_screensaver),
            on_screensaver_stop: Arc::new(default_stop_screensaver),
            on_lock: Arc::new(default_spawn_lock),
            on_status_change: None,
        }
    }
}

impl IdleMonitorCallbacks {
    /// Creates callbacks that perform no external process launches (ideal for tests).
    #[must_use]
    pub fn noop() -> Self {
        Self {
            on_screensaver_start: Arc::new(|| {}),
            on_screensaver_stop: Arc::new(|| {}),
            on_lock: Arc::new(|| {}),
            on_status_change: None,
        }
    }

    /// Replaces the `on_screensaver_start` callback.
    #[must_use]
    pub fn with_screensaver_start(mut self, f: impl Fn() + Send + Sync + 'static) -> Self {
        self.on_screensaver_start = Arc::new(f);
        self
    }

    /// Replaces the `on_screensaver_stop` callback.
    #[must_use]
    pub fn with_screensaver_stop(mut self, f: impl Fn() + Send + Sync + 'static) -> Self {
        self.on_screensaver_stop = Arc::new(f);
        self
    }

    /// Replaces the `on_lock` callback.
    #[must_use]
    pub fn with_lock(mut self, f: impl Fn() + Send + Sync + 'static) -> Self {
        self.on_lock = Arc::new(f);
        self
    }

    /// Attaches a status change observer.
    #[must_use]
    pub fn with_status_change(
        mut self,
        f: impl Fn(IdleMonitorStatus) + Send + Sync + 'static,
    ) -> Self {
        self.on_status_change = Some(Arc::new(f));
        self
    }
}

fn spawn_and_reap_quiet(program: &str, args: &[&str]) {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    match cmd.spawn() {
        Ok(mut child) => {
            if let Err(err) = thread::Builder::new()
                .name("runeshell-idle-reap".to_owned())
                .spawn(move || {
                    let _ = child.wait();
                })
            {
                tracing::debug!(program, error = %err, "failed to spawn idle helper reaper thread");
            }
        }
        Err(err) => {
            tracing::debug!(program, error = %err, "idle monitor helper spawn failed");
        }
    }
}

fn default_spawn_screensaver() {
    spawn_and_reap_quiet("omarchy-launch-screensaver", &[]);
}

fn default_stop_screensaver() {
    spawn_and_reap_quiet(
        "pkill",
        &["-f", "[/]usr/lib/omarchy-screensaver/omarchy-screensaver"],
    );
}

fn default_spawn_lock() {
    spawn_and_reap_quiet("omarchy-system-lock", &[]);
}

enum IdleThreadCmd {
    Reconfigure(IdleMonitorConfig),
    Shutdown,
}

struct IdleMonitorShared {
    machine: Mutex<IdleStateMachine>,
    registry: Mutex<ScreenSaverInhibitRegistry>,
    callbacks: IdleMonitorCallbacks,
    idle_service: Option<IdleService>,
}

impl IdleMonitorShared {
    fn sync_service_inhibit(&self) {
        if let Some(svc) = &self.idle_service {
            let snap = svc.snapshot();
            let (action, status) = {
                let mut machine = self
                    .machine
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let (action, changed) =
                    machine.set_inhibit_state(snap.stay_awake, snap.active_inhibitors);
                (action, changed.then(|| machine.status()))
            };
            self.dispatch_action(action, status);
        }
    }

    fn read_status_readonly(&self) -> IdleMonitorStatus {
        let machine = self
            .machine
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(svc) = &self.idle_service {
            let snap = svc.snapshot();
            machine.status_with_overrides(
                snap.stay_awake,
                snap.active_inhibitors,
                IdleProcessesStatus::default(),
            )
        } else {
            machine.status()
        }
    }

    fn apply_registry_inhibitors(&self) {
        let list = self
            .registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .list();
        let (action, status) = {
            let mut machine = self
                .machine
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let (action, changed) = machine.set_app_inhibitors(list);
            (action, changed.then(|| machine.status()))
        };
        self.dispatch_action(action, status);
    }

    fn dispatch_action(&self, action: Option<IdleAction>, status: Option<IdleMonitorStatus>) {
        if let Some(act) = action {
            match act {
                IdleAction::StartScreensaver => (self.callbacks.on_screensaver_start)(),
                IdleAction::StopScreensaver => (self.callbacks.on_screensaver_stop)(),
                IdleAction::Lock => (self.callbacks.on_lock)(),
            }
        }
        if let (Some(cb), Some(st)) = (&self.callbacks.on_status_change, status) {
            cb(st);
        }
    }

    fn handle_notification(&self, kind: IdleNotificationKind, idled: bool) {
        self.sync_service_inhibit();
        let (action, status) = {
            let mut machine = self
                .machine
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let prev = machine.status();
            let action = machine.handle_notification(kind, idled);
            let next = machine.status();
            let changed = next != prev;
            (action, changed.then_some(next))
        };
        self.dispatch_action(action, status);
    }
}

struct ScreenSaverDbusInterface {
    shared: Arc<IdleMonitorShared>,
}

#[zbus::interface(name = "org.freedesktop.ScreenSaver")]
impl ScreenSaverDbusInterface {
    #[zbus(name = "Inhibit")]
    fn inhibit(
        &self,
        #[zbus(header)] header: zbus::message::Header<'_>,
        application_name: String,
        reason_for_inhibit: String,
    ) -> zbus::fdo::Result<u32> {
        let owner = header
            .sender()
            .map(|s| s.as_str().to_owned())
            .ok_or_else(|| zbus::fdo::Error::Failed("missing D-Bus sender".to_owned()))?;
        let cookie = {
            let mut reg = self
                .shared
                .registry
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            reg.inhibit(owner, &application_name, &reason_for_inhibit)
                .map_err(|e| zbus::fdo::Error::LimitsExceeded(e.to_string()))?
        };
        self.shared.apply_registry_inhibitors();
        Ok(cookie)
    }

    #[zbus(name = "UnInhibit")]
    fn uninhibit(
        &self,
        #[zbus(header)] header: zbus::message::Header<'_>,
        cookie: u32,
    ) -> zbus::fdo::Result<()> {
        let Some(owner) = header.sender().map(|s| s.as_str().to_owned()) else {
            return Ok(());
        };
        let removed = {
            let mut reg = self
                .shared
                .registry
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            reg.uninhibit(&owner, cookie)
        };
        if removed {
            self.shared.apply_registry_inhibitors();
        }
        Ok(())
    }

    #[zbus(name = "GetActive")]
    fn get_active(&self) -> bool {
        self.shared
            .machine
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_screensaver_or_lock_active()
    }
}

/// Native Wayland `ext-idle-notify-v1` monitor and `org.freedesktop.ScreenSaver` D-Bus server
/// running on a dedicated `runeshell-idle` thread.
pub struct IdleMonitor {
    shared: Arc<IdleMonitorShared>,
    cmd_tx: Option<mpsc::UnboundedSender<IdleThreadCmd>>,
    thread: Option<JoinHandle<()>>,
}

impl IdleMonitor {
    /// Creates an offline [`IdleMonitor`] without connecting to Wayland or session D-Bus (ideal
    /// for deterministic unit tests).
    #[must_use]
    pub fn offline(
        config: IdleMonitorConfig,
        idle_service: Option<IdleService>,
        callbacks: IdleMonitorCallbacks,
    ) -> Self {
        let flag_path = idle_service
            .as_ref()
            .map(|svc| svc.flag_path().to_path_buf())
            .unwrap_or_else(default_stay_awake_path);
        let mut machine = IdleStateMachine::with_stay_awake_path(config, flag_path);
        if let Some(svc) = &idle_service {
            let snap = svc.snapshot();
            let _ = machine.set_inhibit_state(snap.stay_awake, snap.active_inhibitors);
        }
        Self {
            shared: Arc::new(IdleMonitorShared {
                machine: Mutex::new(machine),
                registry: Mutex::new(ScreenSaverInhibitRegistry::default()),
                callbacks,
                idle_service,
            }),
            cmd_tx: None,
            thread: None,
        }
    }

    /// Starts a live [`IdleMonitor`] backed by `ext-idle-notify-v1` and exporting
    /// `org.freedesktop.ScreenSaver` on a dedicated `runeshell-idle` thread. If Wayland,
    /// `ext_idle_notifier_v1`, or session D-Bus is unavailable, the monitor degrades cleanly
    /// without panicking.
    #[must_use]
    pub fn start(
        config: IdleMonitorConfig,
        idle_service: Option<IdleService>,
        callbacks: IdleMonitorCallbacks,
    ) -> Self {
        let flag_path = idle_service
            .as_ref()
            .map(|svc| svc.flag_path().to_path_buf())
            .unwrap_or_else(default_stay_awake_path);
        let mut machine = IdleStateMachine::with_stay_awake_path(config, flag_path);
        if let Some(svc) = &idle_service {
            let snap = svc.snapshot();
            let _ = machine.set_inhibit_state(snap.stay_awake, snap.active_inhibitors);
        }
        let shared = Arc::new(IdleMonitorShared {
            machine: Mutex::new(machine),
            registry: Mutex::new(ScreenSaverInhibitRegistry::default()),
            callbacks,
            idle_service,
        });
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let thread_shared = Arc::clone(&shared);
        let thread = thread::Builder::new()
            .name("runeshell-idle".to_owned())
            .spawn(move || run_wayland_idle_thread(config, thread_shared, cmd_rx))
            .ok();

        Self {
            shared,
            cmd_tx: thread.as_ref().map(|_| cmd_tx),
            thread,
        }
    }

    /// Returns the current [`IdleMonitorConfig`].
    #[must_use]
    pub fn config(&self) -> IdleMonitorConfig {
        self.shared
            .machine
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .config()
    }

    /// Returns `true` when idle timeouts are currently suppressed (strictly read-only).
    #[must_use]
    pub fn is_inhibited(&self) -> bool {
        self.shared.read_status_readonly().is_inhibited()
    }

    /// Returns `true` when locked (strictly read-only).
    #[must_use]
    pub fn is_locked(&self) -> bool {
        self.shared
            .machine
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_locked()
    }

    /// Returns the current [`IdleMonitorStatus`] snapshot (strictly read-only; never fires
    /// `on_status_change` or other side effects).
    #[must_use]
    pub fn status(&self) -> IdleMonitorStatus {
        self.shared.read_status_readonly()
    }

    /// Dynamically reconfigures timeouts and enabled state, recreating Wayland idle notifications
    /// when active.
    pub fn set_config(&self, config: IdleMonitorConfig) -> IdleMonitorStatus {
        let (action, rearm, changed, status) = {
            let mut machine = self
                .shared
                .machine
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let prev = machine.status();
            let (action, rearm) = machine.set_config(config);
            let next = machine.status();
            (action, rearm, next != prev, next)
        };
        if rearm && let Some(tx) = &self.cmd_tx {
            let _ = tx.send(IdleThreadCmd::Reconfigure(config));
        }
        self.shared
            .dispatch_action(action, changed.then(|| status.clone()));
        status
    }

    /// Enables or disables idle monitoring dynamically.
    pub fn set_enabled(&self, enabled: bool) -> IdleMonitorStatus {
        let mut next = self.config();
        next.enabled = enabled;
        self.set_config(next)
    }

    /// Toggles idle monitoring enabled/disabled dynamically.
    pub fn toggle(&self) -> IdleMonitorStatus {
        let currently_enabled = self.config().enabled;
        self.set_enabled(!currently_enabled)
    }

    /// Updates inhibit state directly (e.g. when `IdleService` publishes a new [`IdleSnapshot`]).
    pub fn sync_inhibit_snapshot(&self, snap: &IdleSnapshot) -> IdleMonitorStatus {
        let (action, changed, status) = {
            let mut machine = self
                .shared
                .machine
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let (action, changed) =
                machine.set_inhibit_state(snap.stay_awake, snap.active_inhibitors);
            (action, changed, machine.status())
        };
        self.shared
            .dispatch_action(action, changed.then(|| status.clone()));
        status
    }

    /// Updates external lock state (e.g. `set_locked(false)` when the lock screen unlocks).
    pub fn set_locked(&self, locked: bool) -> IdleMonitorStatus {
        let (changed, status) = {
            let mut machine = self
                .shared
                .machine
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let changed = machine.set_locked(locked);
            (changed, machine.status())
        };
        self.shared
            .dispatch_action(None, changed.then(|| status.clone()));
        status
    }

    /// Injects an `org.freedesktop.ScreenSaver.Inhibit` request directly into the registry (for
    /// deterministic offline unit testing).
    ///
    /// # Errors
    /// Returns [`ServiceError`] if the 256-inhibitor limit is exceeded.
    pub fn add_app_inhibitor(
        &self,
        owner: impl Into<String>,
        app: &str,
        reason: &str,
    ) -> Result<u32, ServiceError> {
        let cookie = {
            let mut reg = self
                .shared
                .registry
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            reg.inhibit(owner, app, reason)?
        };
        self.shared.apply_registry_inhibitors();
        Ok(cookie)
    }

    /// Releases an `org.freedesktop.ScreenSaver` cookie directly (matching caller `owner`).
    pub fn remove_app_inhibitor(&self, owner: &str, cookie: u32) -> bool {
        let removed = {
            let mut reg = self
                .shared
                .registry
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            reg.uninhibit(owner, cookie)
        };
        if removed {
            self.shared.apply_registry_inhibitors();
        }
        removed
    }

    /// Drops every `org.freedesktop.ScreenSaver` inhibit held by a disconnected D-Bus `owner`.
    pub fn release_inhibitor_owner(&self, owner: &str) -> bool {
        let removed = {
            let mut reg = self
                .shared
                .registry
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            reg.remove_owner(owner)
        };
        if removed {
            self.shared.apply_registry_inhibitors();
        }
        removed
    }

    /// Injects an idle notification event through the exact same dispatch path used by Wayland.
    pub fn handle_notification(&self, kind: IdleNotificationKind, idled: bool) {
        self.shared.handle_notification(kind, idled);
    }
}

impl Drop for IdleMonitor {
    fn drop(&mut self) {
        if let Some(tx) = self.cmd_tx.take() {
            let _ = tx.send(IdleThreadCmd::Shutdown);
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

struct WaylandIdleState {
    shared: Arc<IdleMonitorShared>,
    seat: Option<wl_seat::WlSeat>,
    notifier: Option<ext_idle_notifier_v1::ExtIdleNotifierV1>,
    screensaver_notif: Option<ext_idle_notification_v1::ExtIdleNotificationV1>,
    lock_notif: Option<ext_idle_notification_v1::ExtIdleNotificationV1>,
    generation: u64,
    config: IdleMonitorConfig,
}

impl WaylandIdleState {
    fn reconfigure(&mut self, qh: &QueueHandle<Self>, config: IdleMonitorConfig) {
        self.config = config;
        self.destroy_notifications();
        self.generation = self.generation.saturating_add(1);

        if !config.enabled {
            return;
        }
        let (Some(notifier), Some(seat)) = (&self.notifier, &self.seat) else {
            return;
        };

        let generation = self.generation;
        if let Some(ms) = IdleMonitorConfig::timeout_ms(config.screensaver_secs) {
            self.screensaver_notif = Some(notifier.get_idle_notification(
                ms,
                seat,
                qh,
                (IdleNotificationKind::Screensaver, generation),
            ));
        }
        if let Some(ms) = IdleMonitorConfig::timeout_ms(config.lock_secs) {
            self.lock_notif = Some(notifier.get_idle_notification(
                ms,
                seat,
                qh,
                (IdleNotificationKind::Lock, generation),
            ));
        }
    }

    fn destroy_notifications(&mut self) {
        if let Some(notif) = self.screensaver_notif.take() {
            notif.destroy();
        }
        if let Some(notif) = self.lock_notif.take() {
            notif.destroy();
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for WaylandIdleState {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _data: &(),
        _conn: &WaylandConnection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            if interface == "wl_seat" && state.seat.is_none() {
                state.seat =
                    Some(registry.bind::<wl_seat::WlSeat, _, _>(name, version.min(1), qh, ()));
            } else if interface == "ext_idle_notifier_v1" && state.notifier.is_none() {
                state.notifier = Some(
                    registry.bind::<ext_idle_notifier_v1::ExtIdleNotifierV1, _, _>(
                        name,
                        version.min(1),
                        qh,
                        (),
                    ),
                );
            }
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for WaylandIdleState {
    fn event(
        _state: &mut Self,
        _proxy: &wl_seat::WlSeat,
        _event: wl_seat::Event,
        _data: &(),
        _conn: &WaylandConnection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ext_idle_notifier_v1::ExtIdleNotifierV1, ()> for WaylandIdleState {
    fn event(
        _state: &mut Self,
        _proxy: &ext_idle_notifier_v1::ExtIdleNotifierV1,
        _event: ext_idle_notifier_v1::Event,
        _data: &(),
        _conn: &WaylandConnection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ext_idle_notification_v1::ExtIdleNotificationV1, (IdleNotificationKind, u64)>
    for WaylandIdleState
{
    fn event(
        state: &mut Self,
        _proxy: &ext_idle_notification_v1::ExtIdleNotificationV1,
        event: ext_idle_notification_v1::Event,
        &(kind, generation): &(IdleNotificationKind, u64),
        _conn: &WaylandConnection,
        _qh: &QueueHandle<Self>,
    ) {
        if generation != state.generation {
            return;
        }
        match event {
            ext_idle_notification_v1::Event::Idled => {
                state.shared.handle_notification(kind, true);
            }
            ext_idle_notification_v1::Event::Resumed => {
                state.shared.handle_notification(kind, false);
            }
            _ => {}
        }
    }
}

fn is_wayland_would_block(err: &wayland_client::backend::WaylandError) -> bool {
    matches!(
        err,
        wayland_client::backend::WaylandError::Io(io_err)
            if io_err.kind() == ErrorKind::WouldBlock
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WaylandReadOutcome {
    /// Socket drained (`Ok(0)` from libwayland `wl_display_read_events` on `EAGAIN` or explicit
    /// `WouldBlock`); edge-triggered readiness has been cleared.
    Drained,
    /// Dispatched at least one event; keep readiness armed to drain any remaining buffered bytes.
    EventsRead,
    /// Fatal Wayland/socket error; event loop should terminate.
    Fatal,
}

fn try_read_wayland_stream<F>(stream: &UnixStream, read_events: F) -> WaylandReadOutcome
where
    F: FnOnce() -> Result<usize, wayland_client::backend::WaylandError>,
{
    match stream.try_io(Interest::READABLE, || match read_events() {
        Ok(0) => {
            // `libwayland`'s `wl_display_read_events` returns `0` (`Ok(0)`) on `EAGAIN` rather
            // than `Err(WouldBlock)`. Returning `WouldBlock` tells `UnixStream::try_io` to clear
            // edge-triggered `READABLE` readiness so the next `readable().await` sleeps in
            // `epoll_wait` instead of busy-spinning at 100% CPU.
            Err(std::io::Error::from(ErrorKind::WouldBlock))
        }
        Ok(_) => Ok(()),
        Err(wayland_client::backend::WaylandError::Io(io_err)) => Err(io_err),
        Err(err) => Err(std::io::Error::other(err)),
    }) {
        Ok(()) => WaylandReadOutcome::EventsRead,
        Err(err) if err.kind() == ErrorKind::WouldBlock => WaylandReadOutcome::Drained,
        Err(err) => {
            tracing::debug!(error = %err, "Wayland idle read error");
            WaylandReadOutcome::Fatal
        }
    }
}

async fn run_screensaver_dbus_server(
    shared: Arc<IdleMonitorShared>,
    mut shutdown_rx: tokio::sync::oneshot::Receiver<()>,
) {
    let Ok(conn) = Connection::session().await else {
        tracing::debug!("session D-Bus unavailable; org.freedesktop.ScreenSaver server disabled");
        return;
    };

    for path in [SCREENSAVER_OBJECT_PATH, SCREENSAVER_LEGACY_OBJECT_PATH] {
        let iface = ScreenSaverDbusInterface {
            shared: Arc::clone(&shared),
        };
        if let Err(err) = conn.object_server().at(path, iface).await {
            tracing::debug!(path, error = %err, "failed to export org.freedesktop.ScreenSaver");
        }
    }

    if let Err(err) = conn.request_name(SCREENSAVER_BUS_NAME).await {
        tracing::debug!(error = %err, "failed to request org.freedesktop.ScreenSaver name");
    }

    let dbus_proxy = match DBusProxy::new(&conn).await {
        Ok(p) => p,
        Err(err) => {
            tracing::debug!(error = %err, "failed to create DBusProxy for NameOwnerChanged");
            let _ = (&mut shutdown_rx).await;
            cleanup_screensaver_server(&conn).await;
            return;
        }
    };

    let mut owner_stream = match dbus_proxy.receive_name_owner_changed().await {
        Ok(s) => s,
        Err(err) => {
            tracing::debug!(error = %err, "failed to subscribe to NameOwnerChanged");
            let _ = (&mut shutdown_rx).await;
            cleanup_screensaver_server(&conn).await;
            return;
        }
    };

    loop {
        tokio::select! {
            _ = &mut shutdown_rx => break,
            maybe_sig = owner_stream.next() => {
                let Some(sig) = maybe_sig else { break };
                if let Ok(args) = sig.args() {
                    let name = args.name().as_str();
                    let old_owner = args.old_owner().as_ref().map(|s| s.as_str()).unwrap_or("");
                    let new_owner = args.new_owner().as_ref().map(|s| s.as_str()).unwrap_or("");
                    if name == old_owner && new_owner.is_empty() && !old_owner.is_empty() {
                        let removed = {
                            let mut reg = shared
                                .registry
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            reg.remove_owner(old_owner)
                        };
                        if removed {
                            shared.apply_registry_inhibitors();
                        }
                    } else if name == SCREENSAVER_BUS_NAME && new_owner.is_empty() {
                        let cleared = {
                            let mut reg = shared
                                .registry
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            reg.clear()
                        };
                        if cleared {
                            shared.apply_registry_inhibitors();
                        }
                    }
                }
            }
        }
    }

    cleanup_screensaver_server(&conn).await;
}

async fn cleanup_screensaver_server(conn: &Connection) {
    let _ = conn.release_name(SCREENSAVER_BUS_NAME).await;
    for path in [SCREENSAVER_OBJECT_PATH, SCREENSAVER_LEGACY_OBJECT_PATH] {
        let _ = conn
            .object_server()
            .remove::<ScreenSaverDbusInterface, _>(path)
            .await;
    }
}

fn run_wayland_idle_thread(
    initial_config: IdleMonitorConfig,
    shared: Arc<IdleMonitorShared>,
    mut cmd_rx: mpsc::UnboundedReceiver<IdleThreadCmd>,
) {
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            tracing::warn!(error = %err, "failed to create runeshell-idle runtime");
            return;
        }
    };

    rt.block_on(async move {
        let (dbus_stop_tx, dbus_stop_rx) = tokio::sync::oneshot::channel();
        let dbus_task = tokio::spawn(run_screensaver_dbus_server(
            Arc::clone(&shared),
            dbus_stop_rx,
        ));

        let conn = match WaylandConnection::connect_to_env() {
            Ok(c) => c,
            Err(err) => {
                tracing::debug!(error = %err, "Wayland display unavailable; IdleMonitor staying passive");
                while let Some(cmd) = cmd_rx.recv().await {
                    if matches!(cmd, IdleThreadCmd::Shutdown) {
                        break;
                    }
                }
                let _ = dbus_stop_tx.send(());
                let _ = dbus_task.await;
                return;
            }
        };

        let display = conn.display();
        let mut queue = conn.new_event_queue::<WaylandIdleState>();
        let qh = queue.handle();
        let _registry = display.get_registry(&qh, ());

        let mut state = WaylandIdleState {
            shared,
            seat: None,
            notifier: None,
            screensaver_notif: None,
            lock_notif: None,
            generation: 0,
            config: initial_config,
        };

        if let Err(err) = queue.roundtrip(&mut state) {
            tracing::warn!(error = %err, "Wayland ext-idle-notify-v1 roundtrip failed");
            let _ = dbus_stop_tx.send(());
            let _ = dbus_task.await;
            return;
        }

        if state.notifier.is_none() || state.seat.is_none() {
            tracing::debug!(
                has_notifier = state.notifier.is_some(),
                has_seat = state.seat.is_some(),
                "compositor missing ext_idle_notifier_v1 or wl_seat; idle monitor passive"
            );
            while let Some(cmd) = cmd_rx.recv().await {
                if matches!(cmd, IdleThreadCmd::Shutdown) {
                    break;
                }
            }
            let _ = dbus_stop_tx.send(());
            let _ = dbus_task.await;
            return;
        }

        state.reconfigure(&qh, initial_config);
        let _ = conn.flush();

        let wayland_stream = match conn.as_fd().try_clone_to_owned().and_then(|owned_fd| {
            let std_stream = StdUnixStream::from(owned_fd);
            std_stream.set_nonblocking(true)?;
            UnixStream::from_std(std_stream)
        }) {
            Ok(stream) => stream,
            Err(err) => {
                tracing::warn!(error = %err, "failed to register Wayland socket with tokio");
                state.destroy_notifications();
                let _ = conn.flush();
                let _ = dbus_stop_tx.send(());
                let _ = dbus_task.await;
                return;
            }
        };

        loop {
            let dispatched = match queue.dispatch_pending(&mut state) {
                Ok(n) => n,
                Err(err) => {
                    tracing::debug!(error = %err, "Wayland idle dispatch failed");
                    break;
                }
            };
            if let Err(err) = conn.flush() {
                if is_wayland_would_block(&err) {
                    // Socket send buffer temporarily full; wait until writable or command arrives.
                    tokio::select! {
                        cmd = cmd_rx.recv() => {
                            match cmd {
                                Some(IdleThreadCmd::Reconfigure(cfg)) => {
                                    state.reconfigure(&qh, cfg);
                                }
                                Some(IdleThreadCmd::Shutdown) | None => break,
                            }
                        }
                        res = wayland_stream.writable() => {
                            match res {
                                Ok(()) => {
                                    let flush_res = wayland_stream.try_io(Interest::WRITABLE, || {
                                        conn.flush().map_err(|flush_err| match flush_err {
                                            wayland_client::backend::WaylandError::Io(io_err) => {
                                                io_err
                                            }
                                            other => std::io::Error::other(other),
                                        })
                                    });
                                    if let Err(io_err) = flush_res
                                        && io_err.kind() != ErrorKind::WouldBlock
                                    {
                                        tracing::debug!(error = %io_err, "Wayland idle flush failed");
                                        break;
                                    }
                                }
                                Err(io_err) => {
                                    tracing::debug!(error = %io_err, "Wayland idle writable wait failed");
                                    break;
                                }
                            }
                        }
                    }
                    continue;
                }
                tracing::debug!(error = %err, "Wayland idle flush failed");
                break;
            }

            if let Some(read_guard) = conn.prepare_read() {
                tokio::select! {
                    cmd = cmd_rx.recv() => {
                        drop(read_guard);
                        match cmd {
                            Some(IdleThreadCmd::Reconfigure(cfg)) => {
                                state.reconfigure(&qh, cfg);
                            }
                            Some(IdleThreadCmd::Shutdown) | None => break,
                        }
                    }
                    readable = wayland_stream.readable() => {
                        match readable {
                            Ok(()) => {
                                if try_read_wayland_stream(&wayland_stream, || read_guard.read())
                                    == WaylandReadOutcome::Fatal
                                {
                                    break;
                                }
                            }
                            Err(err) => {
                                drop(read_guard);
                                tracing::debug!(error = %err, "Wayland idle fd readiness error");
                                break;
                            }
                        }
                    }
                }
            } else if dispatched == 0 {
                // Defensive backoff if another queue unexpectedly holds unread events.
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        }

        state.destroy_notifications();
        let _ = conn.flush();
        let _ = dbus_stop_tx.send(());
        let _ = dbus_task.await;
    });
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use super::*;

    #[test]
    fn toggles_stay_awake_flag_cleanly_offline() {
        let dir = tempfile::tempdir().expect("tempdir");
        let flag = dir.path().join("indicators/stay-awake");
        let svc = IdleService::with_flag_path(flag.clone());
        assert!(!svc.snapshot().is_inhibited());
        assert!(!flag.exists());

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("rt");

        let on = rt.block_on(svc.set_inhibited(true)).expect("enable");
        assert!(on.stay_awake);
        assert!(on.is_inhibited());
        assert!(flag.exists());

        let off = rt.block_on(svc.toggle()).expect("toggle off");
        assert!(!off.stay_awake);
        assert!(!off.is_inhibited());
        assert!(!flag.exists());

        // External file creation detected by refresh_from_disk.
        write_file_atomic(&flag, b"1\n").expect("external write");
        let refreshed = svc.refresh_from_disk().expect("detected change");
        assert!(refreshed.stay_awake);
    }

    #[test]
    fn parses_idle_monitor_config_from_shell_json_aliases() {
        let cfg = IdleMonitorConfig::from_json(r#"{"screensaver": 90, "lock": 600}"#)
            .expect("parse shell.json idle block");
        assert!(cfg.enabled);
        assert_eq!(cfg.screensaver_secs, 90);
        assert_eq!(cfg.lock_secs, 600);
        assert_eq!(IdleMonitorConfig::timeout_ms(90), Some(90_000));
        assert_eq!(IdleMonitorConfig::timeout_ms(0), None);
        assert_eq!(cfg.first_idle_timeout(), 90);
        assert_eq!(IdleMonitorConfig::delay_after_first_idle(90, 90), 0);
        assert_eq!(IdleMonitorConfig::delay_after_first_idle(600, 90), 510);

        let full = IdleMonitorConfig::from_json(
            r#"{"enabled": false, "screensaver_secs": 0, "lock_secs": 120}"#,
        )
        .expect("parse full idle config");
        assert!(!full.enabled);
        assert_eq!(full.screensaver_secs, 0);
        assert_eq!(full.lock_secs, 120);
        assert_eq!(full.first_idle_timeout(), 120);

        let from_shell: IdleMonitorConfig = IdleConfig {
            screensaver: 150,
            lock: 300,
            extra: serde_json::Map::new(),
        }
        .into();
        assert_eq!(from_shell, IdleMonitorConfig::default());
    }

    #[test]
    fn suppresses_screensaver_and_lock_when_inhibited_or_disabled_and_getters_are_side_effect_free()
    {
        let ss_start = Arc::new(AtomicUsize::new(0));
        let ss_stop = Arc::new(AtomicUsize::new(0));
        let lock_count = Arc::new(AtomicUsize::new(0));
        let status_changes = Arc::new(AtomicUsize::new(0));

        let callbacks = IdleMonitorCallbacks::noop()
            .with_screensaver_start({
                let c = Arc::clone(&ss_start);
                move || {
                    c.fetch_add(1, Ordering::SeqCst);
                }
            })
            .with_screensaver_stop({
                let c = Arc::clone(&ss_stop);
                move || {
                    c.fetch_add(1, Ordering::SeqCst);
                }
            })
            .with_lock({
                let c = Arc::clone(&lock_count);
                move || {
                    c.fetch_add(1, Ordering::SeqCst);
                }
            })
            .with_status_change({
                let c = Arc::clone(&status_changes);
                move |_| {
                    c.fetch_add(1, Ordering::SeqCst);
                }
            });

        let dir = tempfile::tempdir().expect("tempdir");
        let svc = IdleService::with_flag_path(dir.path().join("stay-awake"));
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("rt");
        let monitor =
            IdleMonitor::offline(IdleMonitorConfig::default(), Some(svc.clone()), callbacks);

        // Read-only getters must NEVER fire on_status_change.
        let _ = monitor.status();
        let _ = monitor.is_inhibited();
        let _ = monitor.status();
        assert_eq!(status_changes.load(Ordering::SeqCst), 0);

        // Stay-awake via attached IdleService suppresses screensaver and lock.
        let _ = rt
            .block_on(svc.set_inhibited(true))
            .expect("enable stay-awake");
        assert!(monitor.is_inhibited());
        assert!(!monitor.status().enabled);
        assert_eq!(status_changes.load(Ordering::SeqCst), 0);

        monitor.handle_notification(IdleNotificationKind::Screensaver, true);
        monitor.handle_notification(IdleNotificationKind::Lock, true);
        assert_eq!(ss_start.load(Ordering::SeqCst), 0);
        assert_eq!(lock_count.load(Ordering::SeqCst), 0);

        let _ = rt
            .block_on(svc.set_inhibited(false))
            .expect("disable stay-awake");
        assert!(!monitor.is_inhibited());

        // App inhibitor via org.freedesktop.ScreenSaver registry suppresses idle & releases on owner drop.
        let cookie = monitor
            .add_app_inhibitor(":1.42", "firefox", "Playing video")
            .expect("inhibit");
        assert!(monitor.is_inhibited());
        let st_inhibited = monitor.status();
        assert!(!st_inhibited.enabled);
        assert_eq!(st_inhibited.app_inhibitors.len(), 1);
        assert_eq!(st_inhibited.app_inhibitors[0].app, "firefox");
        // Another caller cannot uninhibit someone else's cookie.
        assert!(!monitor.remove_app_inhibitor(":1.99", cookie));
        assert!(monitor.is_inhibited());
        // Disconnecting owner releases all cookies held by that unique name.
        assert!(monitor.release_inhibitor_owner(":1.42"));
        assert!(!monitor.is_inhibited());

        // Disabling via set_enabled / toggle suppresses idle actions.
        let st = monitor.toggle();
        assert!(!st.enabled);
        assert!(st.is_inhibited());
        monitor.handle_notification(IdleNotificationKind::Screensaver, true);
        monitor.handle_notification(IdleNotificationKind::Lock, true);
        assert_eq!(ss_start.load(Ordering::SeqCst), 0);
        assert_eq!(lock_count.load(Ordering::SeqCst), 0);
        assert_eq!(ss_stop.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn transitions_screensaver_to_lock_and_emits_omarchy_service_qml_status_json() {
        let ss_start = Arc::new(AtomicUsize::new(0));
        let ss_stop = Arc::new(AtomicUsize::new(0));
        let lock_count = Arc::new(AtomicUsize::new(0));

        let callbacks = IdleMonitorCallbacks::noop()
            .with_screensaver_start({
                let c = Arc::clone(&ss_start);
                move || {
                    c.fetch_add(1, Ordering::SeqCst);
                }
            })
            .with_screensaver_stop({
                let c = Arc::clone(&ss_stop);
                move || {
                    c.fetch_add(1, Ordering::SeqCst);
                }
            })
            .with_lock({
                let c = Arc::clone(&lock_count);
                move || {
                    c.fetch_add(1, Ordering::SeqCst);
                }
            });

        let monitor = IdleMonitor::offline(IdleMonitorConfig::default(), None, callbacks);

        // 1. Screensaver triggers on screensaver idle.
        monitor.handle_notification(IdleNotificationKind::Screensaver, true);
        assert_eq!(ss_start.load(Ordering::SeqCst), 1);
        let status = monitor.status();
        assert!(status.screensaver_started);
        assert!(!monitor.is_locked());

        // Verify exact camelCase JSON schema matching Omarchy Service.qml::statusJson().
        let json_val: serde_json::Value =
            serde_json::from_str(&status.to_json().expect("json")).expect("parse json");
        assert_eq!(json_val["enabled"], true);
        assert_eq!(json_val["stayAwake"], false);
        assert_eq!(json_val["stayAwakeStateLoaded"], true);
        assert!(json_val["stayAwakeStatePath"].is_string());
        assert!(json_val["appInhibitors"].is_array());
        assert_eq!(json_val["idle"], true);
        assert_eq!(json_val["inIdleCycle"], true);
        assert_eq!(json_val["screensaverStarted"], true);
        assert_eq!(json_val["screensaver"], 150);
        assert_eq!(json_val["lock"], 300);
        assert_eq!(json_val["screensaverDelay"], 0);
        assert_eq!(json_val["lockDelay"], 150);
        assert!(json_val["timers"]["idleMonitorRearm"].is_boolean());
        assert!(json_val["timers"]["screensaver"].is_boolean());
        assert!(json_val["timers"]["lock"].is_boolean());
        assert!(json_val["timers"]["screensaverLaunchGrace"].is_boolean());
        assert!(json_val["processes"]["screensaver"].is_boolean());
        assert!(json_val["processes"]["lock"].is_boolean());
        assert!(json_val["processes"]["wake"].is_boolean());
        assert!(json_val["lastEvent"].is_string());
        assert!(json_val["lastEventAt"].is_string());

        // 2. Resuming before lock stops screensaver.
        monitor.handle_notification(IdleNotificationKind::Screensaver, false);
        assert_eq!(ss_stop.load(Ordering::SeqCst), 1);
        assert!(!monitor.status().screensaver_started);

        // 3. Screensaver -> Lock transition clears screensaverStarted and sets locked.
        monitor.handle_notification(IdleNotificationKind::Screensaver, true);
        assert_eq!(ss_start.load(Ordering::SeqCst), 2);
        monitor.handle_notification(IdleNotificationKind::Lock, true);
        assert_eq!(lock_count.load(Ordering::SeqCst), 1);
        assert!(monitor.is_locked());
        assert!(!monitor.status().screensaver_started);

        // 4. Unlocking resets locked so future cycles can run again.
        let _ = monitor.set_locked(false);
        assert!(!monitor.is_locked());

        // 5. Disabling while screensaver is active immediately stops screensaver.
        monitor.handle_notification(IdleNotificationKind::Screensaver, true);
        assert!(monitor.status().screensaver_started);
        let disabled = monitor.set_enabled(false);
        assert!(!disabled.enabled);
        assert!(!disabled.screensaver_started);
        assert_eq!(ss_stop.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn screensaver_registry_enforces_limit_nonzero_cookies_and_owner_isolation() {
        let mut reg = ScreenSaverInhibitRegistry::new(0);
        let c1 = reg.inhibit(":1.1", "vlc", "movie").expect("c1");
        assert_ne!(c1, 0);
        let c2 = reg.inhibit(":1.2", "chrome", "meet").expect("c2");
        assert_ne!(c2, c1);
        assert_eq!(reg.len(), 2);

        // Cross-owner UnInhibit is ignored.
        assert!(!reg.uninhibit(":1.2", c1));
        assert_eq!(reg.len(), 2);
        assert!(reg.uninhibit(":1.1", c1));
        assert_eq!(reg.len(), 1);

        // Fill up to cap and verify 257th fails.
        for i in 0..(MAX_SCREENSAVER_INHIBITORS - 1) {
            let _ = reg.inhibit(":1.3", "app", &format!("r{i}")).expect("fill");
        }
        assert!(reg.inhibit(":1.4", "overflow", "too many").is_err());

        // Disconnecting :1.3 removes all its leases at once.
        assert!(reg.remove_owner(":1.3"));
        assert_eq!(reg.len(), 1);
    }

    #[test]
    fn wayland_fd_read_clears_readiness_on_zero_event_read_and_wakes_on_peer_write() {
        use std::io::{Read, Write};
        use std::time::Duration;

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .enable_time()
            .build()
            .expect("rt");

        rt.block_on(async {
            let (client, mut server) = StdUnixStream::pair().expect("unix socket pair");
            client.set_nonblocking(true).expect("set nonblocking");
            // Keep a separate raw handle to the same socket (just like `libwayland`'s
            // `WaylandConnection` reads the underlying fd independently of Tokio's `UnixStream`).
            let mut raw_client = client.try_clone().expect("clone raw client");
            let stream = UnixStream::from_std(client).expect("tokio UnixStream");

            // Simulate libwayland's `wl_display_read_events` returning `Ok(0)` on EAGAIN:
            // After clearing readiness, `stream.readable()` MUST sleep instead of spinning.
            let mut wakeups = 0usize;
            let mut loop_budget = 0usize;
            while loop_budget < 8 {
                loop_budget += 1;
                match tokio::time::timeout(Duration::from_millis(40), stream.readable()).await {
                    Ok(Ok(())) => {
                        wakeups += 1;
                        let outcome = try_read_wayland_stream(&stream, || {
                            let mut buf = [0u8; 16];
                            match raw_client.read(&mut buf) {
                                Ok(0) => Err(wayland_client::backend::WaylandError::Io(
                                    std::io::Error::from(ErrorKind::BrokenPipe),
                                )),
                                Ok(n) => Ok(n),
                                // Mimic libwayland returning Ok(0) instead of WouldBlock on EAGAIN.
                                Err(e) if e.kind() == ErrorKind::WouldBlock => Ok(0),
                                Err(e) => Err(wayland_client::backend::WaylandError::Io(e)),
                            }
                        });
                        assert_eq!(outcome, WaylandReadOutcome::Drained);
                    }
                    Ok(Err(err)) => panic!("unexpected UnixStream error: {err}"),
                    Err(_) => break, // Properly slept in epoll_wait without spinning!
                }
            }
            assert!(
                wakeups <= 1,
                "expected at most 1 initial wakeup before sleeping in epoll_wait, got {wakeups}"
            );

            // Writing a byte from the peer must immediately wake `stream.readable()`.
            server.write_all(b"x").expect("peer write");
            tokio::time::timeout(Duration::from_millis(200), stream.readable())
                .await
                .expect("should wake on peer write")
                .expect("readable");
            let outcome = try_read_wayland_stream(&stream, || {
                let mut buf = [0u8; 16];
                let n = raw_client.read(&mut buf).expect("read byte");
                Ok(n)
            });
            assert_eq!(outcome, WaylandReadOutcome::EventsRead);
        });
    }
}
