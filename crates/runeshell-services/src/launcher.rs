//! Zero-fork Unix domain socket client for `../startmenu-concept` (`omarchy-startmenu`).
//!
//! Speaks `startmenu-ipc`'s JSON-line protocol directly over `RUNESHELL_LAUNCHER_SOCKET` so a
//! nested development Hyprland instance can host its own warm `omarchy-startmenu` daemon without
//! touching any host `$XDG_RUNTIME_DIR/omarchy-startmenu.sock`.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::ServiceError;

#[cfg(test)]
mod tests;

const SOCKET_ENV: &str = "RUNESHELL_LAUNCHER_SOCKET";
const BIN_ENV: &str = "RUNESHELL_LAUNCHER_BIN";
const IO_TIMEOUT: Duration = Duration::from_secs(2);

/// Observable launcher integration status exposed to shell components.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LauncherSnapshot {
    /// Whether either a live launcher socket or binary is configured/discovered.
    pub available: bool,
    /// Whether the warm `omarchy-startmenu` daemon responded to `ping` on its IPC socket.
    pub daemon_ready: bool,
    /// Display name of the launcher backend.
    pub name: String,
    /// Short basename of the active IPC socket, when configured.
    pub socket_label: Option<String>,
}

impl LauncherSnapshot {
    /// Snapshot used when no launcher socket or binary is present.
    #[must_use]
    pub fn unavailable() -> Self {
        Self {
            available: false,
            daemon_ready: false,
            name: "omarchy-startmenu".to_owned(),
            socket_label: None,
        }
    }
}

#[derive(Serialize)]
#[serde(tag = "cmd", rename_all = "kebab-case")]
enum StartmenuRequest<'a> {
    Toggle { route: &'a str },
    Summon { route: &'a str },
    Close,
    Refresh,
    Ping,
    Settings,
    Quit,
}

#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "kebab-case")]
enum StartmenuResponse {
    Ok {
        #[serde(default)]
        message: Option<String>,
    },
    Err {
        message: String,
    },
}

/// Direct client for the `../startmenu-concept` (`omarchy-startmenu`) launcher daemon.
#[derive(Clone, Debug)]
pub struct LauncherClient {
    socket_path: Option<PathBuf>,
    isolated_socket: bool,
    binary_path: Option<PathBuf>,
}

impl LauncherClient {
    /// Discovers the launcher IPC socket and binary from environment variables (`RUNESHELL_LAUNCHER_SOCKET`,
    /// `RUNESHELL_LAUNCHER_BIN`) or sibling `../startmenu-concept` build artifacts.
    #[must_use]
    pub fn discover() -> Self {
        let explicit_socket = std::env::var_os(SOCKET_ENV)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        let isolated_socket = explicit_socket.is_some();
        let socket_path = explicit_socket.or_else(default_startmenu_socket);
        let binary_path = discover_binary();

        Self {
            socket_path,
            isolated_socket,
            binary_path,
        }
    }

    /// Creates a client pointing at explicit paths (for deterministic tests).
    #[must_use]
    pub fn from_paths(
        socket_path: Option<PathBuf>,
        isolated_socket: bool,
        binary_path: Option<PathBuf>,
    ) -> Self {
        Self {
            socket_path,
            isolated_socket,
            binary_path,
        }
    }

    /// Probes whether the launcher daemon is reachable and returns a [`LauncherSnapshot`].
    #[must_use]
    pub fn snapshot(&self) -> LauncherSnapshot {
        let daemon_ready = self.ping().is_ok();
        let socket_label = self
            .socket_path
            .as_deref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned());
        LauncherSnapshot {
            available: daemon_ready || self.binary_path.is_some(),
            daemon_ready,
            name: "omarchy-startmenu".to_owned(),
            socket_label,
        }
    }

    /// Checks whether the `omarchy-startmenu` daemon is alive on its IPC socket.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if no socket is configured or the daemon is unreachable.
    pub fn ping(&self) -> Result<(), ServiceError> {
        self.send(&StartmenuRequest::Ping).map(|_| ())
    }

    /// Toggles the launcher at `route` (e.g. `"root"` or `"apps"`).
    ///
    /// Uses the warm daemon socket when reachable, and falls back to launching
    /// `omarchy-startmenu preview <route>` when running outside a daemonized session.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if neither the daemon socket nor the binary is usable.
    pub fn toggle(&self, route: &str) -> Result<String, ServiceError> {
        let normalized = if route.trim().is_empty() {
            "root"
        } else {
            route.trim()
        };
        if let Ok(reply) = self.send(&StartmenuRequest::Toggle { route: normalized }) {
            return Ok(reply.unwrap_or_else(|| "toggled".to_owned()));
        }
        self.spawn_preview(normalized)?;
        Ok(format!("launched preview ({normalized})"))
    }

    /// Opens the launcher at `route` via the warm daemon socket.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if the daemon cannot be reached.
    pub fn summon(&self, route: &str) -> Result<String, ServiceError> {
        let normalized = if route.trim().is_empty() {
            "root"
        } else {
            route.trim()
        };
        let reply = self.send(&StartmenuRequest::Summon { route: normalized })?;
        Ok(reply.unwrap_or_else(|| "opened".to_owned()))
    }

    /// Closes the launcher overlay if currently shown.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if the daemon cannot be reached.
    pub fn close(&self) -> Result<(), ServiceError> {
        self.send(&StartmenuRequest::Close).map(|_| ())
    }

    /// Asks the launcher daemon to reload its Omarchy menu sources and active theme.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if the daemon cannot be reached.
    pub fn refresh(&self) -> Result<(), ServiceError> {
        self.send(&StartmenuRequest::Refresh).map(|_| ())
    }

    /// Opens the `omarchy-startmenu` Settings window (via the daemon if running, otherwise
    /// standalone).
    ///
    /// # Errors
    /// Returns [`ServiceError`] if neither the daemon nor binary can open Settings.
    pub fn open_settings(&self) -> Result<(), ServiceError> {
        if self.send(&StartmenuRequest::Settings).is_ok() {
            return Ok(());
        }
        let Some(bin) = &self.binary_path else {
            return Err(ServiceError::LauncherUnavailable);
        };
        Command::new(bin)
            .arg("settings")
            .arg("--standalone")
            .spawn()?;
        Ok(())
    }

    /// Shuts down the launcher daemon if and only if this client targets an isolated dev socket
    /// (`RUNESHELL_LAUNCHER_SOCKET`), leaving any host systemd service untouched.
    pub fn quit_if_isolated(&self) {
        if self.isolated_socket {
            let _ = self.send(&StartmenuRequest::Quit);
        }
    }

    fn spawn_preview(&self, route: &str) -> Result<(), ServiceError> {
        let Some(bin) = &self.binary_path else {
            return Err(ServiceError::LauncherUnavailable);
        };
        Command::new(bin).arg("preview").arg(route).spawn()?;
        Ok(())
    }

    fn send(&self, request: &StartmenuRequest<'_>) -> Result<Option<String>, ServiceError> {
        let Some(path) = &self.socket_path else {
            return Err(ServiceError::LauncherUnavailable);
        };
        send_json_line(path, request)
    }
}

fn send_json_line(
    path: &Path,
    request: &StartmenuRequest<'_>,
) -> Result<Option<String>, ServiceError> {
    let mut stream = UnixStream::connect(path)?;
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));

    let mut payload = serde_json::to_string(request)
        .map_err(|err| ServiceError::LauncherReply(err.to_string()))?;
    payload.push('\n');
    stream.write_all(payload.as_bytes())?;
    stream.flush()?;

    let mut line = String::new();
    let mut reader = BufReader::new(stream);
    reader.read_line(&mut line)?;

    let reply: StartmenuResponse = serde_json::from_str(line.trim())
        .map_err(|err| ServiceError::LauncherReply(err.to_string()))?;
    match reply {
        StartmenuResponse::Ok { message } => Ok(message),
        StartmenuResponse::Err { message } => Err(ServiceError::LauncherReply(message)),
    }
}

fn default_startmenu_socket() -> Option<PathBuf> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty())?;
    let candidate = PathBuf::from(runtime).join("omarchy-startmenu.sock");
    candidate.exists().then_some(candidate)
}

fn discover_binary() -> Option<PathBuf> {
    if let Some(explicit) = std::env::var_os(BIN_ENV).filter(|v| !v.is_empty()) {
        let p = PathBuf::from(explicit);
        if p.is_file() {
            return Some(p);
        }
    }

    if let Ok(cwd) = std::env::current_dir() {
        for rel in [
            "../startmenu-concept/target/release/omarchy-startmenu",
            "../startmenu-concept/target/debug/omarchy-startmenu",
        ] {
            let candidate = cwd.join(rel);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    let path_var = std::env::var_os("PATH")?;
    std::env::split_paths(&path_var)
        .map(|dir| dir.join("omarchy-startmenu"))
        .find(|p| p.is_file())
}
