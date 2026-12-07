//! JSON-line Unix domain socket IPC between the `runeshell` CLI and the warm shell daemon,
//! plus a zero-dependency systemd `sd_notify` readiness helper.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixDatagram, UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub mod omarchy_compat;

pub use omarchy_compat::{
    DEFAULT_OMARCHY_PATH, MAX_FRAME_BYTES, OmarchyCompatClient, OmarchyCompatError,
    OmarchyCompatReply, OmarchyCompatRequest, OmarchyCompatServer, RECORD_SEPARATOR,
    UNIT_SEPARATOR, default_omarchy_compat_socket_path, encode_reply, encode_request, md5_digest,
    md5_hex, omarchy_compat_socket_path, parse_reply_frame, parse_request_frame, read_frame,
};

#[cfg(test)]
mod tests;

const SOCKET_NAME: &str = "runeshell.sock";
const SOCKET_ENV: &str = "RUNESHELL_SOCKET";
const IO_TIMEOUT: Duration = Duration::from_secs(2);

/// Errors emitted by IPC client and server operations.
#[derive(Debug, Error)]
pub enum IpcError {
    #[error("failed to bind IPC socket at {path}: {source}")]
    Bind {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("daemon is not reachable at {path}: {source}")]
    Connect {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("IPC I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("IPC protocol serialization error: {0}")]
    Json(#[from] serde_json::Error),
}

/// Command sent from the CLI (or Hyprland keybindings) to the running `runeshell` daemon.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "kebab-case")]
pub enum Request {
    /// Health check.
    Ping,
    /// List registered shell surfaces and their visibility state.
    List,
    /// Return a structured JSON snapshot of the shell runtime and compositor state.
    Status,
    /// Show a registered shell surface by id.
    Show { id: String },
    /// Hide a registered shell surface by id.
    Hide { id: String },
    /// Toggle a registered shell surface by id.
    Toggle { id: String },
    /// Quickshell-style IPC dispatch to a target component (`runeshell ipc call <target> <action>`).
    Dispatch {
        target: String,
        action: String,
        #[serde(default)]
        args: Vec<String>,
    },
    /// Reload live theme and compositor state.
    Reload,
    /// Shut down the shell daemon cleanly.
    Quit,
}

/// Reply returned by the daemon for a single [`Request`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "kebab-case")]
pub enum Response {
    Ok {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        data: Option<serde_json::Value>,
    },
    Err {
        message: String,
    },
}

impl Response {
    /// Creates an affirmative response with a short human-readable status message.
    #[must_use]
    pub fn ok(message: impl Into<String>) -> Self {
        Self::Ok {
            message: Some(message.into()),
            data: None,
        }
    }

    /// Creates an affirmative response carrying structured JSON data.
    #[must_use]
    pub fn ok_data(message: impl Into<String>, data: serde_json::Value) -> Self {
        Self::Ok {
            message: Some(message.into()),
            data: Some(data),
        }
    }

    /// Creates an error response.
    #[must_use]
    pub fn err(message: impl Into<String>) -> Self {
        Self::Err {
            message: message.into(),
        }
    }
}

/// Resolves the default IPC socket path, honoring `RUNESHELL_SOCKET` before `$XDG_RUNTIME_DIR`.
#[must_use]
pub fn default_socket_path() -> PathBuf {
    if let Some(explicit) = std::env::var_os(SOCKET_ENV).filter(|v| !v.is_empty()) {
        return PathBuf::from(explicit);
    }
    if let Some(runtime_dir) = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(runtime_dir).join(SOCKET_NAME);
    }
    PathBuf::from("/tmp").join(SOCKET_NAME)
}

/// Binds a Unix domain socket listener, cleaning up stale unowned sockets first.
///
/// # Errors
/// Returns [`IpcError::Bind`] if the parent directory cannot be created or the socket cannot bind.
pub fn bind_listener(path: &Path) -> Result<UnixListener, IpcError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|source| IpcError::Bind {
            path: path.to_path_buf(),
            source,
        })?;
    }
    if path.exists() {
        // Refuse to clobber a live daemon socket; remove only stale leftovers.
        if UnixStream::connect(path).is_ok() {
            return Err(IpcError::Bind {
                path: path.to_path_buf(),
                source: std::io::Error::new(
                    std::io::ErrorKind::AddrInUse,
                    "another runeshell daemon is already listening on this socket",
                ),
            });
        }
        let _ = fs::remove_file(path);
    }
    UnixListener::bind(path).map_err(|source| IpcError::Bind {
        path: path.to_path_buf(),
        source,
    })
}

/// Sends a single [`Request`] to the running daemon and awaits its [`Response`].
///
/// # Errors
/// Returns an [`IpcError`] if connecting, writing, or decoding fails.
pub fn send_request(path: &Path, request: &Request) -> Result<Response, IpcError> {
    let mut stream = UnixStream::connect(path).map_err(|source| IpcError::Connect {
        path: path.to_path_buf(),
        source,
    })?;
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));

    let mut payload = serde_json::to_string(request)?;
    payload.push('\n');
    stream.write_all(payload.as_bytes())?;
    stream.flush()?;

    let mut line = String::new();
    let mut reader = BufReader::new(stream);
    reader.read_line(&mut line)?;
    Ok(serde_json::from_str(line.trim())?)
}

/// Reads a single JSON-line [`Request`] from an accepted client stream.
///
/// # Errors
/// Returns an [`IpcError`] if reading or JSON decoding fails.
pub fn read_request(stream: &UnixStream) -> Result<Request, IpcError> {
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let mut line = String::new();
    let mut reader = BufReader::new(stream);
    reader.read_line(&mut line)?;
    Ok(serde_json::from_str(line.trim())?)
}

/// Writes a single JSON-line [`Response`] to a client stream.
///
/// # Errors
/// Returns an [`IpcError`] if JSON encoding or writing fails.
pub fn write_response(stream: &mut UnixStream, response: &Response) -> Result<(), IpcError> {
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
    let mut payload = serde_json::to_string(response)?;
    payload.push('\n');
    stream.write_all(payload.as_bytes())?;
    stream.flush()?;
    Ok(())
}

/// Notifies systemd (`NOTIFY_SOCKET`) that the shell daemon is ready.
pub fn sd_notify_ready(status: &str) {
    let msg = format!("READY=1\nSTATUS={status}");
    sd_notify(&msg);
}

/// Notifies systemd (`NOTIFY_SOCKET`) that the shell daemon is shutting down.
pub fn sd_notify_stopping() {
    sd_notify("STOPPING=1");
}

fn sd_notify(payload: &str) {
    let Some(raw) = std::env::var_os("NOTIFY_SOCKET").filter(|v| !v.is_empty()) else {
        return;
    };
    let path = PathBuf::from(raw);
    if let Ok(sock) = UnixDatagram::unbound() {
        let _ = sock.send_to(payload.as_bytes(), path);
    }
}
