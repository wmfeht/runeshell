use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::error::{HostError, HostResult};
use crate::manifest::Capability;

/// Overlay input capture mode requested by fullscreen HUD extensions (e.g. `key-visualizer`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OverlayInputMode {
    /// Click-through (`OverlayInput::None`).
    None,
    /// Only nodes marked `hit_region = true` capture pointer input (`OverlayInput::Regions`).
    Regions,
    /// Full surface captures pointer input (`OverlayInput::All`).
    All,
}

/// UI and clipboard commands issued by extensions via `shell.ui.*` or `shell.clipboard.*`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UiCommand {
    TogglePanel {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        panel_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        monitor: Option<String>,
    },
    OpenPanel {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        panel_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        monitor: Option<String>,
    },
    ClosePanel {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        panel_id: Option<String>,
    },
    TogglePopup {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        popup_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        monitor: Option<String>,
    },
    OpenPopup {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        popup_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        monitor: Option<String>,
    },
    ClosePopup {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        popup_id: Option<String>,
    },
    OpenModal {
        modal_id: String,
        #[serde(default)]
        args: serde_json::Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        monitor: Option<String>,
    },
    ToggleModal {
        modal_id: String,
        #[serde(default)]
        args: serde_json::Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        monitor: Option<String>,
    },
    CloseModal {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        modal_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    SetOverlay {
        visible: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        monitor: Option<String>,
    },
    SetInputMode {
        mode: OverlayInputMode,
    },
    ClipboardCopy {
        text: String,
    },
    ClipboardRead,
    ShowTooltip {
        text: String,
    },
    HideTooltip,
    Custom {
        name: String,
        #[serde(default)]
        payload: serde_json::Value,
    },
}

/// Minimum interval (ms) allowed for `shell.timer.every_ms`.
pub const MIN_EVERY_MS: u64 = 1000;
/// Minimum step (ms) allowed for `shell.timer.wall_clock`.
pub const MIN_WALL_CLOCK_MS: u64 = 1000;
/// Minimum delay (ms) allowed for `shell.timer.after_ms`.
pub const MIN_AFTER_MS: u64 = 50;
/// Maximum duration (ms) allowed for any `shell.timer.*` call (7 days), preventing
/// `tokio::time::sleep` overflow panics on extreme values such as `u64::MAX`.
pub const MAX_TIMER_MS: u64 = 7 * 86_400_000;
/// Maximum simultaneous active timers permitted per extension.
pub const MAX_TIMERS_PER_EXT: usize = 8;

/// Timer scheduling specification for `shell.timer.*`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TimerSpec {
    /// Fires once after `delay_ms` milliseconds (clamped to `MIN_AFTER_MS..=MAX_TIMER_MS`).
    AfterMs { delay_ms: u64, topic: String },
    /// Fires repeatedly every `interval_ms` milliseconds (clamped to `MIN_EVERY_MS..=MAX_TIMER_MS`).
    EveryMs { interval_ms: u64, topic: String },
    /// Fires aligned to wall-clock boundaries (clamped to `MIN_WALL_CLOCK_MS..=MAX_TIMER_MS`).
    WallClock { step_ms: u64, topic: String },
}

impl TimerSpec {
    /// Clamps timer durations to their policy bounds (`MIN_*..=MAX_TIMER_MS`), logging a warning
    /// with the offending extension ID and topic so third-party scripts never crash or panic
    /// Tokio's timer wheel while preventing Luau frame-pumping loops.
    #[must_use]
    pub fn clamp_with_warn(self, ext_id: &str) -> Self {
        match self {
            Self::AfterMs { delay_ms, topic } => {
                let clamped = delay_ms.clamp(MIN_AFTER_MS, MAX_TIMER_MS);
                if clamped != delay_ms {
                    tracing::warn!(
                        extension = %ext_id,
                        topic = %topic,
                        requested_ms = delay_ms,
                        clamped_ms = clamped,
                        "clamping shell.timer.after_ms delay to policy bounds"
                    );
                }
                Self::AfterMs {
                    delay_ms: clamped,
                    topic,
                }
            }
            Self::EveryMs { interval_ms, topic } => {
                let clamped = interval_ms.clamp(MIN_EVERY_MS, MAX_TIMER_MS);
                if clamped != interval_ms {
                    tracing::warn!(
                        extension = %ext_id,
                        topic = %topic,
                        requested_ms = interval_ms,
                        clamped_ms = clamped,
                        "clamping shell.timer.every_ms interval to policy bounds"
                    );
                }
                Self::EveryMs {
                    interval_ms: clamped,
                    topic,
                }
            }
            Self::WallClock { step_ms, topic } => {
                let clamped = step_ms.clamp(MIN_WALL_CLOCK_MS, MAX_TIMER_MS);
                if clamped != step_ms {
                    tracing::warn!(
                        extension = %ext_id,
                        topic = %topic,
                        requested_ms = step_ms,
                        clamped_ms = clamped,
                        "clamping shell.timer.wall_clock step to policy bounds"
                    );
                }
                Self::WallClock {
                    step_ms: clamped,
                    topic,
                }
            }
        }
    }
}

/// Standard XDG directories exposed to extensions via `shell.fs.xdg_paths()`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct XdgPaths {
    pub home: String,
    pub config_home: String,
    pub state_home: String,
    pub cache_home: String,
    pub data_home: String,
    pub runtime_dir: Option<String>,
}

/// Request payload for `shell.process.run`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessRunRequest {
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub stdin: Option<String>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

/// Output payload returned by `shell.process.run`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessRunOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

/// Request payload for `shell.process.spawn` / `spawn_detached` / `watch_lines`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessSpawnRequest {
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub detached: bool,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Optional event topic receiving stdout lines when streaming.
    #[serde(default)]
    pub line_topic: Option<String>,
}

/// Request payload for `shell.http.get`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HttpRequest {
    pub url: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

/// Response payload returned by `shell.http.get`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HttpResponse {
    pub status: u16,
    pub body: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
}

/// Desktop/system host service domain invoked through `shell.<service>.*`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceDomain {
    Hyprland,
    Launcher,
    Notifications,
    Tray,
    Mpris,
    Network,
    UPower,
    PowerProfiles,
    PipeWire,
    Idle,
    Fcitx5,
    Theme,
    Bluetooth,
    Clipboard,
    Polkit,
    Background,
    Lock,
}

impl ServiceDomain {
    /// Returns the manifest [`Capability`] required to access this service domain.
    #[must_use]
    pub const fn required_capability(self) -> Capability {
        match self {
            Self::Hyprland => Capability::Hyprland,
            Self::Launcher => Capability::Launcher,
            Self::Notifications => Capability::Notifications,
            Self::Tray => Capability::Tray,
            Self::Mpris => Capability::Mpris,
            Self::Network => Capability::Network,
            Self::UPower => Capability::UPower,
            Self::PowerProfiles => Capability::PowerProfiles,
            Self::PipeWire => Capability::PipeWire,
            Self::Idle => Capability::Idle,
            Self::Fcitx5 => Capability::Fcitx5,
            Self::Theme => Capability::Theme,
            Self::Bluetooth => Capability::Bluetooth,
            Self::Clipboard => Capability::Clipboard,
            Self::Polkit => Capability::Polkit,
            Self::Background => Capability::Background,
            Self::Lock => Capability::Lock,
        }
    }

    /// Canonical name for logs and error messages.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        self.required_capability().as_str()
    }
}

/// Host abstraction implemented by `runeshell-core` + `runeshell-services` (or mocks in tests).
///
/// Keeping this trait inside `runeshell-luau` avoids circular crate dependencies while giving
/// extensions typed, capability-checked access to every desktop and OS service.
pub trait HostBridge: Send + Sync + 'static {
    /// Returns the extension's merged configuration object (manifest defaults + `shell.json` inline settings).
    fn config_get(&self, _ext_id: &str) -> HostResult<serde_json::Value> {
        Ok(serde_json::Value::Object(serde_json::Map::new()))
    }

    /// Atomically patches the extension's inline configuration in `shell.json` and returns the updated config.
    fn config_update_self(
        &self,
        _ext_id: &str,
        _patch: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        Err(HostError::Unsupported("config_update_self".to_owned()))
    }

    /// Returns current theme tokens (colors, typography, border widths, corner radius, reduceMotion).
    fn theme_tokens(&self) -> HostResult<serde_json::Value> {
        Ok(serde_json::Value::Object(serde_json::Map::new()))
    }

    /// Executes a shell UI or clipboard command.
    fn ui_command(&self, _ext_id: &str, _command: UiCommand) -> HostResult<serde_json::Value> {
        Err(HostError::Unsupported("ui_command".to_owned()))
    }

    /// Registers an IPC target owned by `ext_id`.
    fn ipc_register(&self, _ext_id: &str, _target: &str) -> HostResult<()> {
        Ok(())
    }

    /// Invokes an IPC command on `target`.
    fn ipc_call(
        &self,
        _ext_id: &str,
        target: &str,
        action: &str,
        _args: Vec<serde_json::Value>,
    ) -> HostResult<serde_json::Value> {
        Err(HostError::Unsupported(format!(
            "ipc_call({target}, {action})"
        )))
    }

    /// Schedules a timer and returns a timer handle ID.
    fn timer_schedule(&self, _ext_id: &str, _spec: TimerSpec) -> HostResult<String> {
        Err(HostError::Unsupported("timer_schedule".to_owned()))
    }

    /// Cancels a previously scheduled timer owned by `ext_id`.
    fn timer_cancel(&self, _ext_id: &str, _timer_id: &str) -> HostResult<bool> {
        Err(HostError::Unsupported("timer_cancel".to_owned()))
    }

    /// Cancels all active timers owned by `ext_id`, returning how many were aborted.
    fn timer_cancel_all(&self, _ext_id: &str) -> HostResult<usize> {
        Ok(0)
    }

    /// Reads a UTF-8 file from disk.
    fn fs_read(&self, _ext_id: &str, _path: &str) -> HostResult<String> {
        Err(HostError::Unsupported("fs_read".to_owned()))
    }

    /// Reads raw bytes from disk.
    fn fs_read_bytes(&self, ext_id: &str, path: &str) -> HostResult<Vec<u8>> {
        self.fs_read(ext_id, path).map(String::into_bytes)
    }

    /// Atomically writes bytes to `path` (temp file + rename).
    fn fs_write_atomic(&self, _ext_id: &str, _path: &str, _data: &[u8]) -> HostResult<()> {
        Err(HostError::Unsupported("fs_write_atomic".to_owned()))
    }

    /// Checks whether `path` exists.
    fn fs_exists(&self, _ext_id: &str, _path: &str) -> HostResult<bool> {
        Err(HostError::Unsupported("fs_exists".to_owned()))
    }

    /// Watches `path` for filesystem modifications and emits `topic` events.
    fn fs_watch(&self, _ext_id: &str, _path: &str, _topic: &str) -> HostResult<String> {
        Err(HostError::Unsupported("fs_watch".to_owned()))
    }

    /// Returns standard XDG directory paths.
    fn xdg_paths(&self) -> HostResult<XdgPaths> {
        Ok(XdgPaths::default())
    }

    /// Runs a child process to completion (with optional stdin and timeout).
    fn process_run(
        &self,
        _ext_id: &str,
        _request: ProcessRunRequest,
    ) -> HostResult<ProcessRunOutput> {
        Err(HostError::Unsupported("process_run".to_owned()))
    }

    /// Spawns a detached or line-streaming child process and returns its PID.
    fn process_spawn(&self, _ext_id: &str, _request: ProcessSpawnRequest) -> HostResult<u32> {
        Err(HostError::Unsupported("process_spawn".to_owned()))
    }

    /// Performs an HTTP GET request.
    fn http_get(&self, _ext_id: &str, _request: HttpRequest) -> HostResult<HttpResponse> {
        Err(HostError::Unsupported("http_get".to_owned()))
    }

    /// Downloads a URL to a disk cache with TTL and returns the local cached file path/handle.
    fn http_download_cached(
        &self,
        _ext_id: &str,
        _url: &str,
        _ttl_secs: u64,
    ) -> HostResult<String> {
        Err(HostError::Unsupported("http_download_cached".to_owned()))
    }

    /// Opens a TCP socket connection and returns an opaque handle ID.
    fn socket_tcp_connect(
        &self,
        _ext_id: &str,
        _host: &str,
        _port: u16,
        _nodelay: bool,
    ) -> HostResult<String> {
        Err(HostError::Unsupported("socket_tcp_connect".to_owned()))
    }

    /// Writes raw bytes (from a Luau `buffer` or `string`) to a TCP socket handle.
    fn socket_tcp_send_bytes(
        &self,
        _ext_id: &str,
        _handle: &str,
        _bytes: &[u8],
    ) -> HostResult<usize> {
        Err(HostError::Unsupported("socket_tcp_send_bytes".to_owned()))
    }

    /// Reads raw bytes from a TCP socket handle (returned to Luau as a native `buffer`).
    fn socket_tcp_recv_bytes(
        &self,
        _ext_id: &str,
        _handle: &str,
        _max_bytes: usize,
        _timeout_ms: Option<u64>,
    ) -> HostResult<Vec<u8>> {
        Err(HostError::Unsupported("socket_tcp_recv_bytes".to_owned()))
    }

    /// Closes a TCP socket handle.
    fn socket_tcp_close(&self, _ext_id: &str, _handle: &str) -> HostResult<()> {
        Err(HostError::Unsupported("socket_tcp_close".to_owned()))
    }

    /// Opens a Unix domain socket connection and returns an opaque handle ID.
    fn socket_unix_connect(&self, _ext_id: &str, _path: &str) -> HostResult<String> {
        Err(HostError::Unsupported("socket_unix_connect".to_owned()))
    }

    /// Writes raw bytes to a Unix socket handle.
    fn socket_unix_send_bytes(
        &self,
        _ext_id: &str,
        _handle: &str,
        _bytes: &[u8],
    ) -> HostResult<usize> {
        Err(HostError::Unsupported("socket_unix_send_bytes".to_owned()))
    }

    /// Reads raw bytes from a Unix socket handle.
    fn socket_unix_recv_bytes(
        &self,
        _ext_id: &str,
        _handle: &str,
        _max_bytes: usize,
        _timeout_ms: Option<u64>,
    ) -> HostResult<Vec<u8>> {
        Err(HostError::Unsupported("socket_unix_recv_bytes".to_owned()))
    }

    /// Closes a Unix socket handle.
    fn socket_unix_close(&self, _ext_id: &str, _handle: &str) -> HostResult<()> {
        Err(HostError::Unsupported("socket_unix_close".to_owned()))
    }

    /// Queries native IANA timezone / offset / coordinate data.
    fn tz_query(
        &self,
        _ext_id: &str,
        action: &str,
        _params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        Err(HostError::Unsupported(format!("tz_query({action})")))
    }

    /// Generic dispatcher for desktop/system service queries and actions.
    fn service_call(
        &self,
        _ext_id: &str,
        domain: ServiceDomain,
        method: &str,
        _params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        Err(HostError::Unsupported(format!(
            "service.{}.{}",
            domain.as_str(),
            method
        )))
    }

    fn hyprland_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::Hyprland, method, params)
    }

    fn launcher_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::Launcher, method, params)
    }

    fn notifications_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::Notifications, method, params)
    }

    /// Returns native notification daemon status (`owned_dbus`, `owner_name`, `dnd`,
    /// `active_count`, `history_count`, `unread_count`, `muted_apps`).
    fn notifications_status(&self, _ext_id: &str) -> HostResult<serde_json::Value> {
        Err(HostError::Unsupported("notifications_status".to_owned()))
    }

    /// Returns currently active (on-screen) notification items.
    fn notifications_list_active(&self, _ext_id: &str) -> HostResult<serde_json::Value> {
        Err(HostError::Unsupported(
            "notifications_list_active".to_owned(),
        ))
    }

    /// Returns notification history items (newest first), optionally capped at `limit`.
    fn notifications_list_history(
        &self,
        _ext_id: &str,
        _limit: Option<usize>,
    ) -> HostResult<serde_json::Value> {
        Err(HostError::Unsupported(
            "notifications_list_history".to_owned(),
        ))
    }

    /// Returns whether Do Not Disturb mode is currently enabled.
    fn notifications_is_dnd(&self, _ext_id: &str) -> HostResult<bool> {
        Err(HostError::Unsupported("notifications_is_dnd".to_owned()))
    }

    /// Sets Do Not Disturb mode and returns the resulting DND state.
    fn notifications_set_dnd(&self, _ext_id: &str, _enabled: bool) -> HostResult<bool> {
        Err(HostError::Unsupported("notifications_set_dnd".to_owned()))
    }

    /// Toggles Do Not Disturb mode and returns the resulting DND state.
    fn notifications_toggle_dnd(&self, _ext_id: &str) -> HostResult<bool> {
        Err(HostError::Unsupported(
            "notifications_toggle_dnd".to_owned(),
        ))
    }

    /// Dismisses an active notification by `id` (or the newest active when `None`).
    fn notifications_dismiss(&self, _ext_id: &str, _id: Option<u32>) -> HostResult<bool> {
        Err(HostError::Unsupported("notifications_dismiss".to_owned()))
    }

    /// Dismisses all active notifications and returns the count dismissed.
    fn notifications_dismiss_all(&self, _ext_id: &str) -> HostResult<usize> {
        Err(HostError::Unsupported(
            "notifications_dismiss_all".to_owned(),
        ))
    }

    /// Invokes the default action / focuses the sender for notification `id` (or newest when `None`).
    fn notifications_invoke(&self, _ext_id: &str, _id: Option<u32>) -> HostResult<bool> {
        Err(HostError::Unsupported("notifications_invoke".to_owned()))
    }

    /// Invokes a specific action `key` on notification `id`.
    fn notifications_invoke_action(&self, _ext_id: &str, _id: u32, _key: &str) -> HostResult<bool> {
        Err(HostError::Unsupported(
            "notifications_invoke_action".to_owned(),
        ))
    }

    /// Marks all notifications in history as read (resets `unread_count` to `0`).
    fn notifications_mark_all_read(&self, _ext_id: &str) -> HostResult<()> {
        Err(HostError::Unsupported(
            "notifications_mark_all_read".to_owned(),
        ))
    }

    /// Removes a single notification entry from history by `id`.
    fn notifications_remove_history(&self, _ext_id: &str, _id: u32) -> HostResult<bool> {
        Err(HostError::Unsupported(
            "notifications_remove_history".to_owned(),
        ))
    }

    /// Clears all entries from notification history.
    fn notifications_clear_history(&self, _ext_id: &str) -> HostResult<()> {
        Err(HostError::Unsupported(
            "notifications_clear_history".to_owned(),
        ))
    }

    /// Sets or clears mute status for notifications from `app_name`.
    fn notifications_set_app_muted(
        &self,
        _ext_id: &str,
        _app_name: &str,
        _muted: bool,
    ) -> HostResult<()> {
        Err(HostError::Unsupported(
            "notifications_set_app_muted".to_owned(),
        ))
    }

    /// Sends a local test notification and returns its assigned notification ID.
    fn notifications_send_test(&self, _ext_id: &str) -> HostResult<u32> {
        Err(HostError::Unsupported("notifications_send_test".to_owned()))
    }

    fn tray_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::Tray, method, params)
    }

    fn mpris_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::Mpris, method, params)
    }

    fn network_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::Network, method, params)
    }

    fn upower_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::UPower, method, params)
    }

    fn power_profiles_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::PowerProfiles, method, params)
    }

    fn pipewire_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::PipeWire, method, params)
    }

    fn idle_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::Idle, method, params)
    }

    fn fcitx5_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::Fcitx5, method, params)
    }

    fn theme_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::Theme, method, params)
    }

    fn bluetooth_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::Bluetooth, method, params)
    }

    fn clipboard_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::Clipboard, method, params)
    }

    fn polkit_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::Polkit, method, params)
    }

    fn background_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::Background, method, params)
    }

    fn lock_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::Lock, method, params)
    }
}

/// Minimal no-op [`HostBridge`] useful for headless tests and dry-run validation.
#[derive(Debug, Default)]
pub struct NoopHostBridge;

impl HostBridge for NoopHostBridge {}
