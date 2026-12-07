//! Zero-fork Hyprland IPC client (`.socket.sock` queries + coalesced `.socket2.sock` event stream).

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Deserializer, Serialize};
use tokio::io::{AsyncBufReadExt, BufReader as AsyncBufReader};
use tokio::net::UnixStream as AsyncUnixStream;

use crate::ServiceError;
use crate::config::HyprlandGeometry;

#[cfg(test)]
mod tests;

const SOCKET_IO_TIMEOUT: Duration = Duration::from_millis(250);
const EVENT_READ_TIMEOUT: Duration = Duration::from_millis(500);
const RECONNECT_DELAY: Duration = Duration::from_millis(400);
/// Coalescing quiet window applied to `.socket2.sock` bursts before querying compositor state.
pub const EVENT_COALESCE_WINDOW: Duration = Duration::from_millis(20);
/// Upper bound on coalescing delay during continuous event streams.
const EVENT_COALESCE_MAX_WAIT: Duration = Duration::from_millis(60);

/// Summary of a Hyprland workspace.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HyprlandWorkspace {
    pub id: i32,
    pub name: String,
    pub windows: u32,
    pub monitor: String,
}

/// Summary of the currently focused Hyprland window.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HyprlandWindow {
    pub address: String,
    pub class: String,
    pub title: String,
    pub workspace_id: i32,
}

/// Summary of a connected Hyprland monitor.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HyprlandMonitor {
    pub id: i32,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub scale: f32,
    pub active_workspace_id: i32,
    pub focused: bool,
}

impl HyprlandMonitor {
    /// Returns the monitor's logical `(width, height)` in Wayland points.
    #[must_use]
    pub fn logical_size(&self) -> (f32, f32) {
        let scale = if self.scale.is_finite() && self.scale > 0.0 {
            self.scale
        } else {
            1.0
        };
        (self.width as f32 / scale, self.height as f32 / scale)
    }
}

/// Full client window metadata returned by Hyprland `j/clients`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HyprlandClientInfo {
    pub address: String,
    pub mapped: bool,
    pub hidden: bool,
    pub at: (i32, i32),
    pub size: (i32, i32),
    pub workspace_id: i32,
    pub workspace_name: String,
    pub floating: bool,
    pub monitor: i32,
    pub class: String,
    pub title: String,
    pub initial_class: String,
    pub initial_title: String,
    pub pid: i32,
    pub pinned: bool,
    pub fullscreen: u8,
    pub fullscreen_client: u8,
}

/// Keyboard input device entry reported by Hyprland `j/devices`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HyprlandKeyboard {
    pub address: String,
    pub name: String,
    pub rules: String,
    pub model: String,
    pub layout: String,
    pub variant: String,
    pub options: String,
    pub active_keymap: String,
    pub main: bool,
}

/// Pointer input device entry reported by Hyprland `j/devices`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HyprlandMouse {
    pub address: String,
    pub name: String,
}

/// Input device inventory returned by Hyprland `j/devices`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HyprlandDevices {
    pub keyboards: Vec<HyprlandKeyboard>,
    pub mice: Vec<HyprlandMouse>,
}

/// Summary of a coalesced burst of relevant `.socket2.sock` events.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HyprlandEventBatch {
    /// Total number of relevant raw events coalesced into this batch.
    pub count: usize,
    /// `true` if `configreloaded` appeared in the batch (triggers geometry re-query).
    pub config_reloaded: bool,
    /// Distinct event names observed in the batch.
    pub events: BTreeSet<String>,
}

/// Immutable snapshot of Hyprland compositor state consumed by shell components.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HyprlandSnapshot {
    pub connected: bool,
    pub instance_signature: Option<String>,
    pub workspaces: Vec<HyprlandWorkspace>,
    pub active_workspace_id: i32,
    pub active_window: Option<HyprlandWindow>,
    pub monitors: Vec<HyprlandMonitor>,
    /// Per-monitor fullscreen flag (`monitor_name -> has_fullscreen_on_active_workspace`).
    #[serde(default)]
    pub fullscreen_monitors: BTreeMap<String, bool>,
    /// Active special workspace name per monitor (`monitor_name -> special workspace name`).
    #[serde(default)]
    pub active_special_workspaces: BTreeMap<String, String>,
}

impl HyprlandSnapshot {
    /// Empty disconnected snapshot used when running outside Hyprland.
    #[must_use]
    pub fn disconnected() -> Self {
        Self {
            connected: false,
            instance_signature: None,
            workspaces: Vec::new(),
            active_workspace_id: 1,
            active_window: None,
            monitors: Vec::new(),
            fullscreen_monitors: BTreeMap::new(),
            active_special_workspaces: BTreeMap::new(),
        }
    }

    /// Representative demo snapshot for standalone preview windows outside Hyprland.
    #[must_use]
    pub fn preview_demo() -> Self {
        Self {
            connected: false,
            instance_signature: Some("preview-sandbox".to_owned()),
            workspaces: vec![
                HyprlandWorkspace {
                    id: 1,
                    name: "1".to_owned(),
                    windows: 2,
                    monitor: "WL-1".to_owned(),
                },
                HyprlandWorkspace {
                    id: 2,
                    name: "2".to_owned(),
                    windows: 1,
                    monitor: "WL-1".to_owned(),
                },
                HyprlandWorkspace {
                    id: 3,
                    name: "3".to_owned(),
                    windows: 0,
                    monitor: "WL-1".to_owned(),
                },
                HyprlandWorkspace {
                    id: 4,
                    name: "4".to_owned(),
                    windows: 1,
                    monitor: "WL-1".to_owned(),
                },
                HyprlandWorkspace {
                    id: 5,
                    name: "5".to_owned(),
                    windows: 0,
                    monitor: "WL-1".to_owned(),
                },
            ],
            active_workspace_id: 1,
            active_window: Some(HyprlandWindow {
                address: "0xdemo1".to_owned(),
                class: "runeshell".to_owned(),
                title: "RuneShell Component Preview".to_owned(),
                workspace_id: 1,
            }),
            monitors: vec![HyprlandMonitor {
                id: 0,
                name: "WL-1".to_owned(),
                width: 1440,
                height: 900,
                scale: 1.0,
                active_workspace_id: 1,
                focused: true,
            }],
            fullscreen_monitors: BTreeMap::from([("WL-1".to_owned(), false)]),
            active_special_workspaces: BTreeMap::new(),
        }
    }

    /// Returns the focused monitor (or the first monitor if none is marked focused).
    #[must_use]
    pub fn focused_monitor(&self) -> Option<&HyprlandMonitor> {
        self.monitors
            .iter()
            .find(|m| m.focused)
            .or_else(|| self.monitors.first())
    }

    /// Total number of open windows across all reported workspaces.
    #[must_use]
    pub fn total_windows(&self) -> u32 {
        self.workspaces.iter().map(|ws| ws.windows).sum()
    }

    /// Returns `true` if `monitor_name` is currently covered by a fullscreen window.
    #[must_use]
    pub fn is_monitor_fullscreen(&self, monitor_name: &str) -> bool {
        self.fullscreen_monitors
            .get(monitor_name)
            .copied()
            .unwrap_or(false)
    }

    /// Returns the active special workspace name on `monitor_name`, if any.
    #[must_use]
    pub fn active_special_for_monitor(&self, monitor_name: &str) -> Option<&str> {
        self.active_special_workspaces
            .get(monitor_name)
            .map(String::as_str)
    }

    /// Returns `true` if any monitor currently displays the named special workspace
    /// (e.g. `"special:qconsole"`).
    #[must_use]
    pub fn has_active_special(&self, special_name: &str) -> bool {
        self.active_special_workspaces
            .values()
            .any(|name| name == special_name)
    }
}

/// Direct Unix socket client for a specific Hyprland compositor instance.
#[derive(Clone, Debug)]
pub struct HyprlandClient {
    instance_signature: String,
    command_socket: PathBuf,
    event_socket: PathBuf,
}

impl HyprlandClient {
    /// Discovers the live Hyprland instance from `HYPRLAND_INSTANCE_SIGNATURE` and
    /// `XDG_RUNTIME_DIR`.
    #[must_use]
    pub fn discover() -> Option<Self> {
        let sig = std::env::var("HYPRLAND_INSTANCE_SIGNATURE")
            .ok()
            .filter(|v| !v.is_empty())?;
        let runtime = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty())?;
        let dir = PathBuf::from(runtime).join("hypr").join(&sig);
        let command_socket = dir.join(".socket.sock");
        if !command_socket.exists() {
            return None;
        }
        Some(Self {
            instance_signature: sig,
            command_socket,
            event_socket: dir.join(".socket2.sock"),
        })
    }

    /// Creates a client pointing at explicit socket paths (for deterministic tests).
    #[must_use]
    pub fn from_paths(
        instance_signature: impl Into<String>,
        command_socket: PathBuf,
        event_socket: PathBuf,
    ) -> Self {
        Self {
            instance_signature: instance_signature.into(),
            command_socket,
            event_socket,
        }
    }

    /// Queries Hyprland for workspaces, active workspace, active window, monitors, fullscreen state,
    /// and active special workspaces.
    #[must_use]
    pub fn snapshot(&self) -> HyprlandSnapshot {
        let workspaces_raw = self.query("j/workspaces").ok();
        let active_ws_raw = self.query("j/activeworkspace").ok();
        let active_win_raw = self.query("j/activewindow").ok();
        let monitors_raw = self.query("j/monitors").ok();

        let connected = workspaces_raw.is_some() || monitors_raw.is_some();

        let raw_workspaces: Vec<RawWorkspace> = workspaces_raw
            .as_deref()
            .and_then(|raw| match serde_json::from_str(raw) {
                Ok(parsed) => Some(parsed),
                Err(err) => {
                    tracing::warn!(error = %err, "failed to parse Hyprland j/workspaces payload");
                    None
                }
            })
            .unwrap_or_default();

        let fullscreen_ws_ids: BTreeSet<i32> = raw_workspaces
            .iter()
            .filter(|ws| ws.has_fullscreen)
            .map(|ws| ws.id)
            .collect();

        let mut workspaces: Vec<HyprlandWorkspace> = raw_workspaces
            .into_iter()
            .filter(|ws| ws.id > 0)
            .map(|ws| HyprlandWorkspace {
                id: ws.id,
                name: ws.name,
                windows: ws.windows,
                monitor: ws.monitor,
            })
            .collect();
        workspaces.sort_by_key(|ws| ws.id);

        let active_workspace_id = active_ws_raw
            .as_deref()
            .and_then(|raw| parse_active_workspace_json(raw).ok())
            .unwrap_or_else(|| workspaces.first().map_or(1, |ws| ws.id));

        let active_window = active_win_raw
            .as_deref()
            .and_then(|raw| parse_active_window_json(raw).ok())
            .flatten();

        let raw_monitors: Vec<RawMonitor> = monitors_raw
            .as_deref()
            .and_then(|raw| match serde_json::from_str(raw) {
                Ok(parsed) => Some(parsed),
                Err(err) => {
                    tracing::warn!(error = %err, "failed to parse Hyprland j/monitors payload");
                    None
                }
            })
            .unwrap_or_default();

        let mut fullscreen_monitors = BTreeMap::new();
        let mut active_special_workspaces = BTreeMap::new();
        let mut monitors = Vec::with_capacity(raw_monitors.len());

        for m in raw_monitors {
            let active_ws_id = m.active_workspace.map_or(1, |w| w.id);
            let special_name = m
                .special_workspace
                .as_ref()
                .map(|sw| sw.name.trim())
                .filter(|name| !name.is_empty())
                .map(str::to_owned);
            let special_id = m.special_workspace.as_ref().map(|sw| sw.id);

            let is_fullscreen = fullscreen_ws_ids.contains(&active_ws_id)
                || special_id.is_some_and(|id| id != 0 && fullscreen_ws_ids.contains(&id));
            fullscreen_monitors.insert(m.name.clone(), is_fullscreen);

            if let Some(name) = special_name {
                active_special_workspaces.insert(m.name.clone(), name);
            }

            monitors.push(HyprlandMonitor {
                id: m.id,
                name: m.name,
                width: m.width,
                height: m.height,
                scale: m.scale,
                active_workspace_id: active_ws_id,
                focused: m.focused,
            });
        }

        HyprlandSnapshot {
            connected,
            instance_signature: Some(self.instance_signature.clone()),
            workspaces,
            active_workspace_id,
            active_window,
            monitors,
            fullscreen_monitors,
            active_special_workspaces,
        }
    }

    /// Queries all open Hyprland client windows via `j/clients`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if Hyprland cannot be reached or returns malformed JSON.
    pub fn clients(&self) -> Result<Vec<HyprlandClientInfo>, ServiceError> {
        let raw = self.query("j/clients")?;
        Ok(parse_clients_json(&raw)?)
    }

    /// Focuses a Hyprland window by address (accepts either `"0xabc"` or `"address:0xabc"`).
    ///
    /// # Errors
    /// Returns [`ServiceError`] if Hyprland cannot be reached or rejects the dispatch.
    pub fn focus_window(&self, addr: &str) -> Result<(), ServiceError> {
        let normalized = addr.trim();
        let target = if normalized.starts_with("address:") {
            normalized.to_owned()
        } else {
            format!("address:{normalized}")
        };
        self.dispatch(&format!("focuswindow {target}"))
    }

    /// Queries connected input devices (keyboards, mice) via `j/devices`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if Hyprland cannot be reached or returns malformed JSON.
    pub fn devices(&self) -> Result<HyprlandDevices, ServiceError> {
        let raw = self.query("j/devices")?;
        Ok(parse_devices_json(&raw)?)
    }

    /// Queries a single Hyprland configuration option via `j/getoption <key>`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if Hyprland cannot be reached or returns non-JSON text.
    pub fn get_option(&self, key: &str) -> Result<serde_json::Value, ServiceError> {
        let raw = self.query(&format!("j/getoption {key}"))?;
        serde_json::from_str(&raw)
            .map_err(|err| ServiceError::HyprlandReply(format!("getoption `{key}`: {err}")))
    }

    /// Queries visual geometry options (`decoration:rounding`, `general:gaps_out`,
    /// `animations:enabled`, `general:col.active_border`, `general:border_size`), falling back
    /// cleanly to [`HyprlandGeometry::default`] for any unavailable option.
    #[must_use]
    pub fn geometry(&self) -> HyprlandGeometry {
        let rounding = self.get_option("decoration:rounding").ok();
        let gaps_out = self.get_option("general:gaps_out").ok();
        let animations = self.get_option("animations:enabled").ok();
        let active_border = self.get_option("general:col.active_border").ok();
        let border_size = self.get_option("general:border_size").ok();
        HyprlandGeometry::from_options(
            rounding.as_ref(),
            gaps_out.as_ref(),
            animations.as_ref(),
            active_border.as_ref(),
            border_size.as_ref(),
        )
    }

    /// Switches XKB layout for `device` (`"next"`, `"prev"`, or a numeric index).
    ///
    /// # Errors
    /// Returns [`ServiceError`] if Hyprland cannot be reached or rejects the command.
    pub fn switch_xkb_layout(&self, device: &str, cmd: &str) -> Result<(), ServiceError> {
        let reply = self.query(&format!("switchxkblayout {device} {cmd}"))?;
        check_ok_reply(&reply)
    }

    /// Evaluates a Hyprland Lua expression via `eval <lua>`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if Hyprland cannot be reached.
    pub fn eval(&self, lua: &str) -> Result<String, ServiceError> {
        self.query(&format!("eval {lua}"))
    }

    /// Executes an arbitrary Hyprland dispatcher (`dispatch <cmd>`).
    ///
    /// Legacy dispatcher strings (`workspace <id>`, `focuswindow <target>`, `focusmonitor <name>`,
    /// `exec <cmd>`, `togglespecialworkspace [name]`) are automatically translated to Hyprland Lua
    /// (`hl.dsp.*`) syntax for Omarchy Quattro / Hyprland 0.57+, falling back to legacy syntax if
    /// the compositor reports `"Invalid dispatcher"`. Already-Lua expressions (containing `(`) are
    /// forwarded verbatim.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if Hyprland cannot be reached or rejects the dispatch.
    pub fn dispatch(&self, cmd: &str) -> Result<(), ServiceError> {
        if let Some(lua_expr) = translate_legacy_to_lua_dispatch(cmd) {
            let reply = self.query(&format!("dispatch {lua_expr}"))?;
            if check_ok_reply(&reply).is_ok() {
                return Ok(());
            }
            if reply.trim().eq_ignore_ascii_case("invalid dispatcher") {
                let legacy_reply = self.query(&format!("dispatch {cmd}"))?;
                return check_ok_reply(&legacy_reply);
            }
            return check_ok_reply(&reply);
        }
        let reply = self.query(&format!("dispatch {cmd}"))?;
        check_ok_reply(&reply)
    }

    /// Dispatches `workspace <id>` to Hyprland.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if Hyprland cannot be reached or rejects the dispatch.
    pub fn dispatch_workspace(&self, workspace_id: i32) -> Result<(), ServiceError> {
        self.dispatch(&format!("workspace {workspace_id}"))
    }

    /// Dispatches `exec <command>` to Hyprland so spawned apps inherit the nested compositor env.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if Hyprland cannot be reached or rejects the dispatch.
    pub fn dispatch_exec(&self, command: &str) -> Result<(), ServiceError> {
        self.dispatch(&format!("exec {command}"))
    }

    /// Asks Hyprland to reload its configuration.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if Hyprland cannot be reached or rejects the reload.
    pub fn reload(&self) -> Result<(), ServiceError> {
        let reply = self.query("reload")?;
        check_ok_reply(&reply)
    }

    /// Spawns a coalesced async `.socket2.sock` listener on `runtime`, debouncing burst events
    /// over [`EVENT_COALESCE_WINDOW`] (~20ms) before invoking `on_batch` on a blocking thread.
    pub fn spawn_event_listener_async(
        &self,
        runtime: &tokio::runtime::Handle,
        running: Arc<AtomicBool>,
        on_batch: impl Fn(HyprlandEventBatch) + Send + Sync + 'static,
    ) -> tokio::task::JoinHandle<()> {
        let event_socket = self.event_socket.clone();
        let on_batch = Arc::new(on_batch);
        let rt_for_cb = runtime.clone();

        runtime.spawn(async move {
            while running.load(Ordering::Acquire) {
                match AsyncUnixStream::connect(&event_socket).await {
                    Ok(stream) => {
                        let mut lines = AsyncBufReader::new(stream).lines();
                        let mut batch = HyprlandEventBatch::default();
                        let mut first_event_at: Option<tokio::time::Instant> = None;
                        let debounce_sleep = tokio::time::sleep(Duration::from_secs(3600));
                        tokio::pin!(debounce_sleep);

                        loop {
                            if !running.load(Ordering::Acquire) {
                                break;
                            }
                            let pending = batch.count > 0;
                            tokio::select! {
                                res = lines.next_line() => {
                                    match res {
                                        Ok(None) => {
                                            if batch.count > 0 {
                                                let flushed = std::mem::take(&mut batch);
                                                let cb = Arc::clone(&on_batch);
                                                let _ = rt_for_cb.spawn_blocking(move || cb(flushed)).await;
                                            }
                                            break;
                                        }
                                        Ok(Some(line)) => {
                                            if let Some(event_name) = relevant_event_name(&line) {
                                                let now = tokio::time::Instant::now();
                                                let started = *first_event_at.get_or_insert(now);
                                                batch.count += 1;
                                                if event_name == "configreloaded" {
                                                    batch.config_reloaded = true;
                                                }
                                                batch.events.insert(event_name.to_owned());

                                                let target = (now + EVENT_COALESCE_WINDOW)
                                                    .min(started + EVENT_COALESCE_MAX_WAIT);
                                                debounce_sleep.as_mut().reset(target);
                                            }
                                        }
                                        Err(_) => break,
                                    }
                                }
                                () = &mut debounce_sleep, if pending => {
                                    first_event_at = None;
                                    let flushed = std::mem::take(&mut batch);
                                    if running.load(Ordering::Acquire) {
                                        let cb = Arc::clone(&on_batch);
                                        let _ = rt_for_cb.spawn_blocking(move || cb(flushed)).await;
                                    }
                                }
                            }
                        }
                    }
                    Err(_) => {
                        tokio::time::sleep(RECONNECT_DELAY).await;
                    }
                }
            }
        })
    }

    /// Spawns a background thread streaming Hyprland's `.socket2.sock` event feed and invoking
    /// `on_event` after coalescing bursts (~20ms) whenever relevant compositor state changes.
    pub fn spawn_event_listener(
        &self,
        running: Arc<AtomicBool>,
        on_event: impl Fn() + Send + 'static,
    ) {
        let event_socket = self.event_socket.clone();
        let _ = thread::Builder::new()
            .name("runeshell-hypr-events".to_owned())
            .spawn(move || {
                while running.load(Ordering::Acquire) {
                    match UnixStream::connect(&event_socket) {
                        Ok(stream) => {
                            let _ = stream.set_read_timeout(Some(EVENT_COALESCE_WINDOW));
                            let mut reader = BufReader::new(stream);
                            let mut line = String::new();
                            let mut pending_since: Option<Instant> = None;
                            let mut last_event_at: Option<Instant> = None;

                            while running.load(Ordering::Acquire) {
                                let timeout = if pending_since.is_some() {
                                    EVENT_COALESCE_WINDOW
                                } else {
                                    EVENT_READ_TIMEOUT
                                };
                                let _ = reader.get_ref().set_read_timeout(Some(timeout));

                                line.clear();
                                match reader.read_line(&mut line) {
                                    Ok(0) => {
                                        if pending_since.take().is_some() {
                                            on_event();
                                        }
                                        break;
                                    }
                                    Ok(_) => {
                                        if is_relevant_event(&line) {
                                            let now = Instant::now();
                                            let first = *pending_since.get_or_insert(now);
                                            last_event_at = Some(now);
                                            if now.duration_since(first) >= EVENT_COALESCE_MAX_WAIT
                                            {
                                                pending_since = None;
                                                last_event_at = None;
                                                on_event();
                                            }
                                        }
                                    }
                                    Err(err)
                                        if matches!(
                                            err.kind(),
                                            std::io::ErrorKind::WouldBlock
                                                | std::io::ErrorKind::TimedOut
                                        ) =>
                                    {
                                        if let Some(last) = last_event_at
                                            && last.elapsed() >= EVENT_COALESCE_WINDOW
                                        {
                                            pending_since = None;
                                            last_event_at = None;
                                            on_event();
                                        }
                                    }
                                    Err(_) => break,
                                }
                            }
                        }
                        Err(_) => {
                            thread::sleep(RECONNECT_DELAY);
                        }
                    }
                }
            });
    }

    fn query(&self, command: &str) -> Result<String, ServiceError> {
        query_socket(&self.command_socket, command)
    }
}

fn query_socket(path: &Path, command: &str) -> Result<String, ServiceError> {
    let mut stream = UnixStream::connect(path)?;
    let _ = stream.set_read_timeout(Some(SOCKET_IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(SOCKET_IO_TIMEOUT));
    stream.write_all(command.as_bytes())?;
    let mut out = String::new();
    stream.read_to_string(&mut out)?;
    Ok(out)
}

fn lua_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}

fn translate_legacy_to_lua_dispatch(cmd: &str) -> Option<String> {
    let trimmed = cmd.trim();
    if trimmed.is_empty() || trimmed.contains('(') {
        return None;
    }
    let (verb, rest) = trimmed
        .split_once(char::is_whitespace)
        .map_or((trimmed, ""), |(v, r)| (v, r.trim()));
    match verb {
        "workspace" if !rest.is_empty() => Some(format!(
            "hl.dsp.focus({{ workspace = {} }})",
            lua_quote(rest)
        )),
        "focuswindow" if !rest.is_empty() => {
            Some(format!("hl.dsp.focus({{ window = {} }})", lua_quote(rest)))
        }
        "focusmonitor" if !rest.is_empty() => {
            Some(format!("hl.dsp.focus({{ monitor = {} }})", lua_quote(rest)))
        }
        "exec" if !rest.is_empty() => Some(format!("hl.dsp.exec_cmd({})", lua_quote(rest))),
        "togglespecialworkspace" => {
            if rest.is_empty() {
                Some("hl.dsp.workspace.toggle_special()".to_owned())
            } else {
                Some(format!(
                    "hl.dsp.workspace.toggle_special({})",
                    lua_quote(rest)
                ))
            }
        }
        _ => None,
    }
}

fn check_ok_reply(reply: &str) -> Result<(), ServiceError> {
    let trimmed = reply.trim();
    if trimmed == "ok" || trimmed.is_empty() {
        Ok(())
    } else {
        Err(ServiceError::HyprlandReply(trimmed.to_owned()))
    }
}

/// Extracts the event name from a raw `.socket2.sock` line if it affects shell UI state.
#[must_use]
pub fn relevant_event_name(line: &str) -> Option<&str> {
    let (event_name, _) = line.split_once(">>")?;
    let relevant = matches!(
        event_name,
        "workspace"
            | "workspacev2"
            | "moveworkspace"
            | "moveworkspacev2"
            | "changeworkspaceid"
            | "createworkspace"
            | "createworkspacev2"
            | "destroyworkspace"
            | "destroyworkspacev2"
            | "renameworkspace"
            | "focusedmon"
            | "focusedmonv2"
            | "activewindow"
            | "activewindowv2"
            | "openwindow"
            | "closewindow"
            | "movewindow"
            | "movewindowv2"
            | "windowtitle"
            | "windowtitlev2"
            | "fullscreen"
            | "activespecial"
            | "activespecialv2"
            | "activelayout"
            | "screencast"
            | "configreloaded"
            | "monitoradded"
            | "monitoraddedv2"
            | "monitorremoved"
            | "monitorremovedv2"
    );
    relevant.then_some(event_name)
}

/// Returns `true` when a raw Hyprland `.socket2.sock` event line affects shell UI state.
#[must_use]
pub fn is_relevant_event(line: &str) -> bool {
    relevant_event_name(line).is_some()
}

#[derive(Deserialize)]
struct RawWorkspace {
    #[serde(default)]
    id: i32,
    #[serde(default)]
    name: String,
    #[serde(default)]
    windows: u32,
    #[serde(default)]
    monitor: String,
    #[serde(default, rename = "hasfullscreen")]
    has_fullscreen: bool,
}

#[derive(Deserialize)]
struct RawActiveWorkspace {
    #[serde(default)]
    id: i32,
    #[serde(default)]
    name: String,
}

#[derive(Deserialize)]
struct RawWindowWorkspace {
    #[serde(default)]
    id: i32,
    #[serde(default)]
    name: String,
}

#[derive(Deserialize)]
struct RawActiveWindow {
    #[serde(default)]
    address: String,
    #[serde(default)]
    class: String,
    #[serde(default)]
    title: String,
    workspace: Option<RawWindowWorkspace>,
}

#[derive(Deserialize)]
struct RawMonitor {
    #[serde(default)]
    id: i32,
    #[serde(default)]
    name: String,
    #[serde(default)]
    width: u32,
    #[serde(default)]
    height: u32,
    #[serde(default = "default_scale")]
    scale: f32,
    #[serde(default, rename = "activeWorkspace")]
    active_workspace: Option<RawActiveWorkspace>,
    #[serde(default, rename = "specialWorkspace")]
    special_workspace: Option<RawActiveWorkspace>,
    #[serde(default)]
    focused: bool,
}

#[derive(Deserialize)]
struct RawClient {
    #[serde(default)]
    address: String,
    #[serde(default)]
    mapped: bool,
    #[serde(default)]
    hidden: bool,
    #[serde(default)]
    at: (i32, i32),
    #[serde(default)]
    size: (i32, i32),
    workspace: Option<RawWindowWorkspace>,
    #[serde(default)]
    floating: bool,
    #[serde(default)]
    monitor: i32,
    #[serde(default)]
    class: String,
    #[serde(default)]
    title: String,
    #[serde(default, rename = "initialClass")]
    initial_class: String,
    #[serde(default, rename = "initialTitle")]
    initial_title: String,
    #[serde(default)]
    pid: i32,
    #[serde(default)]
    pinned: bool,
    #[serde(default, deserialize_with = "deserialize_fullscreen_mode")]
    fullscreen: u8,
    #[serde(
        default,
        rename = "fullscreenClient",
        deserialize_with = "deserialize_fullscreen_mode"
    )]
    fullscreen_client: u8,
}

#[derive(Deserialize)]
struct RawKeyboard {
    #[serde(default)]
    address: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    rules: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    layout: String,
    #[serde(default)]
    variant: String,
    #[serde(default)]
    options: String,
    #[serde(default)]
    active_keymap: String,
    #[serde(default)]
    main: bool,
}

#[derive(Deserialize)]
struct RawMouse {
    #[serde(default)]
    address: String,
    #[serde(default)]
    name: String,
}

#[derive(Deserialize)]
struct RawDevices {
    #[serde(default)]
    keyboards: Vec<RawKeyboard>,
    #[serde(default)]
    mice: Vec<RawMouse>,
}

fn deserialize_fullscreen_mode<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u8, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum FullscreenRepr {
        Bool(bool),
        Int(u8),
    }

    match Option::<FullscreenRepr>::deserialize(deserializer)? {
        Some(FullscreenRepr::Bool(true)) => Ok(2),
        Some(FullscreenRepr::Bool(false)) | None => Ok(0),
        Some(FullscreenRepr::Int(mode)) => Ok(mode),
    }
}

const fn default_scale() -> f32 {
    1.0
}

/// Parses Hyprland's `j/workspaces` JSON payload.
///
/// # Errors
/// Returns a JSON parsing error if the payload is malformed.
pub fn parse_workspaces_json(raw: &str) -> Result<Vec<HyprlandWorkspace>, serde_json::Error> {
    let parsed: Vec<RawWorkspace> = serde_json::from_str(raw)?;
    Ok(parsed
        .into_iter()
        .filter(|ws| ws.id > 0)
        .map(|ws| HyprlandWorkspace {
            id: ws.id,
            name: ws.name,
            windows: ws.windows,
            monitor: ws.monitor,
        })
        .collect())
}

/// Parses Hyprland's `j/activeworkspace` JSON payload.
///
/// # Errors
/// Returns a JSON parsing error if the payload is malformed.
pub fn parse_active_workspace_json(raw: &str) -> Result<i32, serde_json::Error> {
    let parsed: RawActiveWorkspace = serde_json::from_str(raw)?;
    Ok(parsed.id)
}

/// Parses Hyprland's `j/activewindow` JSON payload (returning `Ok(None)` for empty `{}`).
///
/// # Errors
/// Returns a JSON parsing error if the payload is malformed.
pub fn parse_active_window_json(raw: &str) -> Result<Option<HyprlandWindow>, serde_json::Error> {
    let parsed: RawActiveWindow = serde_json::from_str(raw)?;
    if parsed.address.is_empty() && parsed.title.is_empty() && parsed.class.is_empty() {
        return Ok(None);
    }
    Ok(Some(HyprlandWindow {
        address: parsed.address,
        class: parsed.class,
        title: parsed.title,
        workspace_id: parsed.workspace.map_or(1, |w| w.id),
    }))
}

/// Parses Hyprland's `j/monitors` JSON payload.
///
/// # Errors
/// Returns a JSON parsing error if the payload is malformed.
pub fn parse_monitors_json(raw: &str) -> Result<Vec<HyprlandMonitor>, serde_json::Error> {
    let parsed: Vec<RawMonitor> = serde_json::from_str(raw)?;
    Ok(parsed
        .into_iter()
        .map(|m| HyprlandMonitor {
            id: m.id,
            name: m.name,
            width: m.width,
            height: m.height,
            scale: m.scale,
            active_workspace_id: m.active_workspace.map_or(1, |w| w.id),
            focused: m.focused,
        })
        .collect())
}

/// Parses Hyprland's `j/clients` JSON payload.
///
/// # Errors
/// Returns a JSON parsing error if the payload is malformed.
pub fn parse_clients_json(raw: &str) -> Result<Vec<HyprlandClientInfo>, serde_json::Error> {
    let parsed: Vec<RawClient> = serde_json::from_str(raw)?;
    Ok(parsed
        .into_iter()
        .map(|c| {
            let (workspace_id, workspace_name) =
                c.workspace.map_or((0, String::new()), |w| (w.id, w.name));
            HyprlandClientInfo {
                address: c.address,
                mapped: c.mapped,
                hidden: c.hidden,
                at: c.at,
                size: c.size,
                workspace_id,
                workspace_name,
                floating: c.floating,
                monitor: c.monitor,
                class: c.class,
                title: c.title,
                initial_class: c.initial_class,
                initial_title: c.initial_title,
                pid: c.pid,
                pinned: c.pinned,
                fullscreen: c.fullscreen,
                fullscreen_client: c.fullscreen_client,
            }
        })
        .collect())
}

/// Parses Hyprland's `j/devices` JSON payload.
///
/// # Errors
/// Returns a JSON parsing error if the payload is malformed.
pub fn parse_devices_json(raw: &str) -> Result<HyprlandDevices, serde_json::Error> {
    let parsed: RawDevices = serde_json::from_str(raw)?;
    Ok(HyprlandDevices {
        keyboards: parsed
            .keyboards
            .into_iter()
            .map(|kb| HyprlandKeyboard {
                address: kb.address,
                name: kb.name,
                rules: kb.rules,
                model: kb.model,
                layout: kb.layout,
                variant: kb.variant,
                options: kb.options,
                active_keymap: kb.active_keymap,
                main: kb.main,
            })
            .collect(),
        mice: parsed
            .mice
            .into_iter()
            .map(|m| HyprlandMouse {
                address: m.address,
                name: m.name,
            })
            .collect(),
    })
}
