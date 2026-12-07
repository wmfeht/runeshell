//! Zero-fork Hyprland IPC client (`.socket.sock` queries + `.socket2.sock` live event stream).

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::ServiceError;

#[cfg(test)]
mod tests;

const SOCKET_IO_TIMEOUT: Duration = Duration::from_millis(250);
const EVENT_READ_TIMEOUT: Duration = Duration::from_millis(500);
const RECONNECT_DELAY: Duration = Duration::from_millis(400);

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

/// Immutable snapshot of Hyprland compositor state consumed by shell components.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HyprlandSnapshot {
    pub connected: bool,
    pub instance_signature: Option<String>,
    pub workspaces: Vec<HyprlandWorkspace>,
    pub active_workspace_id: i32,
    pub active_window: Option<HyprlandWindow>,
    pub monitors: Vec<HyprlandMonitor>,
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

    /// Queries Hyprland for workspaces, active workspace, active window, and monitors.
    #[must_use]
    pub fn snapshot(&self) -> HyprlandSnapshot {
        let workspaces_raw = self.query("j/workspaces").ok();
        let active_ws_raw = self.query("j/activeworkspace").ok();
        let active_win_raw = self.query("j/activewindow").ok();
        let monitors_raw = self.query("j/monitors").ok();

        let connected = workspaces_raw.is_some() || monitors_raw.is_some();

        let mut workspaces = workspaces_raw
            .as_deref()
            .and_then(|raw| parse_workspaces_json(raw).ok())
            .unwrap_or_default();
        workspaces.sort_by_key(|ws| ws.id);

        let active_workspace_id = active_ws_raw
            .as_deref()
            .and_then(|raw| parse_active_workspace_json(raw).ok())
            .unwrap_or_else(|| workspaces.first().map_or(1, |ws| ws.id));

        let active_window = active_win_raw
            .as_deref()
            .and_then(|raw| parse_active_window_json(raw).ok())
            .flatten();

        let monitors = monitors_raw
            .as_deref()
            .and_then(|raw| parse_monitors_json(raw).ok())
            .unwrap_or_default();

        HyprlandSnapshot {
            connected,
            instance_signature: Some(self.instance_signature.clone()),
            workspaces,
            active_workspace_id,
            active_window,
            monitors,
        }
    }

    /// Dispatches `hl.dsp.focus({ workspace = <id> })` to Hyprland.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if Hyprland cannot be reached or rejects the dispatch.
    pub fn dispatch_workspace(&self, workspace_id: i32) -> Result<(), ServiceError> {
        let reply = self.query(&format!(
            "dispatch hl.dsp.focus({{ workspace = {workspace_id} }})"
        ))?;
        check_ok_reply(&reply)
    }

    /// Dispatches `hl.dsp.exec_cmd(<command>)` to Hyprland so spawned apps inherit the nested
    /// compositor env.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if Hyprland cannot be reached or rejects the dispatch.
    pub fn dispatch_exec(&self, command: &str) -> Result<(), ServiceError> {
        let quoted = lua_quote_string(command);
        let reply = self.query(&format!("dispatch hl.dsp.exec_cmd({quoted})"))?;
        check_ok_reply(&reply)
    }

    /// Asks Hyprland to reload its configuration.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if Hyprland cannot be reached or rejects the reload.
    pub fn reload(&self) -> Result<(), ServiceError> {
        let reply = self.query("reload")?;
        check_ok_reply(&reply)
    }

    /// Spawns a background thread streaming Hyprland's `.socket2.sock` event feed and invoking
    /// `on_event` whenever workspace, window, monitor, or config state changes.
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
                            let _ = stream.set_read_timeout(Some(EVENT_READ_TIMEOUT));
                            let mut reader = BufReader::new(stream);
                            let mut line = String::new();
                            while running.load(Ordering::Acquire) {
                                line.clear();
                                match reader.read_line(&mut line) {
                                    Ok(0) => break, // compositor closed stream (e.g. exit/reload)
                                    Ok(_) => {
                                        if is_relevant_event(&line) {
                                            on_event();
                                        }
                                    }
                                    Err(err)
                                        if matches!(
                                            err.kind(),
                                            std::io::ErrorKind::WouldBlock
                                                | std::io::ErrorKind::TimedOut
                                        ) => {}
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

fn check_ok_reply(reply: &str) -> Result<(), ServiceError> {
    let trimmed = reply.trim();
    if trimmed == "ok" || trimmed.is_empty() {
        Ok(())
    } else {
        Err(ServiceError::HyprlandReply(trimmed.to_owned()))
    }
}

fn lua_quote_string(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 2);
    out.push('"');
    for ch in input.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                for byte in c.to_string().as_bytes() {
                    use std::fmt::Write as _;
                    let _ = write!(out, "\\{byte:03}");
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Returns `true` when a raw Hyprland `.socket2.sock` event line affects shell UI state.
#[must_use]
pub fn is_relevant_event(line: &str) -> bool {
    let Some((event_name, _)) = line.split_once(">>") else {
        return false;
    };
    matches!(
        event_name,
        "workspace"
            | "workspacev2"
            | "focusedmon"
            | "focusedmonv2"
            | "activewindow"
            | "activewindowv2"
            | "createworkspace"
            | "createworkspacev2"
            | "destroyworkspace"
            | "destroyworkspacev2"
            | "moveworkspace"
            | "moveworkspacev2"
            | "renameworkspace"
            | "openwindow"
            | "closewindow"
            | "movewindow"
            | "movewindowv2"
            | "windowtitle"
            | "windowtitlev2"
            | "monitoradded"
            | "monitoraddedv2"
            | "monitorremoved"
            | "configreloaded"
    )
}

#[derive(Deserialize)]
struct RawWorkspace {
    id: i32,
    name: String,
    #[serde(default)]
    windows: u32,
    #[serde(default)]
    monitor: String,
}

#[derive(Deserialize)]
struct RawActiveWorkspace {
    id: i32,
}

#[derive(Deserialize)]
struct RawWindowWorkspace {
    id: i32,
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
    id: i32,
    name: String,
    width: u32,
    height: u32,
    #[serde(default = "default_scale")]
    scale: f32,
    #[serde(rename = "activeWorkspace")]
    active_workspace: Option<RawActiveWorkspace>,
    #[serde(default)]
    focused: bool,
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
