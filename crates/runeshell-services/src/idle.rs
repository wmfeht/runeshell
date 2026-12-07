//! Idle inhibition and native Wayland `ext-idle-notify-v1` monitoring service.
//!
//! Coordinates:
//! - `~/.local/state/omarchy/indicators/stay-awake` with `org.freedesktop.ScreenSaver` D-Bus
//!   `Inhibit` / `UnInhibit` ([`IdleService`]).
//! - Native Wayland `ext_idle_notifier_v1` / `ext_idle_notification_v1` timers for screensaver
//!   and lock transitions ([`IdleMonitor`]).

use std::fs;
use std::io::ErrorKind;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream as StdUnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::{self, JoinHandle};

use serde::{Deserialize, Serialize};
use tokio::io::Interest;
use tokio::net::UnixStream;
use tokio::sync::{Mutex as AsyncMutex, mpsc};
use wayland_client::protocol::{wl_registry, wl_seat};
use wayland_client::{Connection as WaylandConnection, Dispatch, QueueHandle};
use wayland_protocols::ext::idle_notify::v1::client::{
    ext_idle_notification_v1, ext_idle_notifier_v1,
};
use zbus::{Connection, Proxy};

use crate::ServiceError;
use crate::config::{IdleConfig, write_file_atomic};
use crate::fs_watch::{self, WatchGuard, WatchTarget};

pub const DEFAULT_SCREENSAVER_SECS: u64 = 150;
pub const DEFAULT_LOCK_SECS: u64 = 300;

pub const SCREENSAVER_BUS_NAME: &str = "org.freedesktop.ScreenSaver";
pub const SCREENSAVER_OBJECT_PATH: &str = "/org/freedesktop/ScreenSaver";
pub const SCREENSAVER_INTERFACE: &str = "org.freedesktop.ScreenSaver";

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
}

/// JSON-serializable status snapshot matching `omarchy-shell idle status`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdleMonitorStatus {
    pub enabled: bool,
    pub inhibited: bool,
    pub stay_awake: bool,
    pub screensaver_secs: u64,
    pub lock_secs: u64,
    pub screensaver_active: bool,
    pub locked: bool,
}

impl IdleMonitorStatus {
    /// Serializes this status snapshot as compact JSON.
    ///
    /// # Errors
    /// Returns [`ServiceError::Json`] if serialization fails.
    pub fn to_json(&self) -> Result<String, ServiceError> {
        Ok(serde_json::to_string(self)?)
    }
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
    active_inhibitors: u32,
    screensaver_active: bool,
    locked: bool,
    screensaver_idle: bool,
    lock_idle: bool,
}

impl IdleStateMachine {
    /// Creates a new state machine initialized with `config`.
    #[must_use]
    pub const fn new(config: IdleMonitorConfig) -> Self {
        Self {
            config,
            stay_awake: false,
            active_inhibitors: 0,
            screensaver_active: false,
            locked: false,
            screensaver_idle: false,
            lock_idle: false,
        }
    }

    /// Returns the active [`IdleMonitorConfig`].
    #[must_use]
    pub const fn config(&self) -> IdleMonitorConfig {
        self.config
    }

    /// Returns `true` when idle actions must be suppressed (`stay_awake` OR active inhibitors OR `!enabled`).
    #[must_use]
    pub const fn is_inhibited(&self) -> bool {
        self.stay_awake || self.active_inhibitors > 0 || !self.config.enabled
    }

    /// Builds the current [`IdleMonitorStatus`] snapshot.
    #[must_use]
    pub const fn status(&self) -> IdleMonitorStatus {
        IdleMonitorStatus {
            enabled: self.config.enabled,
            inhibited: self.is_inhibited(),
            stay_awake: self.stay_awake,
            screensaver_secs: self.config.screensaver_secs,
            lock_secs: self.config.lock_secs,
            screensaver_active: self.screensaver_active,
            locked: self.locked,
        }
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
        }
        (action, timers_changed)
    }

    /// Updates `stay_awake` and `active_inhibitors` from [`IdleSnapshot`].
    pub fn set_inhibit_state(
        &mut self,
        stay_awake: bool,
        active_inhibitors: u32,
    ) -> Option<IdleAction> {
        self.stay_awake = stay_awake;
        self.active_inhibitors = active_inhibitors;
        if self.is_inhibited() && self.screensaver_active {
            self.screensaver_active = false;
            Some(IdleAction::StopScreensaver)
        } else {
            None
        }
    }

    /// Updates external lock state (e.g. cleared when the lock screen unlocks).
    pub fn set_locked(&mut self, locked: bool) {
        self.locked = locked;
        if locked {
            self.screensaver_active = false;
        }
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
                Some(IdleAction::StartScreensaver)
            }
            (IdleNotificationKind::Screensaver, false) => {
                self.screensaver_idle = false;
                if self.screensaver_active {
                    self.screensaver_active = false;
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

fn spawn_detached_quiet(program: &str, args: &[&str]) {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    match cmd.spawn() {
        Ok(_child) => {}
        Err(err) => {
            tracing::debug!(program, error = %err, "idle monitor helper spawn failed");
        }
    }
}

fn default_spawn_screensaver() {
    spawn_detached_quiet("omarchy-screensaver", &[]);
}

fn default_stop_screensaver() {
    spawn_detached_quiet(
        "pkill",
        &["-f", "[/]usr/lib/omarchy-screensaver/omarchy-screensaver"],
    );
}

fn default_spawn_lock() {
    spawn_detached_quiet("omarchy-system-lock", &[]);
}

enum IdleThreadCmd {
    Reconfigure(IdleMonitorConfig),
    Shutdown,
}

struct IdleMonitorShared {
    machine: Mutex<IdleStateMachine>,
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
                let action = machine.set_inhibit_state(snap.stay_awake, snap.active_inhibitors);
                (action, machine.status())
            };
            self.dispatch_action(action, Some(status));
        }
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

/// Native Wayland `ext-idle-notify-v1` monitor running on a dedicated `runeshell-idle` thread.
pub struct IdleMonitor {
    shared: Arc<IdleMonitorShared>,
    cmd_tx: Option<mpsc::UnboundedSender<IdleThreadCmd>>,
    thread: Option<JoinHandle<()>>,
}

impl IdleMonitor {
    /// Creates an offline [`IdleMonitor`] without connecting to a Wayland compositor (ideal for
    /// deterministic unit tests).
    #[must_use]
    pub fn offline(
        config: IdleMonitorConfig,
        idle_service: Option<IdleService>,
        callbacks: IdleMonitorCallbacks,
    ) -> Self {
        let mut machine = IdleStateMachine::new(config);
        if let Some(svc) = &idle_service {
            let snap = svc.snapshot();
            let _ = machine.set_inhibit_state(snap.stay_awake, snap.active_inhibitors);
        }
        Self {
            shared: Arc::new(IdleMonitorShared {
                machine: Mutex::new(machine),
                callbacks,
                idle_service,
            }),
            cmd_tx: None,
            thread: None,
        }
    }

    /// Starts a live [`IdleMonitor`] backed by `ext-idle-notify-v1` on a dedicated `runeshell-idle`
    /// thread. If Wayland or `ext_idle_notifier_v1` is unavailable, the monitor degrades cleanly
    /// without panicking.
    #[must_use]
    pub fn start(
        config: IdleMonitorConfig,
        idle_service: Option<IdleService>,
        callbacks: IdleMonitorCallbacks,
    ) -> Self {
        let mut machine = IdleStateMachine::new(config);
        if let Some(svc) = &idle_service {
            let snap = svc.snapshot();
            let _ = machine.set_inhibit_state(snap.stay_awake, snap.active_inhibitors);
        }
        let shared = Arc::new(IdleMonitorShared {
            machine: Mutex::new(machine),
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

    /// Returns `true` when idle timeouts are currently suppressed.
    #[must_use]
    pub fn is_inhibited(&self) -> bool {
        self.shared.sync_service_inhibit();
        self.shared
            .machine
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_inhibited()
    }

    /// Returns the current [`IdleMonitorStatus`] snapshot.
    #[must_use]
    pub fn status(&self) -> IdleMonitorStatus {
        self.shared.sync_service_inhibit();
        self.shared
            .machine
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .status()
    }

    /// Dynamically reconfigures timeouts and enabled state, recreating Wayland idle notifications
    /// when active.
    pub fn set_config(&self, config: IdleMonitorConfig) -> IdleMonitorStatus {
        let (action, rearm, status) = {
            let mut machine = self
                .shared
                .machine
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let (action, rearm) = machine.set_config(config);
            (action, rearm, machine.status())
        };
        if rearm && let Some(tx) = &self.cmd_tx {
            let _ = tx.send(IdleThreadCmd::Reconfigure(config));
        }
        self.shared.dispatch_action(action, Some(status.clone()));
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
        let (action, status) = {
            let mut machine = self
                .shared
                .machine
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let action = machine.set_inhibit_state(snap.stay_awake, snap.active_inhibitors);
            (action, machine.status())
        };
        self.shared.dispatch_action(action, Some(status.clone()));
        status
    }

    /// Updates external lock state (e.g. `set_locked(false)` when the lock screen unlocks).
    pub fn set_locked(&self, locked: bool) -> IdleMonitorStatus {
        let status = {
            let mut machine = self
                .shared
                .machine
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            machine.set_locked(locked);
            machine.status()
        };
        self.shared.dispatch_action(None, Some(status.clone()));
        status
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

fn run_wayland_idle_thread(
    initial_config: IdleMonitorConfig,
    shared: Arc<IdleMonitorShared>,
    mut cmd_rx: mpsc::UnboundedReceiver<IdleThreadCmd>,
) {
    let conn = match WaylandConnection::connect_to_env() {
        Ok(c) => c,
        Err(err) => {
            tracing::debug!(error = %err, "Wayland display unavailable; IdleMonitor staying passive");
            while let Some(cmd) = cmd_rx.blocking_recv() {
                if matches!(cmd, IdleThreadCmd::Shutdown) {
                    break;
                }
            }
            return;
        }
    };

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
                return;
            }
        };

        loop {
            if let Err(err) = queue.dispatch_pending(&mut state) {
                tracing::debug!(error = %err, "Wayland idle dispatch failed");
                break;
            }
            if let Err(err) = conn.flush() {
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
                                let res = wayland_stream.try_io(Interest::READABLE, || {
                                    match read_guard.read() {
                                        Ok(_) => Ok(()),
                                        Err(wayland_client::backend::WaylandError::Io(io_err)) => {
                                            Err(io_err)
                                        }
                                        Err(err) => Err(std::io::Error::other(err)),
                                    }
                                });
                                if let Err(err) = res
                                    && err.kind() != ErrorKind::WouldBlock
                                {
                                    tracing::debug!(error = %err, "Wayland idle read error");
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
            }
        }

        state.destroy_notifications();
        let _ = conn.flush();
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

        let full = IdleMonitorConfig::from_json(
            r#"{"enabled": false, "screensaver_secs": 0, "lock_secs": 120}"#,
        )
        .expect("parse full idle config");
        assert!(!full.enabled);
        assert_eq!(full.screensaver_secs, 0);
        assert_eq!(full.lock_secs, 120);

        let from_shell: IdleMonitorConfig = IdleConfig {
            screensaver: 150,
            lock: 300,
            extra: serde_json::Map::new(),
        }
        .into();
        assert_eq!(from_shell, IdleMonitorConfig::default());
    }

    #[test]
    fn suppresses_screensaver_and_lock_when_inhibited_or_disabled() {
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

        let dir = tempfile::tempdir().expect("tempdir");
        let svc = IdleService::with_flag_path(dir.path().join("stay-awake"));
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("rt");
        let monitor =
            IdleMonitor::offline(IdleMonitorConfig::default(), Some(svc.clone()), callbacks);

        // Stay-awake via attached IdleService suppresses screensaver and lock.
        let _ = rt
            .block_on(svc.set_inhibited(true))
            .expect("enable stay-awake");
        assert!(monitor.is_inhibited());
        monitor.handle_notification(IdleNotificationKind::Screensaver, true);
        monitor.handle_notification(IdleNotificationKind::Lock, true);
        assert_eq!(ss_start.load(Ordering::SeqCst), 0);
        assert_eq!(lock_count.load(Ordering::SeqCst), 0);

        let _ = rt
            .block_on(svc.set_inhibited(false))
            .expect("disable stay-awake");
        assert!(!monitor.is_inhibited());

        // App inhibitor via sync_inhibit_snapshot on standalone monitor also suppresses.
        let standalone = IdleMonitor::offline(
            IdleMonitorConfig::default(),
            None,
            IdleMonitorCallbacks::noop(),
        );
        standalone.sync_inhibit_snapshot(&IdleSnapshot {
            stay_awake: false,
            active_inhibitors: 1,
        });
        assert!(standalone.is_inhibited());
        standalone.handle_notification(IdleNotificationKind::Screensaver, true);
        assert!(!standalone.status().screensaver_active);

        // Disabling via set_enabled / toggle suppresses idle actions.
        let st = monitor.toggle();
        assert!(!st.enabled);
        assert!(st.inhibited);
        monitor.handle_notification(IdleNotificationKind::Screensaver, true);
        monitor.handle_notification(IdleNotificationKind::Lock, true);
        assert_eq!(ss_start.load(Ordering::SeqCst), 0);
        assert_eq!(lock_count.load(Ordering::SeqCst), 0);
        assert_eq!(ss_stop.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn transitions_screensaver_to_lock_and_emits_expected_status_json() {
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
        assert!(status.screensaver_active);
        assert!(!status.locked);

        // Verify exact JSON schema keys for `omarchy-shell idle status`.
        let json_val: serde_json::Value =
            serde_json::from_str(&status.to_json().expect("json")).expect("parse json");
        assert_eq!(json_val["enabled"], true);
        assert_eq!(json_val["inhibited"], false);
        assert_eq!(json_val["stay_awake"], false);
        assert_eq!(json_val["screensaver_secs"], 150);
        assert_eq!(json_val["lock_secs"], 300);
        assert_eq!(json_val["screensaver_active"], true);
        assert_eq!(json_val["locked"], false);

        // 2. Resuming before lock stops screensaver.
        monitor.handle_notification(IdleNotificationKind::Screensaver, false);
        assert_eq!(ss_stop.load(Ordering::SeqCst), 1);
        assert!(!monitor.status().screensaver_active);

        // 3. Screensaver -> Lock transition clears screensaver_active and sets locked.
        monitor.handle_notification(IdleNotificationKind::Screensaver, true);
        assert_eq!(ss_start.load(Ordering::SeqCst), 2);
        monitor.handle_notification(IdleNotificationKind::Lock, true);
        assert_eq!(lock_count.load(Ordering::SeqCst), 1);
        let locked_status = monitor.status();
        assert!(locked_status.locked);
        assert!(!locked_status.screensaver_active);

        // 4. Unlocking resets locked so future cycles can run again.
        let unlocked = monitor.set_locked(false);
        assert!(!unlocked.locked);

        // 5. Disabling while screensaver is active immediately stops screensaver.
        monitor.handle_notification(IdleNotificationKind::Screensaver, true);
        assert!(monitor.status().screensaver_active);
        let disabled = monitor.set_enabled(false);
        assert!(!disabled.enabled);
        assert!(!disabled.screensaver_active);
        assert_eq!(ss_stop.load(Ordering::SeqCst), 2);
    }
}
