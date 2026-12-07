//! Production [`HostBridge`] implementation ([`RealHostBridge`]) wiring `runeshell-luau`
//! extensions to [`ServiceHub`], [`ShellController`], async Tokio timers, `inotify` file
//! watchers, HTTP/process/socket I/O, IANA timezone/astronomy queries, serialized FIFO event
//! dispatch, and live extension hot-reload (`WI-23`).

use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::Utc;
use rune::OverlayInput;
use runeshell_ipc::Response;
use runeshell_luau::{
    ExtensionManager, ExtensionWatcher, HostBridge, HostError, HostResult, HttpRequest,
    HttpResponse, MAX_TIMER_MS, MAX_TIMERS_PER_EXT, MIN_WALL_CLOCK_MS, OverlayInputMode,
    ProcessRunOutput, ProcessRunRequest, ProcessSpawnRequest, ServiceDomain, TimerSpec, UiCommand,
    XdgPaths,
};
use runeshell_services::{
    HttpHostRequest, NotificationRecord, ProcessRunSpec, ProcessSpawnSpec, ServiceError,
    ServiceHub, ServiceSlice, ShellConfig, ShellSnapshot, SliceRevisions, TcpSocketManager,
    ThumbnailReady, UnixSocketManager, WatchGuard, WatchTarget,
    config::{resolve_shell_json_path, write_file_atomic},
    fs_watch::{DEFAULT_DEBOUNCE, spawn_debounced_watcher},
    io_host,
    thumbnails::DEFAULT_THUMBNAIL_MAX_PX,
    tz,
};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

use crate::host::ShellController;
use crate::omarchy_compat::{legacy_extension_alias, resolve_canonical_extension_id};
use crate::settings_host::EXTENSION_SETTINGS_EXTRA_KEY;
use crate::surface::ShellAction;

/// Surface ID of the fullscreen Luau HUD overlay managed by `shell.ui.set_overlay` /
/// `shell.ui.set_input_mode`.
pub const LUAU_HUD_SURFACE_ID: &str = "luau-hud";

/// Surface ID of the anchored Luau popup/panel surface managed by `shell.ui.*_panel` /
/// `shell.ui.*_popup`.
pub const LUAU_PANEL_SURFACE_ID: &str = "luau-panel";

/// Surface ID of the standalone fullscreen Luau modal surface managed by `shell.ui.*_modal`
/// and `shell open-modal|toggle-modal|close-modal` IPC.
pub const LUAU_MODAL_SURFACE_ID: &str = "luau-modal";

/// [`ServiceSlice`]s fanned out into `.luau` extensions via [`ExtensionManager::on_event`].
///
/// Explicitly excludes [`ServiceSlice::Clock`] because `.luau` extensions schedule their own
/// epoch-aligned `wall_clock` timers via `shell.timer.wall_clock`, keeping idle CPU near 0%.
pub const EXTENSION_EVENT_SLICES: &[ServiceSlice] = &[
    ServiceSlice::Hyprland,
    ServiceSlice::Theme,
    ServiceSlice::Notifications,
    ServiceSlice::Config,
    ServiceSlice::Geometry,
    ServiceSlice::Tray,
    ServiceSlice::Media,
    ServiceSlice::Network,
    ServiceSlice::Power,
    ServiceSlice::PipeWire,
    ServiceSlice::Idle,
    ServiceSlice::Fcitx5,
    ServiceSlice::Bluetooth,
    ServiceSlice::Clipboard,
    ServiceSlice::Polkit,
    ServiceSlice::Background,
];

type ControllerSlot = Arc<RwLock<Option<Weak<ShellController>>>>;
type ExtensionsSlot = Arc<RwLock<Option<Weak<Mutex<ExtensionManager>>>>>;

/// Ordered event envelope drained sequentially on a dedicated blocking worker thread so Luau
/// callbacks never lock [`ExtensionManager`] inside [`ServiceHub`] notification callbacks or on
/// Tokio's 2-thread async worker pool.
enum ExtensionDispatchMsg {
    Event { topic: String, payload: Value },
    ConfigSync { config: Box<ShellConfig> },
    Shutdown,
}

/// Handle keeping a standalone serialized extension event worker alive until stopped.
pub struct ExtensionEventGuard {
    tx: Mutex<Option<Sender<ExtensionDispatchMsg>>>,
    worker: Mutex<Option<thread::JoinHandle<()>>>,
}

impl ExtensionEventGuard {
    fn spawn(
        thread_name: &'static str,
        hub: ServiceHub,
        running: Arc<AtomicBool>,
        extensions: ExtensionsSlot,
        controller: ControllerSlot,
    ) -> (Sender<ExtensionDispatchMsg>, Self) {
        let (tx, rx) = mpsc::channel::<ExtensionDispatchMsg>();
        let worker_tx = tx.clone();

        let join_handle = thread::Builder::new()
            .name(thread_name.to_owned())
            .spawn(move || {
                while let Ok(msg) = rx.recv() {
                    if !running.load(Ordering::Acquire) {
                        break;
                    }
                    match msg {
                        ExtensionDispatchMsg::Shutdown => break,
                        ExtensionDispatchMsg::Event { topic, payload } => {
                            let Some(ext_arc) = upgrade_extensions(&extensions) else {
                                continue;
                            };
                            let notified = {
                                let mut mgr = ext_arc
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                                mgr.on_event(&topic, payload)
                            };
                            if !notified.is_empty()
                                && let Some(ctrl) = upgrade_controller(&controller)
                            {
                                let snap = hub.snapshot();
                                ctrl.sync_all_surfaces(&snap);
                            }
                        }
                        ExtensionDispatchMsg::ConfigSync { config } => {
                            let Some(ext_arc) = upgrade_extensions(&extensions) else {
                                continue;
                            };
                            {
                                let mut mgr = ext_arc
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                                let ext_ids: Vec<String> = mgr
                                    .list_extensions()
                                    .into_iter()
                                    .map(|summary| summary.id)
                                    .collect();
                                for id in ext_ids {
                                    let merged = read_merged_extension_config(&config, &id);
                                    let _ = mgr.on_config_changed(&id, Value::Object(merged));
                                }
                            }
                            if let Some(ctrl) = upgrade_controller(&controller) {
                                let snap = hub.snapshot();
                                ctrl.sync_all_surfaces(&snap);
                            }
                        }
                    }
                }
            })
            .ok();

        (
            worker_tx,
            Self {
                tx: Mutex::new(Some(tx)),
                worker: Mutex::new(join_handle),
            },
        )
    }

    /// Signals the serialized event worker to exit and joins it cleanly.
    pub fn stop(&self) {
        if let Some(tx) = self
            .tx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            let _ = tx.send(ExtensionDispatchMsg::Shutdown);
        }
        if let Some(handle) = self
            .worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            && handle.thread().id() != thread::current().id()
        {
            let _ = handle.join();
        }
    }
}

impl Drop for ExtensionEventGuard {
    fn drop(&mut self) {
        self.stop();
    }
}

struct OwnedTimer {
    ext_id: String,
    cancelled: Arc<AtomicBool>,
    handle: tokio::task::JoinHandle<()>,
}

/// Production [`HostBridge`] connecting `.luau` extensions to [`ServiceHub`] and late-bound
/// [`ShellController`] / [`ExtensionManager`] handles.
pub struct RealHostBridge {
    hub: ServiceHub,
    controller: ControllerSlot,
    extensions: ExtensionsSlot,
    event_tx: Sender<ExtensionDispatchMsg>,
    event_worker: ExtensionEventGuard,
    tcp_sockets: TcpSocketManager,
    unix_sockets: UnixSocketManager,
    timers: Arc<Mutex<HashMap<String, OwnedTimer>>>,
    fs_watches: Mutex<HashMap<String, WatchGuard>>,
    process_watchers: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    next_handle_id: AtomicU64,
    running: Arc<AtomicBool>,
    shell_json_path: Option<PathBuf>,
    xdg_override: Option<XdgPaths>,
    cache_dir_override: Option<PathBuf>,
    offline_io_sandbox: bool,
    offline_clipboard: Mutex<String>,
}

impl RealHostBridge {
    /// Creates a new [`RealHostBridge`] backed by `hub`.
    ///
    /// When `hub.is_offline()` is `true` (constructed via [`ServiceHub::with_explicit_paths`]),
    /// `offline_io_sandbox` is enabled by default so headless tests never hit external networks or
    /// fork host desktop commands; call [`Self::with_offline_io_sandbox`] to override.
    #[must_use]
    pub fn new(hub: ServiceHub) -> Self {
        let rt = hub.runtime_handle();
        let offline_io_sandbox = hub.is_offline();
        let running = Arc::new(AtomicBool::new(true));
        let controller: ControllerSlot = Arc::new(RwLock::new(None));
        let extensions: ExtensionsSlot = Arc::new(RwLock::new(None));
        let (event_tx, event_worker) = ExtensionEventGuard::spawn(
            "runeshell-ext-ev",
            hub.clone(),
            Arc::clone(&running),
            Arc::clone(&extensions),
            Arc::clone(&controller),
        );

        Self {
            hub,
            controller,
            extensions,
            event_tx,
            event_worker,
            tcp_sockets: TcpSocketManager::new(rt.clone()),
            unix_sockets: UnixSocketManager::new(rt),
            timers: Arc::new(Mutex::new(HashMap::new())),
            fs_watches: Mutex::new(HashMap::new()),
            process_watchers: Mutex::new(Vec::new()),
            next_handle_id: AtomicU64::new(1),
            running,
            shell_json_path: None,
            xdg_override: None,
            cache_dir_override: None,
            offline_io_sandbox,
            offline_clipboard: Mutex::new(String::new()),
        }
    }

    /// Overrides the `shell.json` path used when persisting unplaced `extensionSettings`.
    #[must_use]
    pub fn with_shell_json_path(mut self, path: PathBuf) -> Self {
        self.shell_json_path = Some(path);
        self
    }

    /// Overrides the [`XdgPaths`] returned by `shell.fs.xdg_paths()` (ideal for headless tests).
    #[must_use]
    pub fn with_xdg_paths(mut self, paths: XdgPaths) -> Self {
        self.xdg_override = Some(paths);
        self
    }

    /// Overrides the disk cache directory used by `shell.http.download_cached()`.
    #[must_use]
    pub fn with_cache_dir(mut self, dir: PathBuf) -> Self {
        self.cache_dir_override = Some(dir);
        self
    }

    /// Controls whether external HTTP, host process spawning, and Wayland clipboard commands are
    /// sandboxed in offline mode.
    #[must_use]
    pub const fn with_offline_io_sandbox(mut self, enabled: bool) -> Self {
        self.offline_io_sandbox = enabled;
        self
    }

    /// Late-binds the live [`ShellController`] once `ShellHost::run_daemon` constructs it.
    pub fn attach_controller(&self, controller: Weak<ShellController>) {
        *self
            .controller
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(controller);
    }

    /// Late-binds the shared [`ExtensionManager`] so timers, `fs_watch`, and line-streaming
    /// processes can deliver events into Luau extensions.
    pub fn attach_extensions(&self, extensions: Weak<Mutex<ExtensionManager>>) {
        *self
            .extensions
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(extensions);
    }

    /// Requests a redraw across mounted shell surfaces if a [`ShellController`] is attached.
    pub fn request_redraw(&self) {
        if let Some(ctrl) = self.controller() {
            let snap = self.hub.snapshot();
            ctrl.sync_all_surfaces(&snap);
        }
    }

    /// Enqueues a topic event onto the serialized FIFO extension worker without locking
    /// [`ExtensionManager`] on the caller's thread (safe from `ServiceHub` callbacks, Tokio async
    /// tasks, and UI callbacks).
    pub fn enqueue_event(&self, topic: impl Into<String>, payload: Value) {
        if self.running.load(Ordering::Acquire) {
            let _ = self.event_tx.send(ExtensionDispatchMsg::Event {
                topic: topic.into(),
                payload,
            });
        }
    }

    /// Enqueues an `on_config_changed` fan-out onto the serialized FIFO extension worker.
    pub fn enqueue_config_sync(&self, config: ShellConfig) {
        if self.running.load(Ordering::Acquire) {
            let _ = self.event_tx.send(ExtensionDispatchMsg::ConfigSync {
                config: Box::new(config),
            });
        }
    }

    /// Synchronously delivers a topic event to subscribed `.luau` extensions and wakes visible
    /// surfaces when at least one extension handled the event.
    pub fn emit_event(&self, topic: &str, payload: Value) -> Vec<String> {
        let Some(ext_mgr) = self.extensions() else {
            return Vec::new();
        };
        let notified = {
            let mut mgr = ext_mgr
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            mgr.on_event(topic, payload)
        };
        if !notified.is_empty() {
            self.request_redraw();
        }
        notified
    }

    /// Returns the count of currently scheduled background timers.
    #[must_use]
    pub fn active_timer_count(&self) -> usize {
        self.timers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    /// Returns the count of currently scheduled background timers owned by `ext_id`.
    #[must_use]
    pub fn active_timer_count_for(&self, ext_id: &str) -> usize {
        self.timers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .filter(|entry| entry.ext_id == ext_id)
            .count()
    }

    /// Returns the count of active filesystem watches registered by extensions.
    #[must_use]
    pub fn active_fs_watch_count(&self) -> usize {
        self.fs_watches
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    /// Cleanly cancels all active timers, drops filesystem watches, aborts streaming processes,
    /// stops the serialized event worker, and closes all open TCP and Unix socket handles.
    pub fn shutdown(&self) {
        self.running.store(false, Ordering::Release);
        for (_, owned) in self
            .timers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain()
        {
            owned.cancelled.store(true, Ordering::Release);
            owned.handle.abort();
        }
        self.fs_watches
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        for handle in self
            .process_watchers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain(..)
        {
            handle.abort();
        }
        self.event_worker.stop();
        self.tcp_sockets.close_all();
        self.unix_sockets.close_all();
    }

    fn controller(&self) -> Option<Arc<ShellController>> {
        upgrade_controller(&self.controller)
    }

    fn extensions(&self) -> Option<Arc<Mutex<ExtensionManager>>> {
        upgrade_extensions(&self.extensions)
    }

    fn resolved_shell_json_path(&self) -> PathBuf {
        self.shell_json_path
            .clone()
            .unwrap_or_else(resolve_shell_json_path)
    }

    fn resolved_cache_dir(&self) -> PathBuf {
        if let Some(dir) = &self.cache_dir_override {
            return dir.clone();
        }
        if let Some(xdg) = &self.xdg_override
            && !xdg.cache_home.is_empty()
        {
            return PathBuf::from(&xdg.cache_home).join("runeshell/http");
        }
        let base = env::var_os("XDG_CACHE_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                env::var_os("HOME")
                    .filter(|v| !v.is_empty())
                    .map(|h| PathBuf::from(h).join(".cache"))
            })
            .unwrap_or_else(|| PathBuf::from("/tmp"));
        base.join("runeshell/http")
    }

    fn next_id(&self, prefix: &str, ext_id: &str) -> String {
        let seq = self.next_handle_id.fetch_add(1, Ordering::Relaxed);
        format!("{prefix}-{ext_id}-{seq}")
    }

    fn block_on<F, T>(&self, fut: F) -> HostResult<T>
    where
        F: Future<Output = T> + Send,
        T: Send,
    {
        let handle = self.hub.runtime_handle();
        if tokio::runtime::Handle::try_current().is_ok() {
            thread::scope(|s| s.spawn(move || handle.block_on(fut)).join())
                .map_err(|_| HostError::OperationFailed("async host worker panicked".to_owned()))
        } else {
            Ok(handle.block_on(fut))
        }
    }

    fn is_extensions_locked(&self) -> bool {
        self.extensions().is_some_and(|ext| ext.try_lock().is_err())
    }

    fn dispatch_launcher_service(&self, method: &str, params: &Value) -> HostResult<Value> {
        if let Some(ctrl) = self.controller() {
            // Mutual-exclusion launcher/settings transitions call `close_active_modal`, which
            // acquires `ExtensionManager`'s mutex. Offload when already inside a Luau turn.
            if matches!(method, "toggle" | "summon" | "show" | "settings")
                && self.is_extensions_locked()
            {
                let method_owned = method.to_owned();
                let params_owned = params.clone();
                self.hub
                    .spawn_blocking(move || match method_owned.as_str() {
                        "toggle" => {
                            let route = param_str(&params_owned, 0, "route")
                                .unwrap_or_else(|| "root".to_owned());
                            let _ = ctrl.toggle_launcher_route(&route);
                        }
                        "summon" | "show" => {
                            let route = param_str(&params_owned, 0, "route")
                                .unwrap_or_else(|| "root".to_owned());
                            let _ = ctrl.show_launcher_route(&route);
                        }
                        "settings" => {
                            let page = param_str(&params_owned, 0, "page");
                            ctrl.open_unified_settings(page.as_deref());
                        }
                        _ => {}
                    });
                return Ok(json!({ "queued": true }));
            }

            return match method {
                "is_visible" => Ok(Value::Bool(ctrl.is_launcher_visible())),
                "toggle" => {
                    let route = param_str(params, 0, "route").unwrap_or_else(|| "root".to_owned());
                    let now_visible = ctrl.toggle_launcher_route(&route).unwrap_or(false);
                    Ok(Value::Bool(now_visible))
                }
                "summon" | "show" => {
                    let route = param_str(params, 0, "route").unwrap_or_else(|| "root".to_owned());
                    let shown = ctrl.show_launcher_route(&route);
                    Ok(Value::Bool(shown))
                }
                "close" | "hide" => {
                    let closed = if let Some(launcher) = ctrl.launcher_handle() {
                        let was = launcher.hide();
                        let snap = self.hub.snapshot();
                        ctrl.sync_all_surfaces(&snap);
                        was
                    } else {
                        false
                    };
                    Ok(Value::Bool(closed))
                }
                "settings" => {
                    let page = param_str(params, 0, "page");
                    ctrl.open_unified_settings(page.as_deref());
                    Ok(Value::Bool(true))
                }
                other => Err(HostError::Unsupported(format!("launcher.{other}"))),
            };
        }

        // Before ShellController attaches (e.g. during early extension init()), answer read-only
        // queries safely without failing extension load.
        match method {
            "is_visible" => Ok(Value::Bool(false)),
            "close" | "hide" => Ok(Value::Bool(false)),
            _ => self
                .hub
                .query_domain("launcher", method, params.clone())
                .map_err(map_service_err),
        }
    }

    fn dispatch_theme_service(&self, method: &str, params: &Value) -> HostResult<Value> {
        if method == "prefetch_thumbnails" {
            let (paths, max_px) = parse_prefetch_thumbnails_params(params);
            let event_tx = self.event_tx.clone();
            let running = Arc::clone(&self.running);
            let ctrl_slot = Arc::clone(&self.controller);
            let hub = self.hub.clone();
            self.hub
                .thumbnail_manager()
                .prefetch(paths, max_px, move |ready: ThumbnailReady| {
                    if !running.load(Ordering::Acquire) {
                        return;
                    }
                    let payload = serde_json::to_value(&ready).unwrap_or_else(|_| {
                        json!({
                            "source_path": ready.source_path,
                            "thumbnail_path": ready.thumbnail_path,
                            "width": ready.width,
                            "height": ready.height,
                        })
                    });
                    let _ = event_tx.send(ExtensionDispatchMsg::Event {
                        topic: "theme.thumbnail_ready".to_owned(),
                        payload,
                    });
                    if let Some(ctrl) = upgrade_controller(&ctrl_slot) {
                        let snap = hub.snapshot();
                        ctrl.sync_all_surfaces(&snap);
                    }
                });
            return Ok(Value::Bool(true));
        }

        self.hub
            .query_domain("theme", method, params.clone())
            .map_err(map_service_err)
    }

    fn dispatch_lock_service(&self, method: &str) -> HostResult<Value> {
        if let Some(ctrl) = self.controller() {
            let locker = ctrl.session_locker();
            return match method {
                "lock" => {
                    let reply = locker.lock();
                    if matches!(
                        reply,
                        crate::session_lock::LockRequestReply::Started
                            | crate::session_lock::LockRequestReply::AlreadyLocked
                    ) {
                        let _ = self.hub.set_idle_monitor_locked(true);
                    }
                    Ok(Value::String(reply.as_ipc_str().to_owned()))
                }
                "status" => serde_json::to_value(locker.status())
                    .map_err(|e| HostError::OperationFailed(e.to_string())),
                "is_locked" => Ok(Value::Bool(locker.status().locked)),
                "wake" => Ok(Value::String(locker.wake().to_owned())),
                other => Err(HostError::Unsupported(format!("lock.{other}"))),
            };
        }

        match method {
            "status" => Ok(json!({
                "locked": false,
                "secure": false,
                "requested": false,
                "authenticating": false,
                "error": null,
                "surfaces": [],
                "sessionLocked": false,
                "passwordPam": false,
                "failedAttempts": 0,
                "lastEvent": "unattached",
            })),
            "is_locked" => Ok(Value::Bool(false)),
            "wake" => Ok(Value::String("unlocked".to_owned())),
            "lock" => Ok(Value::String("failed".to_owned())),
            other => Err(HostError::Unsupported(format!("lock.{other}"))),
        }
    }

    fn dispatch_modal_action(&self, action: ShellAction) -> HostResult<Value> {
        let Some(ctrl) = self.controller() else {
            return Ok(json!({ "open": false, "attached": false }));
        };

        // Avoid re-entrant deadlock when a Luau modal invokes `shell.ui.{open,toggle,close}_modal`
        // from inside `on_key` / `on_action` / `on_open` while `ExtensionManager`'s mutex is held
        // on the current thread.
        if self.is_extensions_locked() {
            self.hub.spawn_blocking(move || {
                ctrl.dispatch_shell_action(action);
            });
            return Ok(json!({ "queued": true }));
        }

        match action {
            ShellAction::OpenModal {
                modal_id,
                args,
                monitor,
            } => {
                let opened = ctrl
                    .open_modal(&modal_id, args, monitor.as_deref())
                    .map_err(HostError::OperationFailed)?;
                Ok(json!({ "open": opened }))
            }
            ShellAction::ToggleModal {
                modal_id,
                args,
                monitor,
            } => {
                let opened = ctrl
                    .toggle_modal(&modal_id, args, monitor.as_deref())
                    .map_err(HostError::OperationFailed)?;
                Ok(json!({ "open": opened }))
            }
            ShellAction::CloseModal { modal_id, reason } => {
                let closed = ctrl
                    .close_active_modal(modal_id.as_deref(), reason.as_deref().unwrap_or("ipc"));
                Ok(json!({ "open": false, "closed": closed }))
            }
            other => {
                ctrl.dispatch_shell_action(other);
                Ok(json!({ "ok": true }))
            }
        }
    }
}

impl Drop for RealHostBridge {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl HostBridge for RealHostBridge {
    fn config_get(&self, ext_id: &str) -> HostResult<Value> {
        let cfg = self.hub.snapshot().config;
        Ok(Value::Object(read_merged_extension_config(&cfg, ext_id)))
    }

    fn config_update_self(&self, ext_id: &str, patch: Value) -> HostResult<Value> {
        let patch_map = match patch {
            Value::Object(map) => map,
            other => {
                return Err(HostError::InvalidArgument(format!(
                    "config_update_self expects a JSON object patch, got {other}"
                )));
            }
        };

        let mut updated_inline = self
            .hub
            .update_widget_config(ext_id, &patch_map)
            .map_err(map_service_err)?;
        if !updated_inline {
            let canonical = resolve_canonical_extension_id(ext_id);
            if canonical.as_ref() != ext_id {
                updated_inline = self
                    .hub
                    .update_widget_config(canonical.as_ref(), &patch_map)
                    .map_err(map_service_err)?;
            }
            if !updated_inline
                && let Some(legacy) = legacy_extension_alias(canonical.as_ref())
                && legacy != ext_id
            {
                updated_inline = self
                    .hub
                    .update_widget_config(legacy, &patch_map)
                    .map_err(map_service_err)?;
            }
        }

        let result_map = if updated_inline {
            let cfg = self.hub.snapshot().config;
            read_merged_extension_config(&cfg, ext_id)
        } else {
            let mut next = self.hub.snapshot().config;
            let merged = apply_extra_extension_patch(&mut next, ext_id, &patch_map);
            let target = self.resolved_shell_json_path();
            next.save_atomic(&target).map_err(map_service_err)?;
            self.hub.reload_config();
            merged
        };

        self.request_redraw();
        Ok(Value::Object(result_map))
    }

    fn theme_tokens(&self) -> HostResult<Value> {
        let snap = self.hub.snapshot();
        Ok(theme_tokens_from_snapshot(&snap))
    }

    fn ui_command(&self, ext_id: &str, command: UiCommand) -> HostResult<Value> {
        match command {
            UiCommand::TogglePanel { panel_id, monitor } => {
                let Some(ctrl) = self.controller() else {
                    return Ok(json!({ "open": false, "attached": false }));
                };
                if self.is_extensions_locked() {
                    let ext = ext_id.to_owned();
                    self.hub.spawn_blocking(move || {
                        let _ = ctrl.toggle_luau_popout(
                            &ext,
                            panel_id.as_deref(),
                            false,
                            monitor.as_deref(),
                        );
                    });
                    return Ok(json!({ "queued": true }));
                }
                let open =
                    ctrl.toggle_luau_popout(ext_id, panel_id.as_deref(), false, monitor.as_deref());
                Ok(json!({ "open": open }))
            }
            UiCommand::OpenPanel { panel_id, monitor } => {
                let Some(ctrl) = self.controller() else {
                    return Ok(json!({ "open": false, "attached": false }));
                };
                if self.is_extensions_locked() {
                    let ext = ext_id.to_owned();
                    self.hub.spawn_blocking(move || {
                        ctrl.open_luau_popout(&ext, panel_id.as_deref(), false, monitor.as_deref());
                    });
                    return Ok(json!({ "queued": true }));
                }
                ctrl.open_luau_popout(ext_id, panel_id.as_deref(), false, monitor.as_deref());
                Ok(json!({ "open": true }))
            }
            UiCommand::ClosePanel { .. } => {
                if let Some(ctrl) = self.controller() {
                    ctrl.close_luau_popout(Some(ext_id));
                }
                Ok(json!({ "open": false }))
            }
            UiCommand::TogglePopup { popup_id, monitor } => {
                let Some(ctrl) = self.controller() else {
                    return Ok(json!({ "open": false, "attached": false }));
                };
                if self.is_extensions_locked() {
                    let ext = ext_id.to_owned();
                    self.hub.spawn_blocking(move || {
                        let _ = ctrl.toggle_luau_popout(
                            &ext,
                            popup_id.as_deref(),
                            true,
                            monitor.as_deref(),
                        );
                    });
                    return Ok(json!({ "queued": true }));
                }
                let open =
                    ctrl.toggle_luau_popout(ext_id, popup_id.as_deref(), true, monitor.as_deref());
                Ok(json!({ "open": open }))
            }
            UiCommand::OpenPopup { popup_id, monitor } => {
                let Some(ctrl) = self.controller() else {
                    return Ok(json!({ "open": false, "attached": false }));
                };
                if self.is_extensions_locked() {
                    let ext = ext_id.to_owned();
                    self.hub.spawn_blocking(move || {
                        ctrl.open_luau_popout(&ext, popup_id.as_deref(), true, monitor.as_deref());
                    });
                    return Ok(json!({ "queued": true }));
                }
                ctrl.open_luau_popout(ext_id, popup_id.as_deref(), true, monitor.as_deref());
                Ok(json!({ "open": true }))
            }
            UiCommand::ClosePopup { .. } => {
                if let Some(ctrl) = self.controller() {
                    ctrl.close_luau_popout(Some(ext_id));
                }
                Ok(json!({ "open": false }))
            }
            UiCommand::OpenModal {
                modal_id,
                args,
                monitor,
            } => self.dispatch_modal_action(ShellAction::OpenModal {
                modal_id,
                args,
                monitor,
            }),
            UiCommand::ToggleModal {
                modal_id,
                args,
                monitor,
            } => self.dispatch_modal_action(ShellAction::ToggleModal {
                modal_id,
                args,
                monitor,
            }),
            UiCommand::CloseModal { modal_id, reason } => {
                self.dispatch_modal_action(ShellAction::CloseModal { modal_id, reason })
            }
            UiCommand::SetOverlay { visible, .. } => {
                if let Some(ctrl) = self.controller() {
                    let _ = ctrl.set_surface_visible(LUAU_HUD_SURFACE_ID, visible);
                }
                Ok(json!({ "visible": visible }))
            }
            UiCommand::SetInputMode { mode } => {
                let overlay_input = match mode {
                    OverlayInputMode::None => OverlayInput::None,
                    OverlayInputMode::Regions => OverlayInput::Regions,
                    OverlayInputMode::All => OverlayInput::All,
                };
                if let Some(ctrl) = self.controller() {
                    let _ = ctrl.set_surface_input(LUAU_HUD_SURFACE_ID, overlay_input);
                }
                Ok(json!({ "mode": mode }))
            }
            UiCommand::ClipboardCopy { text } => {
                if let Some(entry) = self
                    .hub
                    .clipboard()
                    .list()
                    .into_iter()
                    .find(|e| e.id == text)
                {
                    if self.offline_io_sandbox {
                        let stored = entry.text.or(entry.path).unwrap_or(text);
                        *self
                            .offline_clipboard
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner) = stored;
                        return Ok(Value::Bool(true));
                    }
                    self.hub
                        .clipboard()
                        .copy_entry(&entry.id)
                        .map_err(map_service_err)?;
                    return Ok(Value::Bool(true));
                }
                if self.offline_io_sandbox {
                    *self
                        .offline_clipboard
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = text;
                    return Ok(Value::Bool(true));
                }
                self.block_on(io_host::clipboard_copy(&text))?
                    .map_err(map_service_err)?;
                Ok(Value::Bool(true))
            }
            UiCommand::ClipboardRead => {
                if self.offline_io_sandbox {
                    let text = self
                        .offline_clipboard
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .clone();
                    return Ok(Value::String(text));
                }
                let text = self
                    .block_on(io_host::clipboard_read())?
                    .map_err(map_service_err)?;
                Ok(Value::String(text))
            }
            UiCommand::ShowTooltip { text } => {
                if let Some(ctrl) = self.controller() {
                    ctrl.show_extension_tooltip(ext_id, text);
                }
                Ok(Value::Bool(true))
            }
            UiCommand::HideTooltip => {
                if let Some(ctrl) = self.controller() {
                    ctrl.hide_extension_tooltip(Some(ext_id));
                }
                Ok(Value::Bool(true))
            }
            UiCommand::Custom { name, payload } if name == "open_settings" => {
                let page = payload
                    .as_str()
                    .or_else(|| payload.get("page").and_then(Value::as_str))
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                if let Some(ctrl) = self.controller() {
                    if self.is_extensions_locked() {
                        let page_owned = page.clone();
                        self.hub.spawn_blocking(move || {
                            ctrl.open_unified_settings(page_owned.as_deref());
                        });
                        return Ok(json!({ "ok": true, "queued": true, "page": page }));
                    }
                    ctrl.open_unified_settings(page.as_deref());
                    return Ok(json!({ "ok": true, "page": page }));
                }
                Ok(json!({ "ok": true, "attached": false, "page": page }))
            }
            UiCommand::Custom { name, payload } => {
                tracing::debug!(
                    extension = %ext_id,
                    command = %name,
                    %payload,
                    "received custom UI command from Luau extension"
                );
                Ok(json!({ "ok": true, "name": name }))
            }
        }
    }

    fn ipc_register(&self, ext_id: &str, target: &str) -> HostResult<()> {
        tracing::debug!(extension = %ext_id, target = %target, "registered Luau IPC target");
        Ok(())
    }

    fn ipc_call(
        &self,
        _ext_id: &str,
        target: &str,
        action: &str,
        args: Vec<Value>,
    ) -> HostResult<Value> {
        let str_args: Vec<String> = args
            .iter()
            .map(|v| match v {
                Value::String(s) => s.clone(),
                Value::Null => String::new(),
                other => other.to_string(),
            })
            .collect();

        if let Some(ctrl) = self.controller() {
            // Core Rust targets can invoke modal/launcher mutual exclusion (which acquires
            // `ExtensionManager`'s mutex). Offload when already inside a Luau turn to avoid
            // same-thread re-entrant deadlocks; otherwise dispatch synchronously.
            if matches!(
                target,
                "shell" | "launcher" | "omarchy.bar" | "settings" | "notifications"
            ) {
                if self.is_extensions_locked() {
                    let target_owned = target.to_owned();
                    let action_owned = action.to_owned();
                    self.hub.spawn_blocking(move || {
                        if let Response::Err { message } =
                            ctrl.dispatch_target(&target_owned, &action_owned, &str_args)
                        {
                            tracing::debug!(
                                target = %target_owned,
                                action = %action_owned,
                                error = %message,
                                "queued core IPC call failed"
                            );
                        }
                    });
                    return Ok(json!({ "queued": true }));
                }
                return match ctrl.dispatch_target(target, action, &str_args) {
                    Response::Ok { message, data } => {
                        Ok(data.unwrap_or_else(|| json!({ "ok": true, "message": message })))
                    }
                    Response::Err { message } => Err(HostError::OperationFailed(message)),
                };
            }

            // Mounted Rust component surfaces round-trip through Rune's UI thread via
            // `surface.handle.update` + `recv_timeout`; offload onto the blocking pool so calling
            // from a Luau `on_action` on the Rune UI thread can never deadlock.
            if ctrl.has_component_surface(target) || target == "status-bar" {
                let target_owned = target.to_owned();
                let action_owned = action.to_owned();
                self.hub.spawn_blocking(move || {
                    if let Response::Err { message } =
                        ctrl.dispatch_target(&target_owned, &action_owned, &str_args)
                    {
                        tracing::debug!(
                            target = %target_owned,
                            action = %action_owned,
                            error = %message,
                            "queued component IPC call failed"
                        );
                    }
                });
                return Ok(json!({ "queued": true }));
            }
        }

        // Route extension-to-extension IPC without deadlocking if `ExtensionManager` is already
        // locked by the current Luau turn.
        if let Some(ext_mgr) = self.extensions() {
            if let Ok(mut mgr) = ext_mgr.try_lock() {
                let res = mgr
                    .on_ipc(target, action, args)
                    .map_err(|e| HostError::OperationFailed(e.to_string()))?;
                drop(mgr);
                self.request_redraw();
                return Ok(res);
            }
            let target_owned = target.to_owned();
            let action_owned = action.to_owned();
            let ctrl_slot = Arc::clone(&self.controller);
            let hub = self.hub.clone();
            self.hub.spawn_blocking(move || {
                let res = {
                    let mut mgr = ext_mgr
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    mgr.on_ipc(&target_owned, &action_owned, args)
                };
                if let Err(err) = res {
                    tracing::debug!(
                        target = %target_owned,
                        action = %action_owned,
                        error = %err,
                        "deferred Luau IPC call failed"
                    );
                } else if let Some(ctrl) = upgrade_controller(&ctrl_slot) {
                    let snap = hub.snapshot();
                    ctrl.sync_all_surfaces(&snap);
                }
            });
            return Ok(json!({ "queued": true }));
        }

        Err(HostError::NotFound(format!(
            "unknown IPC target `{target}`"
        )))
    }

    fn timer_schedule(&self, ext_id: &str, spec: TimerSpec) -> HostResult<String> {
        let spec = spec.clamp_with_warn(ext_id);
        let mut timers = self
            .timers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let active_for_ext = timers
            .values()
            .filter(|entry| entry.ext_id == ext_id)
            .count();
        if active_for_ext >= MAX_TIMERS_PER_EXT {
            return Err(HostError::OperationFailed(format!(
                "extension `{ext_id}` exceeded maximum active timers ({MAX_TIMERS_PER_EXT})"
            )));
        }

        let timer_id = self.next_id("timer", ext_id);
        let id_for_task = timer_id.clone();
        let running = Arc::clone(&self.running);
        let cancelled = Arc::new(AtomicBool::new(false));
        let cancelled_for_task = Arc::clone(&cancelled);
        let timers_map = Arc::clone(&self.timers);
        let event_tx = self.event_tx.clone();

        let rt = self.hub.runtime_handle();
        let handle = match spec {
            TimerSpec::AfterMs { delay_ms, topic } => rt.spawn(async move {
                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                // Remove under the map lock BEFORE emitting so (a) a concurrent cancel wins
                // atomically and suppresses delivery, and (b) a callback re-arming at the
                // per-extension cap never collides with its own completed one-shot slot.
                let removed = timers_map
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&id_for_task);
                if removed.is_some()
                    && !cancelled_for_task.load(Ordering::Acquire)
                    && running.load(Ordering::Acquire)
                {
                    let _ = event_tx.send(ExtensionDispatchMsg::Event {
                        topic,
                        payload: json!({ "timer_id": id_for_task, "kind": "after_ms" }),
                    });
                }
            }),
            TimerSpec::EveryMs { interval_ms, topic } => rt.spawn(async move {
                let step = Duration::from_millis(interval_ms);
                while running.load(Ordering::Acquire) && !cancelled_for_task.load(Ordering::Acquire)
                {
                    tokio::time::sleep(step).await;
                    if !running.load(Ordering::Acquire)
                        || cancelled_for_task.load(Ordering::Acquire)
                    {
                        break;
                    }
                    let _ = event_tx.send(ExtensionDispatchMsg::Event {
                        topic: topic.clone(),
                        payload: json!({ "timer_id": id_for_task, "kind": "every_ms" }),
                    });
                }
            }),
            TimerSpec::WallClock { step_ms, topic } => rt.spawn(async move {
                while running.load(Ordering::Acquire) && !cancelled_for_task.load(Ordering::Acquire)
                {
                    tokio::time::sleep(duration_until_next_wall_clock(step_ms)).await;
                    if !running.load(Ordering::Acquire)
                        || cancelled_for_task.load(Ordering::Acquire)
                    {
                        break;
                    }
                    let unix_ms = current_unix_ms();
                    let _ = event_tx.send(ExtensionDispatchMsg::Event {
                        topic: topic.clone(),
                        payload: json!({
                            "timer_id": id_for_task,
                            "kind": "wall_clock",
                            "unix_ms": unix_ms,
                        }),
                    });
                }
            }),
        };

        timers.insert(
            timer_id.clone(),
            OwnedTimer {
                ext_id: ext_id.to_owned(),
                cancelled,
                handle,
            },
        );
        Ok(timer_id)
    }

    fn timer_cancel(&self, ext_id: &str, timer_id: &str) -> HostResult<bool> {
        let mut timers = self
            .timers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match timers.get(timer_id) {
            Some(entry) if entry.ext_id == ext_id => {
                if let Some(owned) = timers.remove(timer_id) {
                    owned.cancelled.store(true, Ordering::Release);
                    owned.handle.abort();
                    return Ok(true);
                }
                Ok(false)
            }
            Some(entry) => {
                tracing::warn!(
                    caller = %ext_id,
                    owner = %entry.ext_id,
                    timer_id = %timer_id,
                    "blocked cross-extension shell.timer.cancel attempt"
                );
                Ok(false)
            }
            None => Ok(false),
        }
    }

    fn timer_cancel_all(&self, ext_id: &str) -> HostResult<usize> {
        let mut timers = self
            .timers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let to_remove: Vec<String> = timers
            .iter()
            .filter(|(_, entry)| entry.ext_id == ext_id)
            .map(|(id, _)| id.clone())
            .collect();
        let mut cancelled = 0;
        for id in to_remove {
            if let Some(owned) = timers.remove(&id) {
                owned.cancelled.store(true, Ordering::Release);
                owned.handle.abort();
                cancelled += 1;
            }
        }
        Ok(cancelled)
    }

    fn fs_read(&self, _ext_id: &str, path: &str) -> HostResult<String> {
        fs::read_to_string(path).map_err(|err| map_io_err(path, err))
    }

    fn fs_read_bytes(&self, _ext_id: &str, path: &str) -> HostResult<Vec<u8>> {
        fs::read(path).map_err(|err| map_io_err(path, err))
    }

    fn fs_write_atomic(&self, _ext_id: &str, path: &str, data: &[u8]) -> HostResult<()> {
        write_file_atomic(Path::new(path), data).map_err(map_service_err)
    }

    fn fs_exists(&self, _ext_id: &str, path: &str) -> HostResult<bool> {
        Ok(Path::new(path).exists())
    }

    fn fs_watch(&self, ext_id: &str, path: &str, topic: &str) -> HostResult<String> {
        let watch_id = self.next_id("watch", ext_id);
        let path_buf = PathBuf::from(path);
        let target = if path_buf.is_dir() {
            WatchTarget::dir(path_buf)
        } else {
            WatchTarget::file(path_buf)
        };
        let topic_owned = topic.to_owned();
        let path_owned = path.to_owned();
        let event_tx = self.event_tx.clone();
        let running = Arc::clone(&self.running);

        let guard = spawn_debounced_watcher(
            &self.hub.runtime_handle(),
            vec![target],
            DEFAULT_DEBOUNCE,
            Arc::clone(&self.running),
            move || {
                if running.load(Ordering::Acquire) {
                    let _ = event_tx.send(ExtensionDispatchMsg::Event {
                        topic: topic_owned.clone(),
                        payload: json!({ "path": path_owned }),
                    });
                }
            },
        )
        .map_err(map_service_err)?;

        self.fs_watches
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(watch_id.clone(), guard);
        Ok(watch_id)
    }

    fn xdg_paths(&self) -> HostResult<XdgPaths> {
        if let Some(paths) = &self.xdg_override {
            return Ok(paths.clone());
        }
        Ok(discover_xdg_paths())
    }

    fn process_run(
        &self,
        _ext_id: &str,
        request: ProcessRunRequest,
    ) -> HostResult<ProcessRunOutput> {
        if self.offline_io_sandbox {
            return Ok(ProcessRunOutput {
                exit_code: 127,
                stdout: String::new(),
                stderr: format!("offline sandbox: skipped `{}`", request.program),
                timed_out: false,
            });
        }
        let spec = ProcessRunSpec {
            program: request.program,
            args: request.args,
            stdin: request.stdin,
            timeout_ms: request.timeout_ms,
            cwd: request.cwd,
            env: request.env,
        };
        let out = self
            .block_on(io_host::process_run(spec))?
            .map_err(map_service_err)?;
        Ok(ProcessRunOutput {
            exit_code: out.exit_code,
            stdout: out.stdout,
            stderr: out.stderr,
            timed_out: out.timed_out,
        })
    }

    fn process_spawn(&self, _ext_id: &str, request: ProcessSpawnRequest) -> HostResult<u32> {
        if self.offline_io_sandbox {
            return Ok(0);
        }

        if let Some(topic) = request.line_topic {
            let running = Arc::clone(&self.running);
            let event_tx = self.event_tx.clone();

            let mut cmd = Command::new(&request.program);
            cmd.args(&request.args)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true);
            if let Some(cwd) = &request.cwd
                && !cwd.trim().is_empty()
            {
                cmd.current_dir(cwd);
            }
            if !request.env.is_empty() {
                cmd.envs(&request.env);
            }

            let rt = self.hub.runtime_handle();
            let mut child = {
                let _guard = rt.enter();
                cmd.spawn()
                    .map_err(|e| HostError::OperationFailed(format!("spawn failed: {e}")))?
            };
            let pid = child.id().unwrap_or(0);
            let stdout = child.stdout.take();

            let task = rt.spawn(async move {
                let _child_keepalive = child;
                let Some(stdout) = stdout else {
                    return;
                };
                let mut lines = BufReader::new(stdout).lines();
                while running.load(Ordering::Acquire) {
                    match lines.next_line().await {
                        Ok(Some(line)) => {
                            if event_tx
                                .send(ExtensionDispatchMsg::Event {
                                    topic: topic.clone(),
                                    payload: json!({ "line": line }),
                                })
                                .is_err()
                            {
                                break;
                            }
                        }
                        Ok(None) | Err(_) => break,
                    }
                }
            });

            self.process_watchers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(task);
            return Ok(pid);
        }

        let spec = ProcessSpawnSpec {
            program: request.program,
            args: request.args,
            cwd: request.cwd,
            env: request.env,
        };
        io_host::process_spawn_detached(&spec).map_err(map_service_err)
    }

    fn http_get(&self, _ext_id: &str, request: HttpRequest) -> HostResult<HttpResponse> {
        if self.offline_io_sandbox && !is_loopback_url(&request.url) {
            return Err(HostError::OperationFailed(
                "offline sandbox: external HTTP disabled".to_owned(),
            ));
        }
        let rt = self.hub.runtime_handle();
        let req = HttpHostRequest {
            url: request.url,
            headers: request.headers,
            timeout_ms: request.timeout_ms,
        };
        let resp = self
            .block_on(io_host::http_get(&rt, req))?
            .map_err(map_service_err)?;
        Ok(HttpResponse {
            status: resp.status,
            body: resp.body,
            headers: resp.headers,
        })
    }

    fn http_download_cached(&self, _ext_id: &str, url: &str, ttl_secs: u64) -> HostResult<String> {
        if self.offline_io_sandbox && !is_loopback_url(url) {
            return Err(HostError::OperationFailed(
                "offline sandbox: external HTTP download disabled".to_owned(),
            ));
        }
        let rt = self.hub.runtime_handle();
        let cache_dir = self.resolved_cache_dir();
        let path = self
            .block_on(io_host::http_download_cached(
                &rt, &cache_dir, url, ttl_secs,
            ))?
            .map_err(map_service_err)?;
        Ok(path.display().to_string())
    }

    fn socket_tcp_connect(
        &self,
        _ext_id: &str,
        host: &str,
        port: u16,
        nodelay: bool,
    ) -> HostResult<String> {
        if self.offline_io_sandbox && !is_loopback_host(host) {
            return Err(HostError::OperationFailed(
                "offline sandbox: external TCP disabled".to_owned(),
            ));
        }
        self.block_on(self.tcp_sockets.connect(host, port, nodelay))?
            .map_err(map_service_err)
    }

    fn socket_tcp_send_bytes(
        &self,
        _ext_id: &str,
        handle: &str,
        bytes: &[u8],
    ) -> HostResult<usize> {
        self.block_on(self.tcp_sockets.send_bytes(handle, bytes))?
            .map_err(map_service_err)
    }

    fn socket_tcp_recv_bytes(
        &self,
        _ext_id: &str,
        handle: &str,
        max_bytes: usize,
        timeout_ms: Option<u64>,
    ) -> HostResult<Vec<u8>> {
        self.block_on(self.tcp_sockets.recv_bytes(handle, max_bytes, timeout_ms))?
            .map_err(map_service_err)
    }

    fn socket_tcp_close(&self, _ext_id: &str, handle: &str) -> HostResult<()> {
        self.tcp_sockets.close(handle).map_err(map_service_err)
    }

    fn socket_unix_connect(&self, _ext_id: &str, path: &str) -> HostResult<String> {
        self.block_on(self.unix_sockets.connect(Path::new(path)))?
            .map_err(map_service_err)
    }

    fn socket_unix_send_bytes(
        &self,
        _ext_id: &str,
        handle: &str,
        bytes: &[u8],
    ) -> HostResult<usize> {
        self.block_on(self.unix_sockets.send_bytes(handle, bytes))?
            .map_err(map_service_err)
    }

    fn socket_unix_recv_bytes(
        &self,
        _ext_id: &str,
        handle: &str,
        max_bytes: usize,
        timeout_ms: Option<u64>,
    ) -> HostResult<Vec<u8>> {
        self.block_on(self.unix_sockets.recv_bytes(handle, max_bytes, timeout_ms))?
            .map_err(map_service_err)
    }

    fn socket_unix_close(&self, _ext_id: &str, handle: &str) -> HostResult<()> {
        self.unix_sockets.close(handle).map_err(map_service_err)
    }

    fn tz_query(&self, _ext_id: &str, action: &str, params: Value) -> HostResult<Value> {
        dispatch_tz_query(action, &params)
    }

    fn service_call(
        &self,
        _ext_id: &str,
        domain: ServiceDomain,
        method: &str,
        params: Value,
    ) -> HostResult<Value> {
        if domain == ServiceDomain::Launcher {
            return self.dispatch_launcher_service(method, &params);
        }
        if domain == ServiceDomain::Theme {
            return self.dispatch_theme_service(method, &params);
        }
        if domain == ServiceDomain::Lock {
            return self.dispatch_lock_service(method);
        }
        if domain == ServiceDomain::Clipboard && method == "copy" && self.offline_io_sandbox {
            let id = params
                .as_str()
                .or_else(|| params.get("id").and_then(Value::as_str))
                .or_else(|| {
                    params
                        .as_array()
                        .and_then(|arr| arr.first())
                        .and_then(Value::as_str)
                })
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    HostError::InvalidArgument("clipboard.copy requires entry id".to_owned())
                })?;
            let entry = self
                .hub
                .clipboard()
                .list()
                .into_iter()
                .find(|e| e.id == id)
                .ok_or_else(|| {
                    HostError::InvalidArgument(format!("clipboard entry `{id}` not found"))
                })?;
            let stored = entry
                .text
                .or(entry.path)
                .unwrap_or_else(|| entry.id.clone());
            *self
                .offline_clipboard
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = stored;
            return Ok(Value::Bool(true));
        }
        if domain == ServiceDomain::Background {
            let res = self
                .hub
                .query_domain("background", method, params)
                .map_err(map_service_err)?;
            if matches!(method, "set" | "set_instant" | "refresh" | "set_suspended")
                && let Some(ctrl) = self.controller()
            {
                ctrl.sync_background_layer(&self.hub.background().snapshot());
            }
            return Ok(res);
        }
        self.hub
            .query_domain(domain.as_str(), method, params)
            .map_err(map_service_err)
    }

    fn notifications_status(&self, _ext_id: &str) -> HostResult<Value> {
        let snap = self.hub.notifications().snapshot();
        Ok(json!({
            "owned_dbus": snap.dbus_owned,
            "dbus_owned": snap.dbus_owned,
            "owner_name": snap.owner_name,
            "dnd": snap.dnd,
            "fullscreen_quiet_active": snap.fullscreen_quiet_active,
            "active_count": snap.active_toasts.len(),
            "history_count": snap.history.len(),
            "unread_count": snap.unread_count,
            "muted_apps": snap.muted_apps,
        }))
    }

    fn notifications_list_active(&self, _ext_id: &str) -> HostResult<Value> {
        let snap = self.hub.notifications().snapshot();
        Ok(Value::Array(
            snap.active_toasts
                .iter()
                .map(|toast| notification_record_to_luau_json(&toast.record, true))
                .collect(),
        ))
    }

    fn notifications_list_history(&self, _ext_id: &str, limit: Option<usize>) -> HostResult<Value> {
        let snap = self.hub.notifications().snapshot();
        let active_ids: HashSet<u32> = snap.active_toasts.iter().map(|t| t.id()).collect();
        let cap = limit.unwrap_or(snap.history.len());
        Ok(Value::Array(
            snap.history
                .iter()
                .take(cap)
                .map(|rec| notification_record_to_luau_json(rec, active_ids.contains(&rec.id)))
                .collect(),
        ))
    }

    fn notifications_is_dnd(&self, _ext_id: &str) -> HostResult<bool> {
        Ok(self.hub.notifications().is_dnd())
    }

    fn notifications_set_dnd(&self, _ext_id: &str, enabled: bool) -> HostResult<bool> {
        Ok(self.hub.notifications().set_dnd(enabled))
    }

    fn notifications_toggle_dnd(&self, _ext_id: &str) -> HostResult<bool> {
        Ok(self.hub.notifications().toggle_dnd())
    }

    fn notifications_dismiss(&self, _ext_id: &str, id: Option<u32>) -> HostResult<bool> {
        let svc = self.hub.notifications();
        Ok(match id {
            Some(nid) => svc.dismiss(nid),
            None => svc.dismiss_newest().is_some(),
        })
    }

    fn notifications_dismiss_all(&self, _ext_id: &str) -> HostResult<usize> {
        Ok(self.hub.notifications().dismiss_all().len())
    }

    fn notifications_invoke(&self, _ext_id: &str, id: Option<u32>) -> HostResult<bool> {
        let Some(target) = self.hub.notifications().invoke(id, None) else {
            return Ok(false);
        };
        if let Some(ctrl) = self.controller()
            && ctrl.is_notification_keyboard_mode()
        {
            let _ = ctrl.set_notification_keyboard_mode(false);
        }
        self.hub.execute_invoke_target(&target);
        Ok(true)
    }

    fn notifications_invoke_action(&self, _ext_id: &str, id: u32, key: &str) -> HostResult<bool> {
        let Some(target) = self.hub.notifications().invoke_action(id, key, None) else {
            return Ok(false);
        };
        if let Some(ctrl) = self.controller()
            && ctrl.is_notification_keyboard_mode()
        {
            let _ = ctrl.set_notification_keyboard_mode(false);
        }
        self.hub.execute_invoke_target(&target);
        Ok(true)
    }

    fn notifications_mark_all_read(&self, _ext_id: &str) -> HostResult<()> {
        self.hub.notifications().mark_all_read();
        Ok(())
    }

    fn notifications_remove_history(&self, _ext_id: &str, id: u32) -> HostResult<bool> {
        Ok(self.hub.notifications().remove_history(id))
    }

    fn notifications_clear_history(&self, _ext_id: &str) -> HostResult<()> {
        self.hub.notifications().clear_history();
        Ok(())
    }

    fn notifications_set_app_muted(
        &self,
        _ext_id: &str,
        app_name: &str,
        muted: bool,
    ) -> HostResult<()> {
        if self.shell_json_path.is_some() {
            let changed = self.hub.notifications().set_app_muted(app_name, muted);
            if changed {
                let mut next = self.hub.snapshot().config;
                let mut notif = next.effective_notifications();
                notif.muted_apps = self.hub.notifications().snapshot().muted_apps;
                next.notifications = Some(notif);
                let target = self.resolved_shell_json_path();
                if let Err(err) = next.save_atomic(&target) {
                    tracing::warn!(
                        path = %target.display(),
                        error = %err,
                        "failed to persist muted notification apps to shell.json"
                    );
                } else {
                    self.hub.reload_config();
                }
            }
        } else if let Err(err) = self.hub.set_notification_app_muted(app_name, muted) {
            tracing::warn!(
                app = %app_name,
                error = %err,
                "failed to persist muted notification apps to shell.json"
            );
        }
        Ok(())
    }

    fn notifications_send_test(&self, _ext_id: &str) -> HostResult<u32> {
        Ok(self.hub.notifications().send_test())
    }
}

fn notification_record_to_luau_json(rec: &NotificationRecord, is_active: bool) -> Value {
    let mut val = serde_json::to_value(rec).unwrap_or_else(|_| json!({}));
    if let Some(obj) = val.as_object_mut() {
        obj.insert("is_active".to_owned(), Value::Bool(is_active));
        if let Some(glyph) = rec.overlay.omarchy_glyph.as_ref() {
            obj.insert("omarchy_glyph".to_owned(), Value::String(glyph.clone()));
        }
    }
    val
}

// ============================================================================
// Live ServiceHub Slice Fan-Out & ExtensionWatcher Hot-Reload Helpers
// ============================================================================

/// Subscribes [`ServiceHub`] domain slice updates directly into `bridge`'s serialized FIFO
/// extension worker without ever acquiring `ExtensionManager`'s mutex inside `ServiceHub`
/// notification callbacks (eliminating same-thread re-entrant deadlocks).
pub fn wire_service_events_to_bridge(hub: &ServiceHub, bridge: Arc<RealHostBridge>) {
    let last_slices: Arc<Mutex<Option<SliceRevisions>>> =
        Arc::new(Mutex::new(Some(hub.snapshot().slices)));
    let last_bg: Arc<Mutex<Option<PathBuf>>> =
        Arc::new(Mutex::new(hub.theme_catalog().current_background()));
    let last_catalog_rev = Arc::new(AtomicU64::new(hub.theme_catalog().catalog_revision()));

    {
        let bridge_cat = Arc::clone(&bridge);
        let rev_tracker = Arc::clone(&last_catalog_rev);
        let bg_tracker = Arc::clone(&last_bg);
        let catalog = hub.theme_catalog().clone();
        hub.theme_catalog().subscribe_changes(move |rev| {
            let prev = rev_tracker.swap(rev, Ordering::AcqRel);
            if prev != rev {
                bridge_cat.enqueue_event("theme.catalog_changed", json!({ "revision": rev }));
            }
            let current_bg = catalog.current_background();
            let bg_changed = {
                let mut guard = bg_tracker
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if *guard != current_bg {
                    *guard = current_bg.clone();
                    true
                } else {
                    false
                }
            };
            if bg_changed {
                bridge_cat.enqueue_event("background.changed", json!({ "background": current_bg }));
            }
        });
    }

    let catalog = hub.theme_catalog().clone();
    hub.subscribe_slices(EXTENSION_EVENT_SLICES, move |snap| {
        let changed = {
            let mut guard = last_slices
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let prev = guard.unwrap_or(snap.slices);
            *guard = Some(snap.slices);
            snap.slices.changed_slices(&prev)
        };
        if changed.is_empty() {
            return;
        }
        let (events, config_changed) = collect_slice_events(snap, &changed);
        for (topic, payload) in events {
            bridge.enqueue_event(topic, payload);
        }
        if changed.contains(&ServiceSlice::Theme) {
            let current_bg = catalog.current_background();
            let bg_changed = {
                let mut guard = last_bg
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if *guard != current_bg {
                    *guard = current_bg.clone();
                    true
                } else {
                    false
                }
            };
            if bg_changed {
                bridge.enqueue_event("background.changed", json!({ "background": current_bg }));
            }
            let rev = catalog.catalog_revision();
            if last_catalog_rev.swap(rev, Ordering::AcqRel) != rev {
                bridge.enqueue_event("theme.catalog_changed", json!({ "revision": rev }));
            }
        }
        if config_changed {
            bridge.enqueue_config_sync(snap.config.clone());
        }
    });
}

/// Subscribes `extensions` to reactive [`ServiceHub`] slice changes, fanning out domain events
/// asynchronously via an ordered FIFO blocking worker so `ServiceHub` callbacks never lock
/// `extensions` synchronously on the caller's thread.
#[must_use]
pub fn wire_service_events_to_extensions(
    hub: &ServiceHub,
    extensions: Arc<Mutex<ExtensionManager>>,
    controller: Weak<ShellController>,
) -> ExtensionEventGuard {
    let running = Arc::new(AtomicBool::new(true));
    let ext_slot: ExtensionsSlot = Arc::new(RwLock::new(Some(Arc::downgrade(&extensions))));
    let ctrl_slot: ControllerSlot = Arc::new(RwLock::new(Some(controller)));
    let (tx, guard) = ExtensionEventGuard::spawn(
        "runeshell-svc-ev",
        hub.clone(),
        running,
        ext_slot,
        ctrl_slot,
    );

    let last_slices: Arc<Mutex<Option<SliceRevisions>>> =
        Arc::new(Mutex::new(Some(hub.snapshot().slices)));
    let last_bg: Arc<Mutex<Option<PathBuf>>> =
        Arc::new(Mutex::new(hub.theme_catalog().current_background()));
    let last_catalog_rev = Arc::new(AtomicU64::new(hub.theme_catalog().catalog_revision()));

    {
        let tx_cat = tx.clone();
        let rev_tracker = Arc::clone(&last_catalog_rev);
        let bg_tracker = Arc::clone(&last_bg);
        let catalog = hub.theme_catalog().clone();
        hub.theme_catalog().subscribe_changes(move |rev| {
            let prev = rev_tracker.swap(rev, Ordering::AcqRel);
            if prev != rev {
                let _ = tx_cat.send(ExtensionDispatchMsg::Event {
                    topic: "theme.catalog_changed".to_owned(),
                    payload: json!({ "revision": rev }),
                });
            }
            let current_bg = catalog.current_background();
            let bg_changed = {
                let mut bg_guard = bg_tracker
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if *bg_guard != current_bg {
                    *bg_guard = current_bg.clone();
                    true
                } else {
                    false
                }
            };
            if bg_changed {
                let _ = tx_cat.send(ExtensionDispatchMsg::Event {
                    topic: "background.changed".to_owned(),
                    payload: json!({ "background": current_bg }),
                });
            }
        });
    }

    let catalog = hub.theme_catalog().clone();
    hub.subscribe_slices(EXTENSION_EVENT_SLICES, move |snap| {
        let changed = {
            let mut slice_guard = last_slices
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let prev = slice_guard.unwrap_or(snap.slices);
            *slice_guard = Some(snap.slices);
            snap.slices.changed_slices(&prev)
        };
        if changed.is_empty() {
            return;
        }
        let (events, config_changed) = collect_slice_events(snap, &changed);
        for (topic, payload) in events {
            let _ = tx.send(ExtensionDispatchMsg::Event {
                topic: topic.to_owned(),
                payload,
            });
        }
        if changed.contains(&ServiceSlice::Theme) {
            let current_bg = catalog.current_background();
            let bg_changed = {
                let mut bg_guard = last_bg
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if *bg_guard != current_bg {
                    *bg_guard = current_bg.clone();
                    true
                } else {
                    false
                }
            };
            if bg_changed {
                let _ = tx.send(ExtensionDispatchMsg::Event {
                    topic: "background.changed".to_owned(),
                    payload: json!({ "background": current_bg }),
                });
            }
            let rev = catalog.catalog_revision();
            if last_catalog_rev.swap(rev, Ordering::AcqRel) != rev {
                let _ = tx.send(ExtensionDispatchMsg::Event {
                    topic: "theme.catalog_changed".to_owned(),
                    payload: json!({ "revision": rev }),
                });
            }
        }
        if config_changed {
            let _ = tx.send(ExtensionDispatchMsg::ConfigSync {
                config: Box::new(snap.config.clone()),
            });
        }
    });

    guard
}

fn collect_slice_events(
    snap: &ShellSnapshot,
    changed: &[ServiceSlice],
) -> (Vec<(&'static str, Value)>, bool) {
    let mut events: Vec<(&'static str, Value)> = Vec::new();
    let mut config_changed = false;

    for &slice in changed {
        match slice {
            ServiceSlice::Theme => {
                events.push(("theme.changed", theme_tokens_from_snapshot(snap)));
            }
            ServiceSlice::Hyprland => {
                if let Ok(val) = serde_json::to_value(&snap.hyprland) {
                    events.push(("hyprland.changed", val));
                }
            }
            ServiceSlice::Geometry => {
                if let Ok(val) = serde_json::to_value(&snap.geometry) {
                    events.push(("hyprland.configreloaded", val));
                }
            }
            ServiceSlice::Notifications => {
                let n = &snap.notifications;
                let active_ids: HashSet<u32> = n.active_toasts.iter().map(|t| t.id()).collect();
                let active_val = Value::Array(
                    n.active_toasts
                        .iter()
                        .map(|toast| notification_record_to_luau_json(&toast.record, true))
                        .collect(),
                );
                let history_val = Value::Array(
                    n.history
                        .iter()
                        .map(|rec| {
                            notification_record_to_luau_json(rec, active_ids.contains(&rec.id))
                        })
                        .collect(),
                );
                events.push((
                    "notifications.changed",
                    json!({
                        "owned_dbus": n.dbus_owned,
                        "dbus_owned": n.dbus_owned,
                        "owner_name": n.owner_name,
                        "dnd": n.dnd,
                        "fullscreen_quiet_active": n.fullscreen_quiet_active,
                        "active_count": n.active_toasts.len(),
                        "history_count": n.history.len(),
                        "unread_count": n.unread_count,
                        "muted_apps": n.muted_apps,
                        "active": active_val,
                        "active_toasts": active_val,
                        "history": history_val,
                    }),
                ));
            }
            ServiceSlice::Tray => {
                events.push(("tray.changed", snap.tray.to_json()));
            }
            ServiceSlice::Media => {
                if let Ok(val) = serde_json::to_value(&snap.media) {
                    events.push(("mpris.changed", val));
                }
            }
            ServiceSlice::Network => {
                if let Ok(val) = serde_json::to_value(&snap.network) {
                    events.push(("network.changed", val));
                }
                if let Ok(conn) = serde_json::to_value(snap.network.connectivity) {
                    events.push(("network.connectivity", json!({ "connectivity": conn })));
                }
            }
            ServiceSlice::Power => {
                if let Ok(val) = serde_json::to_value(&snap.power) {
                    events.push(("upower.changed", val));
                }
                if let Ok(val) = serde_json::to_value(&snap.power.power_profiles) {
                    events.push(("power_profiles.changed", val));
                }
            }
            ServiceSlice::PipeWire => {
                if let Ok(val) = serde_json::to_value(&snap.pipewire) {
                    events.push(("pipewire.changed", val));
                }
            }
            ServiceSlice::Idle => {
                if let Ok(val) = serde_json::to_value(&snap.idle) {
                    events.push(("idle.changed", val));
                }
            }
            ServiceSlice::Fcitx5 => {
                if let Ok(val) = serde_json::to_value(&snap.fcitx5) {
                    events.push(("fcitx5.changed", val));
                }
            }
            ServiceSlice::Bluetooth => {
                if let Ok(val) = serde_json::to_value(&snap.bluetooth) {
                    events.push(("bluetooth.changed", val));
                }
            }
            ServiceSlice::Clipboard => {
                if let Ok(val) = serde_json::to_value(&snap.clipboard) {
                    events.push(("clipboard.changed", val));
                }
            }
            ServiceSlice::Polkit => {
                if let Ok(val) = serde_json::to_value(&snap.polkit) {
                    events.push(("polkit.changed", val));
                }
            }
            ServiceSlice::Background => {
                events.push((
                    "background.changed",
                    json!({
                        "current_path": snap.background.current_path,
                        "background": snap.background.current_path,
                        "suspended": snap.background.suspended,
                        "transition_active": snap.background.transition_active,
                        "generation": snap.background.generation,
                    }),
                ));
            }
            ServiceSlice::Config => {
                config_changed = true;
            }
            ServiceSlice::Clock | ServiceSlice::Launcher => {}
        }
    }

    (events, config_changed)
}

/// Handle keeping the background [`ExtensionWatcher`] hot-reload thread alive until stopped.
pub struct ExtensionHotReloadGuard {
    running: Arc<AtomicBool>,
    join_handle: Option<thread::JoinHandle<()>>,
}

impl ExtensionHotReloadGuard {
    /// Signals the hot-reload watcher thread to stop and waits briefly for clean exit.
    pub fn stop(&mut self) {
        self.running.store(false, Ordering::Release);
        if let Some(handle) = self.join_handle.take()
            && handle.thread().id() != thread::current().id()
        {
            let _ = handle.join();
        }
    }
}

impl Drop for ExtensionHotReloadGuard {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Starts a live `inotify` [`ExtensionWatcher`] across `extensions`'s bundled and user
/// directories, hot-reloading modified `.luau` scripts and `manifest.toml` files and syncing
/// mounted shell surfaces immediately.
#[must_use]
pub fn spawn_extension_hot_reload(
    hub: ServiceHub,
    extensions: Arc<Mutex<ExtensionManager>>,
    controller: Weak<ShellController>,
) -> Option<ExtensionHotReloadGuard> {
    let roots: Vec<PathBuf> = {
        let mgr = extensions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut out = Vec::new();
        if let Some(dir) = mgr.bundled_dir()
            && dir.is_dir()
        {
            out.push(dir.to_path_buf());
        }
        if let Some(dir) = mgr.user_dir()
            && dir.is_dir()
        {
            out.push(dir.to_path_buf());
        }
        out
    };

    if roots.is_empty() {
        return None;
    }

    let watcher = match ExtensionWatcher::new(roots) {
        Ok(w) => w,
        Err(err) => {
            tracing::warn!(error = %err, "failed to start Luau extension hot-reload watcher");
            return None;
        }
    };

    let running = Arc::new(AtomicBool::new(true));
    let running_flag = Arc::clone(&running);

    let join_handle = thread::Builder::new()
        .name("runeshell-ext-watch".to_owned())
        .spawn(move || {
            while running_flag.load(Ordering::Acquire) {
                let Some(first) = watcher.recv_timeout(Duration::from_millis(200)) else {
                    continue;
                };
                // Brief coalesce window for multi-write editor saves.
                thread::sleep(Duration::from_millis(20));
                if !running_flag.load(Ordering::Acquire) {
                    break;
                }

                let mut pending = vec![first];
                pending.extend(watcher.drain_events());

                let mut reloaded_any = false;
                let mut seen = HashSet::new();
                {
                    let mut mgr = extensions
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    for ev in pending {
                        let ext_id = ev
                            .extension_id
                            .or_else(|| mgr.extension_id_for_path(&ev.path));
                        let Some(id) = ext_id else {
                            continue;
                        };
                        if !seen.insert(id.clone()) {
                            continue;
                        }
                        match mgr.reload_extension(&id) {
                            Ok(()) => {
                                tracing::info!(extension = %id, "hot-reloaded Luau extension");
                                reloaded_any = true;
                            }
                            Err(err) => {
                                tracing::warn!(
                                    extension = %id,
                                    error = %err,
                                    "hot-reload failed for Luau extension"
                                );
                                reloaded_any = true;
                            }
                        }
                    }
                }

                if reloaded_any && let Some(ctrl) = controller.upgrade() {
                    let snap = hub.snapshot();
                    ctrl.sync_all_surfaces(&snap);
                }
            }
        })
        .ok()?;

    Some(ExtensionHotReloadGuard {
        running,
        join_handle: Some(join_handle),
    })
}

fn upgrade_controller(slot: &ControllerSlot) -> Option<Arc<ShellController>> {
    slot.read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        .and_then(Weak::upgrade)
}

fn upgrade_extensions(slot: &ExtensionsSlot) -> Option<Arc<Mutex<ExtensionManager>>> {
    slot.read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        .and_then(Weak::upgrade)
}

// ============================================================================
// Pure Conversion, Config, Theme & Timezone Helpers
// ============================================================================

/// Builds the JSON theme token map exposed to `.luau` extensions via `shell.theme.tokens()`.
#[must_use]
pub fn theme_tokens_from_snapshot(snap: &ShellSnapshot) -> Value {
    let c = &snap.theme.look.kit.c;
    let accent = color_rgb_hex(c.bg_accent);
    let bar_bg = color_rgb_hex(c.bg_base);
    let bar_fg = color_rgb_hex(c.text_strong);
    let bar_muted = color_rgb_hex(c.text_muted);
    let bar_border = color_rgb_hex(c.border_muted);
    let popup_bg = color_rgb_hex(c.layer_01);
    let popup_fg = color_rgb_hex(c.text_base);
    let popup_border = color_rgb_hex(c.border_base);
    let urgent = color_rgb_hex(c.danger.fg);
    let warning = color_rgb_hex(c.warning.fg);
    let success = color_rgb_hex(c.success.fg);

    json!({
        "id": snap.theme.id,
        "name": snap.theme.name,
        "is_light": snap.theme.is_light,
        "from_omarchy": snap.theme.from_omarchy,
        "accent": accent,
        "bar.bg": bar_bg,
        "bar.fg": bar_fg,
        "bar.muted": bar_muted,
        "bar.border": bar_border,
        "popup.bg": popup_bg,
        "popup.fg": popup_fg,
        "popup.border": popup_border,
        "urgent": urgent,
        "warning": warning,
        "success": success,
        "foreground": bar_fg,
        "background": bar_bg,
        "muted": bar_muted,
        "cornerRadius": snap.geometry.corner_radius,
        "gapsOut": snap.geometry.gaps_out,
        "reduceMotion": !snap.geometry.animations_enabled,
        "fontScale": snap.style.font_scale(),
        "baseSize": snap.style.font.base_size,
    })
}

/// Reads an extension's merged config from `shell.json` (`extensionSettings` fallback overlaid by
/// `bar.layout` inline widget settings).
#[must_use]
pub fn read_merged_extension_config(cfg: &ShellConfig, ext_id: &str) -> Map<String, Value> {
    let mut merged = Map::new();
    let canonical = resolve_canonical_extension_id(ext_id);
    let legacy_alias = legacy_extension_alias(canonical.as_ref());
    if let Some(legacy) = legacy_alias
        && let Some(extra_map) = cfg
            .extra
            .get(EXTENSION_SETTINGS_EXTRA_KEY)
            .and_then(Value::as_object)
            .and_then(|root| root.get(legacy))
            .and_then(Value::as_object)
    {
        for (k, v) in extra_map {
            merged.insert(k.clone(), v.clone());
        }
    }
    if let Some(extra_map) = cfg
        .extra
        .get(EXTENSION_SETTINGS_EXTRA_KEY)
        .and_then(Value::as_object)
        .and_then(|root| root.get(canonical.as_ref()))
        .and_then(Value::as_object)
    {
        for (k, v) in extra_map {
            merged.insert(k.clone(), v.clone());
        }
    }
    if let Some(legacy) = legacy_alias
        && let Some((_, entry)) = cfg.bar.layout.find_entry(legacy)
    {
        for (k, v) in &entry.settings {
            merged.insert(k.clone(), v.clone());
        }
    }
    if let Some((_, entry)) = cfg.bar.layout.find_entry(canonical.as_ref()) {
        for (k, v) in &entry.settings {
            merged.insert(k.clone(), v.clone());
        }
    }
    merged
}

fn apply_extra_extension_patch(
    cfg: &mut ShellConfig,
    ext_id: &str,
    patch: &Map<String, Value>,
) -> Map<String, Value> {
    let root = cfg
        .extra
        .entry(EXTENSION_SETTINGS_EXTRA_KEY.to_owned())
        .or_insert_with(|| Value::Object(Map::new()));
    if !root.is_object() {
        *root = Value::Object(Map::new());
    }
    let Some(root_map) = root.as_object_mut() else {
        return Map::new();
    };
    let entry = root_map
        .entry(ext_id.to_owned())
        .or_insert_with(|| Value::Object(Map::new()));
    if !entry.is_object() {
        *entry = Value::Object(Map::new());
    }
    let Some(entry_map) = entry.as_object_mut() else {
        return Map::new();
    };
    for (k, v) in patch {
        if k == "id" {
            continue;
        }
        if v.is_null() {
            entry_map.shift_remove(k);
        } else {
            entry_map.insert(k.clone(), v.clone());
        }
    }
    entry_map.clone()
}

/// Executes a `shell.tz` query against [`runeshell_services::tz`].
///
/// # Errors
/// Returns [`HostError`] when the action is unknown or required parameters are missing.
pub fn dispatch_tz_query(action: &str, params: &Value) -> HostResult<Value> {
    let now_unix = Utc::now().timestamp();
    match action.trim() {
        "local_zone" => Ok(Value::String(detect_local_iana_zone())),
        "list_zones" => {
            let zones: Vec<Value> = tz::list_zones()
                .into_iter()
                .map(|z| Value::String(z.to_owned()))
                .collect();
            Ok(Value::Array(zones))
        }
        "zone_info" | "offset" => {
            let zone = param_str(params, 0, "zone")
                .or_else(|| param_str(params, 0, "iana"))
                .ok_or_else(|| {
                    HostError::InvalidArgument("tz.zone_info requires zone".to_owned())
                })?;
            let unix_secs = param_i64(params, 1, "unix_secs").unwrap_or(now_unix);
            let info = tz::zone_info_at(&zone, unix_secs)
                .ok_or_else(|| HostError::NotFound(format!("unknown IANA timezone `{zone}`")))?;
            serde_json::to_value(info).map_err(|e| HostError::OperationFailed(e.to_string()))
        }
        "relative_offset" => {
            let target = param_str(params, 0, "target")
                .or_else(|| param_str(params, 0, "zone"))
                .ok_or_else(|| {
                    HostError::InvalidArgument("tz.relative_offset requires target".to_owned())
                })?;
            let reference =
                param_str(params, 1, "reference").unwrap_or_else(detect_local_iana_zone);
            let unix_secs = param_i64(params, 2, "unix_secs").unwrap_or(now_unix);
            let secs = tz::relative_offset_secs(&target, &reference, unix_secs)
                .ok_or_else(|| HostError::NotFound("unknown timezone".to_owned()))?;
            Ok(json!({ "offset_secs": secs }))
        }
        "format" => {
            let zone = param_str(params, 0, "zone")
                .or_else(|| param_str(params, 0, "iana"))
                .ok_or_else(|| HostError::InvalidArgument("tz.format requires zone".to_owned()))?;
            let unix_secs = param_i64(params, 1, "unix_secs").unwrap_or(now_unix);
            let fmt = param_str(params, 2, "fmt")
                .or_else(|| param_str(params, 2, "format"))
                .unwrap_or_else(|| "%Y-%m-%d %H:%M".to_owned());
            let formatted = tz::format_in_zone(&zone, unix_secs, &fmt).ok_or_else(|| {
                HostError::InvalidArgument("invalid zone or strftime format".to_owned())
            })?;
            Ok(Value::String(formatted))
        }
        "solar_position" => {
            let unix_secs = param_i64(params, 0, "unix_secs").unwrap_or(now_unix);
            let lat = param_f64(params, 1, "lat")
                .or_else(|| param_f64(params, 1, "lat_deg"))
                .ok_or_else(|| {
                    HostError::InvalidArgument("tz.solar_position requires lat".to_owned())
                })?;
            let lon = param_f64(params, 2, "lon")
                .or_else(|| param_f64(params, 2, "lon_deg"))
                .ok_or_else(|| {
                    HostError::InvalidArgument("tz.solar_position requires lon".to_owned())
                })?;
            let pos = tz::solar_position(unix_secs, lat, lon);
            serde_json::to_value(pos).map_err(|e| HostError::OperationFailed(e.to_string()))
        }
        "daylight_times" => {
            let unix_secs = param_i64(params, 0, "unix_secs").unwrap_or(now_unix);
            let lat = param_f64(params, 1, "lat")
                .or_else(|| param_f64(params, 1, "lat_deg"))
                .ok_or_else(|| {
                    HostError::InvalidArgument("tz.daylight_times requires lat".to_owned())
                })?;
            let lon = param_f64(params, 2, "lon")
                .or_else(|| param_f64(params, 2, "lon_deg"))
                .ok_or_else(|| {
                    HostError::InvalidArgument("tz.daylight_times requires lon".to_owned())
                })?;
            let times = tz::daylight_times(unix_secs, lat, lon);
            serde_json::to_value(times).map_err(|e| HostError::OperationFailed(e.to_string()))
        }
        "lunar_phase" => {
            let unix_secs = param_i64(params, 0, "unix_secs").unwrap_or(now_unix);
            let phase = tz::lunar_phase(unix_secs);
            serde_json::to_value(phase).map_err(|e| HostError::OperationFailed(e.to_string()))
        }
        "subsolar_point" => {
            let unix_secs = param_i64(params, 0, "unix_secs").unwrap_or(now_unix);
            let (lat, lon) = tz::subsolar_point(unix_secs);
            Ok(json!({
                "lat": lat,
                "lon": lon,
                "latitude": lat,
                "longitude": lon,
                "declination_deg": lat,
                "subsolar_lon_deg": lon,
            }))
        }
        other => Err(HostError::Unsupported(format!("tz.{other}"))),
    }
}

/// Detects the host's local IANA timezone identifier (via `$TZ`, `/etc/timezone`, or
/// `/etc/localtime` symlink), falling back to `"UTC"`.
#[must_use]
pub fn detect_local_iana_zone() -> String {
    if let Ok(tz_env) = env::var("TZ") {
        let candidate = tz_env.trim().trim_start_matches(':');
        if let Some(parsed) = tz::parse_zone(candidate) {
            return parsed.name().to_owned();
        }
    }
    if let Ok(raw) = fs::read_to_string("/etc/timezone") {
        let trimmed = raw.trim();
        if let Some(parsed) = tz::parse_zone(trimmed) {
            return parsed.name().to_owned();
        }
    }
    if let Ok(link) = fs::read_link("/etc/localtime") {
        let text = link.to_string_lossy();
        if let Some((_, zone)) = text.split_once("zoneinfo/")
            && let Some(parsed) = tz::parse_zone(zone)
        {
            return parsed.name().to_owned();
        }
    }
    "UTC".to_owned()
}

/// Discovers standard freedesktop XDG paths from environment variables with `$HOME` fallbacks.
#[must_use]
pub fn discover_xdg_paths() -> XdgPaths {
    let home = env::var("HOME")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "/tmp".to_owned());
    let home_path = PathBuf::from(&home);

    let config_home = env::var("XDG_CONFIG_HOME")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| home_path.join(".config").display().to_string());
    let state_home = env::var("XDG_STATE_HOME")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| home_path.join(".local/state").display().to_string());
    let cache_home = env::var("XDG_CACHE_HOME")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| home_path.join(".cache").display().to_string());
    let data_home = env::var("XDG_DATA_HOME")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| home_path.join(".local/share").display().to_string());
    let runtime_dir = env::var("XDG_RUNTIME_DIR").ok().filter(|v| !v.is_empty());

    XdgPaths {
        home,
        config_home,
        state_home,
        cache_home,
        data_home,
        runtime_dir,
    }
}

fn color_rgb_hex(color: rune::Color) -> String {
    let to_u8 = |v: f32| -> u8 {
        if v.is_finite() {
            (v.clamp(0.0, 1.0) * 255.0).round() as u8
        } else {
            0
        }
    };
    format!(
        "#{:02x}{:02x}{:02x}",
        to_u8(color.r),
        to_u8(color.g),
        to_u8(color.b)
    )
}

fn current_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn duration_until_next_wall_clock(step_ms: u64) -> Duration {
    let step = step_ms.clamp(MIN_WALL_CLOCK_MS, MAX_TIMER_MS);
    let now_ms = current_unix_ms();
    let rem = step.saturating_sub(now_ms % step).max(20);
    // Add 10ms grace so wall-clock formatting sees the rolled-over boundary cleanly,
    // capped at MAX_TIMER_MS so `tokio::time::sleep` can never overflow.
    Duration::from_millis(rem.saturating_add(10).min(MAX_TIMER_MS))
}

fn is_loopback_host(host: &str) -> bool {
    matches!(
        host.trim().to_ascii_lowercase().as_str(),
        "127.0.0.1" | "localhost" | "::1" | "[::1]"
    )
}

fn is_loopback_url(url: &str) -> bool {
    let stripped = url
        .trim()
        .strip_prefix("http://")
        .or_else(|| url.trim().strip_prefix("https://"))
        .unwrap_or("");
    let authority = stripped.split('/').next().unwrap_or("");
    let host = if let Some(rest) = authority.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        authority.split(':').next().unwrap_or("")
    };
    is_loopback_host(host)
}

fn map_service_err(err: ServiceError) -> HostError {
    match err {
        ServiceError::InvalidArgs(msg) => HostError::InvalidArgument(msg),
        ServiceError::Unsupported(msg) => HostError::Unsupported(msg),
        other => HostError::OperationFailed(other.to_string()),
    }
}

fn map_io_err(path: &str, err: std::io::Error) -> HostError {
    if err.kind() == std::io::ErrorKind::NotFound {
        HostError::NotFound(format!("{path}: {err}"))
    } else {
        HostError::OperationFailed(format!("{path}: {err}"))
    }
}

fn param_value<'a>(params: &'a Value, pos: usize, key: &str) -> Option<&'a Value> {
    match params {
        Value::Object(map) => map.get(key),
        Value::Array(arr) => arr.get(pos),
        Value::Null => None,
        other if pos == 0 => Some(other),
        _ => None,
    }
}

fn param_str(params: &Value, pos: usize, key: &str) -> Option<String> {
    param_value(params, pos, key)
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn param_i64(params: &Value, pos: usize, key: &str) -> Option<i64> {
    param_value(params, pos, key).and_then(|v| {
        v.as_i64()
            .or_else(|| v.as_f64().filter(|f| f.is_finite()).map(|f| f as i64))
    })
}

fn parse_prefetch_thumbnails_params(params: &Value) -> (Vec<PathBuf>, u32) {
    let extract_paths = |arr: &[Value]| -> Vec<PathBuf> {
        arr.iter()
            .filter_map(Value::as_str)
            .map(PathBuf::from)
            .collect()
    };
    let extract_u32 = |v: Option<&Value>| -> Option<u32> {
        v.and_then(|n| {
            n.as_u64().or_else(|| {
                n.as_f64()
                    .filter(|f| f.is_finite() && *f >= 0.0)
                    .map(|f| f as u64)
            })
        })
        .and_then(|n| u32::try_from(n).ok())
    };
    match params {
        Value::Object(map) => {
            let paths = map
                .get("paths")
                .and_then(Value::as_array)
                .map(|arr| extract_paths(arr))
                .unwrap_or_default();
            let max_px = extract_u32(map.get("max_px")).unwrap_or(DEFAULT_THUMBNAIL_MAX_PX);
            (paths, max_px)
        }
        Value::Array(arr) => {
            if let Some(Value::Array(inner)) = arr.first() {
                let paths = extract_paths(inner);
                let max_px = extract_u32(arr.get(1)).unwrap_or(DEFAULT_THUMBNAIL_MAX_PX);
                (paths, max_px)
            } else {
                (extract_paths(arr), DEFAULT_THUMBNAIL_MAX_PX)
            }
        }
        Value::String(single) => (vec![PathBuf::from(single)], DEFAULT_THUMBNAIL_MAX_PX),
        _ => (Vec::new(), DEFAULT_THUMBNAIL_MAX_PX),
    }
}

fn param_f64(params: &Value, pos: usize, key: &str) -> Option<f64> {
    param_value(params, pos, key)
        .and_then(Value::as_f64)
        .filter(|f| f.is_finite())
}
