//! Fast Unix domain socket compatibility protocol spoken by `/usr/bin/omarchy-shell`.
//!
//! Wire format:
//! - Request: positional fields (`target`, `method`, `args...`) separated by ASCII Unit Separator
//!   (`0x1f`) and terminated by ASCII Record Separator (`0x1e`), e.g. `shell\x1fping\x1e`.
//! - Reply (handled): `OK\x1f<stdout>\x1e` (empty stdout is `OK\x1f\x1e`).
//! - Reply (unhandled / unknown target, method, or arity): `SKIP\x1e`.
//!
//! Socket path derivation:
//! `${XDG_RUNTIME_DIR}/omarchy-shell-<first 16 lowercase hex chars of md5("${OMARCHY_PATH}/shell\n${WAYLAND_DISPLAY}")>.sock`

use std::fmt::Write as _;
use std::fs;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::Shutdown;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use thiserror::Error;
use tokio::sync::oneshot;

/// ASCII Unit Separator (`0x1f`) delimiting fields within a frame.
pub const UNIT_SEPARATOR: u8 = 0x1f;
/// ASCII Record Separator (`0x1e`) terminating a request or reply frame.
pub const RECORD_SEPARATOR: u8 = 0x1e;
/// Maximum allowed wire frame payload size (excluding the trailing `0x1e`), capped at 1 MiB.
pub const MAX_FRAME_BYTES: usize = 1024 * 1024;
/// Default `OMARCHY_PATH` used when the environment variable is unset or empty.
pub const DEFAULT_OMARCHY_PATH: &str = "/usr/share/omarchy";

const DEFAULT_IO_TIMEOUT: Duration = Duration::from_secs(2);
const ACCEPT_ERROR_BACKOFF: Duration = Duration::from_millis(50);
const MAX_CONCURRENT_CONNECTIONS: usize = 64;

/// Errors emitted by the `omarchy-shell` compatibility socket server, client, or framing codec.
#[derive(Debug, Error)]
pub enum OmarchyCompatError {
    /// Another live process is actively listening on the target socket path.
    #[error("omarchy-shell compatibility socket at {path} is already owned by a live process")]
    AlreadyInUse { path: PathBuf },
    /// Failed to prepare, bind, or set permissions on the listener socket.
    #[error("failed to bind omarchy-shell compatibility socket at {path}: {source}")]
    Bind {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    /// Failed to connect to a compatibility socket.
    #[error("failed to connect to omarchy-shell compatibility socket at {path}: {source}")]
    Connect {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    /// Underlying I/O error during socket read/write.
    #[error("omarchy-shell compatibility IPC I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// Frame exceeded the configured byte ceiling before a record separator arrived.
    #[error("omarchy-shell compatibility IPC frame exceeded {limit} bytes")]
    FrameTooLarge { limit: usize },
    /// Stream reached EOF before the terminating `0x1e` record separator.
    #[error("omarchy-shell compatibility IPC frame truncated before record separator")]
    TruncatedFrame,
    /// Wire frame contained invalid UTF-8 bytes.
    #[error("omarchy-shell compatibility IPC frame contained invalid UTF-8: {0}")]
    InvalidUtf8(#[from] std::string::FromUtf8Error),
    /// Request had missing fields or forbidden delimiter characters.
    #[error("invalid omarchy-shell compatibility request: {0}")]
    InvalidRequest(String),
    /// Reply did not conform to `OK\x1f...\x1e` or `SKIP\x1e`.
    #[error("invalid omarchy-shell compatibility reply: {0}")]
    InvalidReply(String),
}

/// Decoded `omarchy-shell` IPC request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OmarchyCompatRequest {
    pub target: String,
    pub method: String,
    pub args: Vec<String>,
}

impl OmarchyCompatRequest {
    /// Creates a new request from target, method, and positional arguments.
    #[must_use]
    pub fn new(target: impl Into<String>, method: impl Into<String>, args: Vec<String>) -> Self {
        Self {
            target: target.into(),
            method: method.into(),
            args,
        }
    }
}

/// Reply returned to `/usr/bin/omarchy-shell`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OmarchyCompatReply {
    /// Request was handled; payload is written verbatim to `omarchy-shell` stdout.
    Ok(String),
    /// Request was not handled (unknown target, unknown method, or wrong arity).
    Skip,
}

impl OmarchyCompatReply {
    /// Convenience constructor for [`Self::Ok`].
    #[must_use]
    pub fn ok(output: impl Into<String>) -> Self {
        Self::Ok(output.into())
    }

    /// Convenience constructor for an empty affirmative reply (`OK\x1f\x1e`).
    #[must_use]
    pub fn ok_empty() -> Self {
        Self::Ok(String::new())
    }
}

// ---------------------------------------------------------------------------
// Pure-Rust RFC 1321 MD5 (zero external dependencies)
// ---------------------------------------------------------------------------

const MD5_SHIFTS: [u32; 64] = [
    7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9,
    14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10, 15,
    21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
];

const MD5_K: [u32; 64] = [
    0xd76a_a478,
    0xe8c7_b756,
    0x2420_70db,
    0xc1bd_ceee,
    0xf57c_0faf,
    0x4787_c62a,
    0xa830_4613,
    0xfd46_9501,
    0x6980_98d8,
    0x8b44_f7af,
    0xffff_5bb1,
    0x895c_d7be,
    0x6b90_1122,
    0xfd98_7193,
    0xa679_438e,
    0x49b4_0821,
    0xf61e_2562,
    0xc040_b340,
    0x265e_5a51,
    0xe9b6_c7aa,
    0xd62f_105d,
    0x0244_1453,
    0xd8a1_e681,
    0xe7d3_fbc8,
    0x21e1_cde6,
    0xc337_07d6,
    0xf4d5_0d87,
    0x455a_14ed,
    0xa9e3_e905,
    0xfcef_a3f8,
    0x676f_02d9,
    0x8d2a_4c8a,
    0xfffa_3942,
    0x8771_f681,
    0x6d9d_6122,
    0xfde5_380c,
    0xa4be_ea44,
    0x4bde_cfa9,
    0xf6bb_4b60,
    0xbebf_bc70,
    0x289b_7ec6,
    0xeaa1_27fa,
    0xd4ef_3085,
    0x0488_1d05,
    0xd9d4_d039,
    0xe6db_99e5,
    0x1fa2_7cf8,
    0xc4ac_5665,
    0xf429_2244,
    0x432a_ff97,
    0xab94_23a7,
    0xfc93_a039,
    0x655b_59c3,
    0x8f0c_cc92,
    0xffef_f47d,
    0x8584_5dd1,
    0x6fa8_7e4f,
    0xfe2c_e6e0,
    0xa301_4314,
    0x4e08_11a1,
    0xf753_7e82,
    0xbd3a_f235,
    0x2ad7_d2bb,
    0xeb86_d391,
];

/// Computes the raw 16-byte RFC 1321 MD5 digest of `input`.
///
/// Used solely for deriving the deterministic `omarchy-shell-<md5[:16]>.sock` filename.
#[must_use]
pub fn md5_digest(input: &[u8]) -> [u8; 16] {
    let mut a0: u32 = 0x6745_2301;
    let mut b0: u32 = 0xefcd_ab89;
    let mut c0: u32 = 0x98ba_dcfe;
    let mut d0: u32 = 0x1032_5476;

    let bit_len = (input.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity((input.len() + 9).next_multiple_of(64));
    padded.extend_from_slice(input);
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0x00);
    }
    padded.extend_from_slice(&bit_len.to_le_bytes());

    for chunk in padded.as_chunks::<64>().0 {
        let mut words = [0u32; 16];
        for (idx, word) in words.iter_mut().enumerate() {
            let offset = idx * 4;
            *word = u32::from_le_bytes([
                chunk[offset],
                chunk[offset + 1],
                chunk[offset + 2],
                chunk[offset + 3],
            ]);
        }

        let mut a = a0;
        let mut b = b0;
        let mut c = c0;
        let mut d = d0;

        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | (!b & d), i),
                16..=31 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };

            let sum = a
                .wrapping_add(f)
                .wrapping_add(MD5_K[i])
                .wrapping_add(words[g]);
            let next_a = d;
            d = c;
            c = b;
            b = b.wrapping_add(sum.rotate_left(MD5_SHIFTS[i]));
            a = next_a;
        }

        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }

    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&a0.to_le_bytes());
    out[4..8].copy_from_slice(&b0.to_le_bytes());
    out[8..12].copy_from_slice(&c0.to_le_bytes());
    out[12..16].copy_from_slice(&d0.to_le_bytes());
    out
}

/// Computes the 32-character lowercase hexadecimal RFC 1321 MD5 digest of `input`.
#[must_use]
pub fn md5_hex(input: &[u8]) -> String {
    let digest = md5_digest(input);
    let mut out = String::with_capacity(32);
    for byte in digest {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

// ---------------------------------------------------------------------------
// Socket path derivation
// ---------------------------------------------------------------------------

/// Computes the exact Unix socket path that `/usr/bin/omarchy-shell` probes for a given
/// `(runtime_dir, omarchy_path, wayland_display)` tuple.
///
/// Matches:
/// `printf '%s\n%s' "$OMARCHY_PATH/shell" "$WAYLAND_DISPLAY" | md5sum` (first 16 hex chars).
#[must_use]
pub fn omarchy_compat_socket_path(
    runtime_dir: &Path,
    omarchy_path: &Path,
    wayland_display: &str,
) -> PathBuf {
    let shell_dir = omarchy_path.join("shell");
    let shell_bytes = shell_dir.as_os_str().as_encoded_bytes();
    let mut key = Vec::with_capacity(shell_bytes.len() + 1 + wayland_display.len());
    key.extend_from_slice(shell_bytes);
    key.push(b'\n');
    key.extend_from_slice(wayland_display.as_bytes());

    let digest = md5_hex(&key);
    runtime_dir.join(format!("omarchy-shell-{}.sock", &digest[..16]))
}

/// Resolves the default `omarchy-shell` compatibility socket path from process environment
/// variables (`XDG_RUNTIME_DIR`, optional `OMARCHY_PATH` defaulting to `/usr/share/omarchy`,
/// and `WAYLAND_DISPLAY`).
///
/// Returns `None` if `XDG_RUNTIME_DIR` or `WAYLAND_DISPLAY` is unset or empty.
#[must_use]
pub fn default_omarchy_compat_socket_path() -> Option<PathBuf> {
    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)?;
    let wayland_display = std::env::var("WAYLAND_DISPLAY")
        .ok()
        .filter(|v| !v.is_empty())?;
    let omarchy_path = std::env::var_os("OMARCHY_PATH")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_OMARCHY_PATH));

    Some(omarchy_compat_socket_path(
        &runtime_dir,
        &omarchy_path,
        &wayland_display,
    ))
}

// ---------------------------------------------------------------------------
// Wire framing codec
// ---------------------------------------------------------------------------

fn validate_wire_field(field: &str, label: &str) -> Result<(), OmarchyCompatError> {
    if field
        .as_bytes()
        .iter()
        .any(|&b| b == UNIT_SEPARATOR || b == RECORD_SEPARATOR)
    {
        return Err(OmarchyCompatError::InvalidRequest(format!(
            "{label} must not contain 0x1e or 0x1f separator bytes"
        )));
    }
    Ok(())
}

/// Encodes an `omarchy-shell` request into `<target>\x1f<method>[\x1f<arg>...]\x1e`.
///
/// # Errors
/// Returns [`OmarchyCompatError::InvalidRequest`] if `target` or `method` is empty or any field
/// contains `0x1e` / `0x1f`, or [`OmarchyCompatError::FrameTooLarge`] if the payload exceeds
/// [`MAX_FRAME_BYTES`].
pub fn encode_request(
    target: &str,
    method: &str,
    args: &[&str],
) -> Result<Vec<u8>, OmarchyCompatError> {
    if target.is_empty() {
        return Err(OmarchyCompatError::InvalidRequest(
            "target must not be empty".to_owned(),
        ));
    }
    if method.is_empty() {
        return Err(OmarchyCompatError::InvalidRequest(
            "method must not be empty".to_owned(),
        ));
    }
    validate_wire_field(target, "target")?;
    validate_wire_field(method, "method")?;
    for arg in args {
        validate_wire_field(arg, "argument")?;
    }

    let payload_len =
        target.len() + 1 + method.len() + args.iter().map(|arg| 1 + arg.len()).sum::<usize>();
    if payload_len > MAX_FRAME_BYTES {
        return Err(OmarchyCompatError::FrameTooLarge {
            limit: MAX_FRAME_BYTES,
        });
    }

    let mut frame = Vec::with_capacity(payload_len + 1);
    frame.extend_from_slice(target.as_bytes());
    frame.push(UNIT_SEPARATOR);
    frame.extend_from_slice(method.as_bytes());
    for arg in args {
        frame.push(UNIT_SEPARATOR);
        frame.extend_from_slice(arg.as_bytes());
    }
    frame.push(RECORD_SEPARATOR);
    Ok(frame)
}

/// Parses a single request frame (with the trailing `0x1e` already stripped).
///
/// # Errors
/// Returns [`OmarchyCompatError::InvalidUtf8`] on invalid UTF-8 or
/// [`OmarchyCompatError::InvalidRequest`] if fewer than two fields are present or target/method is
/// empty.
pub fn parse_request_frame(
    frame_without_rs: &[u8],
) -> Result<OmarchyCompatRequest, OmarchyCompatError> {
    let text = String::from_utf8(frame_without_rs.to_vec())?;
    let mut parts = text.split(char::from(UNIT_SEPARATOR));
    let target = parts.next().unwrap_or_default();
    let Some(method) = parts.next() else {
        return Err(OmarchyCompatError::InvalidRequest(
            "request must contain at least target and method".to_owned(),
        ));
    };
    if target.is_empty() || method.is_empty() {
        return Err(OmarchyCompatError::InvalidRequest(
            "target and method must not be empty".to_owned(),
        ));
    }
    let args = parts.map(str::to_owned).collect();
    Ok(OmarchyCompatRequest {
        target: target.to_owned(),
        method: method.to_owned(),
        args,
    })
}

/// Encodes an [`OmarchyCompatReply`] onto the wire (`OK\x1f<output>\x1e` or `SKIP\x1e`).
///
/// Any embedded `0x1e` (`RECORD_SEPARATOR`) bytes in `output` are stripped so they cannot
/// prematurely truncate the frame on `/usr/bin/omarchy-shell`. `0x1f` (`UNIT_SEPARATOR`) bytes
/// within `output` are preserved verbatim.
#[must_use]
pub fn encode_reply(reply: &OmarchyCompatReply) -> Vec<u8> {
    match reply {
        OmarchyCompatReply::Ok(output) => {
            let mut buf = Vec::with_capacity(4 + output.len());
            buf.extend_from_slice(b"OK");
            buf.push(UNIT_SEPARATOR);
            buf.extend(
                output
                    .as_bytes()
                    .iter()
                    .copied()
                    .filter(|&byte| byte != RECORD_SEPARATOR),
            );
            buf.push(RECORD_SEPARATOR);
            buf
        }
        OmarchyCompatReply::Skip => {
            let mut buf = Vec::with_capacity(5);
            buf.extend_from_slice(b"SKIP");
            buf.push(RECORD_SEPARATOR);
            buf
        }
    }
}

/// Parses a single reply frame (with the trailing `0x1e` already stripped).
///
/// # Errors
/// Returns [`OmarchyCompatError::InvalidUtf8`] or [`OmarchyCompatError::InvalidReply`].
pub fn parse_reply_frame(
    frame_without_rs: &[u8],
) -> Result<OmarchyCompatReply, OmarchyCompatError> {
    if frame_without_rs == b"SKIP" {
        return Ok(OmarchyCompatReply::Skip);
    }
    if let Some(rest) = frame_without_rs.strip_prefix(&[b'O', b'K', UNIT_SEPARATOR]) {
        let output = String::from_utf8(rest.to_vec())?;
        return Ok(OmarchyCompatReply::Ok(output));
    }
    Err(OmarchyCompatError::InvalidReply(
        String::from_utf8_lossy(frame_without_rs).into_owned(),
    ))
}

/// Reads a single `0x1e`-terminated frame from `reader`, returning the payload bytes without the
/// trailing `0x1e` terminator.
///
/// Guards against oversized payloads (`max_bytes`) and premature EOF without `0x1e`.
///
/// # Errors
/// Returns [`OmarchyCompatError::FrameTooLarge`], [`OmarchyCompatError::TruncatedFrame`], or
/// [`OmarchyCompatError::Io`].
pub fn read_frame<R: Read>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<Vec<u8>, OmarchyCompatError> {
    let mut limited = BufReader::new(reader.take((max_bytes as u64).saturating_add(1)));
    let mut buf = Vec::new();
    let n = limited.read_until(RECORD_SEPARATOR, &mut buf)?;
    if n == 0 {
        return Err(OmarchyCompatError::TruncatedFrame);
    }
    if buf.last() == Some(&RECORD_SEPARATOR) {
        buf.pop();
        if buf.len() > max_bytes {
            return Err(OmarchyCompatError::FrameTooLarge { limit: max_bytes });
        }
        return Ok(buf);
    }
    if buf.len() > max_bytes {
        return Err(OmarchyCompatError::FrameTooLarge { limit: max_bytes });
    }
    Err(OmarchyCompatError::TruncatedFrame)
}

// ---------------------------------------------------------------------------
// Unix socket server & client
// ---------------------------------------------------------------------------

type CompatHandler = Arc<dyn Fn(OmarchyCompatRequest) -> OmarchyCompatReply + Send + Sync>;

/// Unix domain socket server implementing the `/usr/bin/omarchy-shell` fast IPC protocol.
///
/// Key guarantees:
/// - Refuses to clobber a socket owned by a live process ([`OmarchyCompatError::AlreadyInUse`]).
/// - Removes stale sockets (`ECONNREFUSED`) before binding with `0o600` permissions.
/// - Handles concurrent client connections with bounded timeouts and thread concurrency.
/// - Cleanly shuts down and unlinks the socket on [`Drop`], only if it still owns the bound inode.
pub struct OmarchyCompatServer {
    path: PathBuf,
    inode: (u64, u64),
    shutdown_tx: Option<oneshot::Sender<()>>,
    accept_thread: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for OmarchyCompatServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OmarchyCompatServer")
            .field("path", &self.path)
            .field("inode", &self.inode)
            .field("running", &self.shutdown_tx.is_some())
            .finish()
    }
}

impl OmarchyCompatServer {
    /// Binds and starts the compatibility server at `path` with the default 2-second per-connection
    /// I/O timeout.
    ///
    /// # Errors
    /// Returns [`OmarchyCompatError::AlreadyInUse`] if a live process already owns `path`, or
    /// [`OmarchyCompatError::Bind`] if creating parent directories, binding, or setting `0o600`
    /// permissions fails.
    pub fn bind<F>(path: impl Into<PathBuf>, handler: F) -> Result<Self, OmarchyCompatError>
    where
        F: Fn(OmarchyCompatRequest) -> OmarchyCompatReply + Send + Sync + 'static,
    {
        Self::bind_with_timeout(path, DEFAULT_IO_TIMEOUT, handler)
    }

    /// Binds and starts the compatibility server at `path` with a custom per-connection I/O
    /// timeout.
    ///
    /// # Errors
    /// Returns [`OmarchyCompatError::AlreadyInUse`] or [`OmarchyCompatError::Bind`].
    pub fn bind_with_timeout<F>(
        path: impl Into<PathBuf>,
        io_timeout: Duration,
        handler: F,
    ) -> Result<Self, OmarchyCompatError>
    where
        F: Fn(OmarchyCompatRequest) -> OmarchyCompatReply + Send + Sync + 'static,
    {
        let path = path.into();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|source| OmarchyCompatError::Bind {
                path: path.clone(),
                source,
            })?;
        }

        let listener = bind_listener_without_clobbering(&path)?;

        if let Err(source) = fs::set_permissions(&path, fs::Permissions::from_mode(0o600)) {
            let _ = fs::remove_file(&path);
            return Err(OmarchyCompatError::Bind { path, source });
        }

        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(source) => {
                let _ = fs::remove_file(&path);
                return Err(OmarchyCompatError::Bind { path, source });
            }
        };
        let inode = (meta.dev(), meta.ino());

        let cleanup_owned = |p: &Path, expected: (u64, u64)| {
            if fs::symlink_metadata(p)
                .map(|m| (m.dev(), m.ino()) == expected)
                .unwrap_or(false)
            {
                let _ = fs::remove_file(p);
            }
        };

        if let Err(source) = listener.set_nonblocking(true) {
            cleanup_owned(&path, inode);
            return Err(OmarchyCompatError::Bind { path, source });
        }

        let rt = match tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .enable_time()
            .build()
        {
            Ok(rt) => rt,
            Err(source) => {
                cleanup_owned(&path, inode);
                return Err(OmarchyCompatError::Bind { path, source });
            }
        };

        let async_listener = {
            let _guard = rt.enter();
            match tokio::net::UnixListener::from_std(listener) {
                Ok(listener) => listener,
                Err(source) => {
                    cleanup_owned(&path, inode);
                    return Err(OmarchyCompatError::Bind { path, source });
                }
            }
        };

        let (shutdown_tx, shutdown_rx) = oneshot::channel();
        let handler: CompatHandler = Arc::new(handler);
        let active_connections = Arc::new(AtomicUsize::new(0));

        let accept_thread = thread::Builder::new()
            .name("omarchy-compat-ipc".to_owned())
            .spawn(move || {
                rt.block_on(accept_loop(
                    async_listener,
                    shutdown_rx,
                    io_timeout,
                    handler,
                    active_connections,
                ));
            })
            .map_err(|source| {
                cleanup_owned(&path, inode);
                OmarchyCompatError::Bind {
                    path: path.clone(),
                    source,
                }
            })?;

        Ok(Self {
            path,
            inode,
            shutdown_tx: Some(shutdown_tx),
            accept_thread: Some(accept_thread),
        })
    }

    /// Returns the filesystem path of the bound compatibility Unix socket.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns `true` if `self.path` still points to the exact `(dev, ino)` bound by this server.
    #[must_use]
    pub fn still_owns_socket(&self) -> bool {
        fs::symlink_metadata(&self.path)
            .map(|meta| (meta.dev(), meta.ino()) == self.inode)
            .unwrap_or(false)
    }
}

impl Drop for OmarchyCompatServer {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(handle) = self.accept_thread.take() {
            let _ = handle.join();
        }
        if self.still_owns_socket() {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn bind_listener_without_clobbering(path: &Path) -> Result<UnixListener, OmarchyCompatError> {
    match UnixListener::bind(path) {
        Ok(listener) => Ok(listener),
        Err(err) if err.kind() == ErrorKind::AddrInUse => {
            reclaim_stale_socket_if_dead(path)?;
            UnixListener::bind(path).map_err(|retry_err| {
                if retry_err.kind() == ErrorKind::AddrInUse {
                    OmarchyCompatError::AlreadyInUse {
                        path: path.to_path_buf(),
                    }
                } else {
                    OmarchyCompatError::Bind {
                        path: path.to_path_buf(),
                        source: retry_err,
                    }
                }
            })
        }
        Err(source) => Err(OmarchyCompatError::Bind {
            path: path.to_path_buf(),
            source,
        }),
    }
}

fn reclaim_stale_socket_if_dead(path: &Path) -> Result<(), OmarchyCompatError> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
        Err(source) => {
            return Err(OmarchyCompatError::Bind {
                path: path.to_path_buf(),
                source,
            });
        }
    };

    if !meta.file_type().is_socket() {
        return Err(OmarchyCompatError::Bind {
            path: path.to_path_buf(),
            source: std::io::Error::new(
                ErrorKind::AlreadyExists,
                "existing path is not a Unix domain socket",
            ),
        });
    }

    let stale_inode = (meta.dev(), meta.ino());

    match UnixStream::connect(path) {
        Ok(_) => Err(OmarchyCompatError::AlreadyInUse {
            path: path.to_path_buf(),
        }),
        Err(err)
            if matches!(
                err.kind(),
                ErrorKind::ConnectionRefused | ErrorKind::NotFound
            ) =>
        {
            // Re-verify the exact `(dev, ino)` before unlinking so a concurrent live owner that
            // replaced the socket between `connect()` and `remove_file()` is never clobbered.
            let current_inode = match fs::symlink_metadata(path) {
                Ok(current) => (current.dev(), current.ino()),
                Err(meta_err) if meta_err.kind() == ErrorKind::NotFound => return Ok(()),
                Err(source) => {
                    return Err(OmarchyCompatError::Bind {
                        path: path.to_path_buf(),
                        source,
                    });
                }
            };
            if current_inode != stale_inode {
                return Err(OmarchyCompatError::AlreadyInUse {
                    path: path.to_path_buf(),
                });
            }
            match fs::remove_file(path) {
                Ok(()) => Ok(()),
                Err(remove_err) if remove_err.kind() == ErrorKind::NotFound => Ok(()),
                Err(source) => Err(OmarchyCompatError::Bind {
                    path: path.to_path_buf(),
                    source,
                }),
            }
        }
        Err(err) if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
            Err(OmarchyCompatError::AlreadyInUse {
                path: path.to_path_buf(),
            })
        }
        Err(source) => Err(OmarchyCompatError::Bind {
            path: path.to_path_buf(),
            source,
        }),
    }
}

fn is_fatal_accept_error(err: &std::io::Error) -> bool {
    // EBADF (9), EINVAL (22), ENOTSOCK (88), EOPNOTSUPP (95) on Linux.
    matches!(err.raw_os_error(), Some(9 | 22 | 88 | 95))
}

async fn accept_loop(
    listener: tokio::net::UnixListener,
    mut shutdown_rx: oneshot::Receiver<()>,
    io_timeout: Duration,
    handler: CompatHandler,
    active_connections: Arc<AtomicUsize>,
) {
    loop {
        let stream = tokio::select! {
            biased;
            _ = &mut shutdown_rx => break,
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => stream,
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(err) if is_fatal_accept_error(&err) => break,
                Err(_) => {
                    tokio::select! {
                        biased;
                        _ = &mut shutdown_rx => break,
                        () = tokio::time::sleep(ACCEPT_ERROR_BACKOFF) => continue,
                    }
                }
            },
        };

        let Ok(std_stream) = stream.into_std() else {
            continue;
        };

        let prev = active_connections.fetch_add(1, Ordering::AcqRel);
        if prev >= MAX_CONCURRENT_CONNECTIONS {
            active_connections.fetch_sub(1, Ordering::AcqRel);
            let _ = std_stream.shutdown(Shutdown::Both);
            drop(std_stream);
            continue;
        }

        if std_stream.set_nonblocking(false).is_err() {
            active_connections.fetch_sub(1, Ordering::AcqRel);
            let _ = std_stream.shutdown(Shutdown::Both);
            continue;
        }

        let conn_handler = Arc::clone(&handler);
        let conn_counter = Arc::clone(&active_connections);
        let spawned = thread::Builder::new()
            .name("omarchy-compat-conn".to_owned())
            .spawn(move || {
                struct ActiveGuard(Arc<AtomicUsize>);
                impl Drop for ActiveGuard {
                    fn drop(&mut self) {
                        self.0.fetch_sub(1, Ordering::AcqRel);
                    }
                }
                let _guard = ActiveGuard(conn_counter);
                handle_connection(std_stream, io_timeout, &conn_handler);
            });

        if spawned.is_err() {
            active_connections.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

fn handle_connection(mut stream: UnixStream, io_timeout: Duration, handler: &CompatHandler) {
    let _ = stream.set_read_timeout(Some(io_timeout));
    let _ = stream.set_write_timeout(Some(io_timeout));

    let frame = match read_frame(&mut stream, MAX_FRAME_BYTES) {
        Ok(frame) => frame,
        Err(OmarchyCompatError::TruncatedFrame | OmarchyCompatError::FrameTooLarge { .. }) => {
            return;
        }
        Err(_) => return,
    };

    let reply = match parse_request_frame(&frame) {
        Ok(request) => {
            catch_unwind(AssertUnwindSafe(|| handler(request))).unwrap_or(OmarchyCompatReply::Skip)
        }
        Err(OmarchyCompatError::InvalidRequest(_) | OmarchyCompatError::InvalidUtf8(_)) => {
            OmarchyCompatReply::Skip
        }
        Err(_) => OmarchyCompatReply::Skip,
    };

    let encoded = encode_reply(&reply);
    let _ = stream.write_all(&encoded);
    let _ = stream.flush();
    let _ = stream.shutdown(Shutdown::Both);
}

/// Client helper for calling an `omarchy-shell` compatibility Unix socket.
#[derive(Debug, Default)]
pub struct OmarchyCompatClient;

impl OmarchyCompatClient {
    /// Sends `<target> <method> [args...]` to `socket_path` and parses the server's reply.
    ///
    /// # Errors
    /// Returns an [`OmarchyCompatError`] on validation, connection, timeout, or protocol failure.
    pub fn call(
        socket_path: &Path,
        target: &str,
        method: &str,
        args: &[&str],
        timeout: Duration,
    ) -> Result<OmarchyCompatReply, OmarchyCompatError> {
        let encoded = encode_request(target, method, args)?;
        let mut stream =
            UnixStream::connect(socket_path).map_err(|source| OmarchyCompatError::Connect {
                path: socket_path.to_path_buf(),
                source,
            })?;
        stream.set_read_timeout(Some(timeout))?;
        stream.set_write_timeout(Some(timeout))?;

        stream.write_all(&encoded)?;
        stream.flush()?;

        let reply_frame = read_frame(&mut stream, MAX_FRAME_BYTES)?;
        parse_reply_frame(&reply_frame)
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::sync::Barrier;

    use super::*;

    #[test]
    fn md5_matches_rfc1321_test_vectors() {
        let vectors = [
            ("", "d41d8cd98f00b204e9800998ecf8427e"),
            ("a", "0cc175b9c0f1b6a831c399e269772661"),
            ("abc", "900150983cd24fb0d6963f7d28e17f72"),
            ("message digest", "f96b697d7cb7938d525a2f31aaf161d0"),
            (
                "abcdefghijklmnopqrstuvwxyz",
                "c3fcd3d76192e4007dfb496cca67e13b",
            ),
            (
                "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789",
                "d174ab98d277d9f5a5611c2c9f419d9f",
            ),
            (
                "12345678901234567890123456789012345678901234567890123456789012345678901234567890",
                "57edf4a22be3c955ac49da2e2107b67a",
            ),
        ];

        for (input, expected) in vectors {
            assert_eq!(
                md5_hex(input.as_bytes()),
                expected,
                "MD5 mismatch for RFC 1321 vector {input:?}"
            );
        }
    }

    #[test]
    fn md5_and_socket_path_match_omarchy_shell_formula() {
        // Matches: printf '/usr/share/omarchy/shell\nwayland-1' | md5sum
        assert_eq!(
            md5_hex(b"/usr/share/omarchy/shell\nwayland-1"),
            "db8682d4cd3e553697d404fff7ac302c"
        );

        let path = omarchy_compat_socket_path(
            Path::new("/run/user/1000"),
            Path::new("/usr/share/omarchy"),
            "wayland-1",
        );
        assert_eq!(
            path,
            PathBuf::from("/run/user/1000/omarchy-shell-db8682d4cd3e5536.sock")
        );
    }

    #[test]
    fn wire_framing_roundtrips_requests_and_replies() {
        let encoded = encode_request("shell", "toggle", &["omarchy.menu", r#"{"menu":"root"}"#])
            .expect("encode request");
        assert_eq!(
            encoded,
            b"shell\x1ftoggle\x1fomarchy.menu\x1f{\"menu\":\"root\"}\x1e"
        );

        let mut cursor = Cursor::new(encoded);
        let raw = read_frame(&mut cursor, MAX_FRAME_BYTES).expect("read request frame");
        let req = parse_request_frame(&raw).expect("parse request");
        assert_eq!(
            req,
            OmarchyCompatRequest {
                target: "shell".to_owned(),
                method: "toggle".to_owned(),
                args: vec!["omarchy.menu".to_owned(), r#"{"menu":"root"}"#.to_owned()],
            }
        );

        // Non-empty OK reply
        let ok_bytes = encode_reply(&OmarchyCompatReply::ok("pong"));
        assert_eq!(ok_bytes, b"OK\x1fpong\x1e");
        let mut cursor = Cursor::new(ok_bytes);
        let frame = read_frame(&mut cursor, MAX_FRAME_BYTES).expect("read ok reply");
        assert_eq!(
            parse_reply_frame(&frame).expect("parse ok reply"),
            OmarchyCompatReply::Ok("pong".to_owned())
        );

        // Empty OK reply (`OK\x1f\x1e`)
        let empty_bytes = encode_reply(&OmarchyCompatReply::ok_empty());
        assert_eq!(empty_bytes, b"OK\x1f\x1e");
        let mut cursor = Cursor::new(empty_bytes);
        let frame = read_frame(&mut cursor, MAX_FRAME_BYTES).expect("read empty ok reply");
        assert_eq!(
            parse_reply_frame(&frame).expect("parse empty ok reply"),
            OmarchyCompatReply::Ok(String::new())
        );

        // SKIP reply (`SKIP\x1e`)
        let skip_bytes = encode_reply(&OmarchyCompatReply::Skip);
        assert_eq!(skip_bytes, b"SKIP\x1e");
        let mut cursor = Cursor::new(skip_bytes);
        let frame = read_frame(&mut cursor, MAX_FRAME_BYTES).expect("read skip reply");
        assert_eq!(
            parse_reply_frame(&frame).expect("parse skip reply"),
            OmarchyCompatReply::Skip
        );
    }

    #[test]
    fn encode_reply_preserves_unit_separator_and_sanitizes_record_separator() {
        // 0x1f within reply output must be preserved verbatim.
        let with_us = encode_reply(&OmarchyCompatReply::ok("field1\x1ffield2"));
        assert_eq!(with_us, b"OK\x1ffield1\x1ffield2\x1e");
        let mut cursor = Cursor::new(with_us);
        let frame = read_frame(&mut cursor, MAX_FRAME_BYTES).expect("read reply with 0x1f");
        assert_eq!(
            parse_reply_frame(&frame).expect("parse reply with 0x1f"),
            OmarchyCompatReply::Ok("field1\x1ffield2".to_owned())
        );

        // 0x1e within reply output must be stripped so the frame is not prematurely truncated.
        let with_rs = encode_reply(&OmarchyCompatReply::ok("alpha\x1ebeta\x1e\x1fgamma"));
        assert_eq!(with_rs, b"OK\x1falphabeta\x1fgamma\x1e");
        assert_eq!(
            with_rs
                .iter()
                .filter(|&&byte| byte == RECORD_SEPARATOR)
                .count(),
            1
        );
        let mut cursor = Cursor::new(with_rs);
        let frame = read_frame(&mut cursor, MAX_FRAME_BYTES).expect("read sanitized reply");
        assert_eq!(
            parse_reply_frame(&frame).expect("parse sanitized reply"),
            OmarchyCompatReply::Ok("alphabeta\x1fgamma".to_owned())
        );
    }

    #[test]
    fn wire_framing_rejects_oversized_and_truncated_frames() {
        // Exact boundary succeeds.
        let mut exact = vec![b'a'; 16];
        exact.push(RECORD_SEPARATOR);
        let mut cursor = Cursor::new(exact);
        assert_eq!(read_frame(&mut cursor, 16).expect("exact limit").len(), 16);

        // One byte over limit fails with FrameTooLarge.
        let mut oversized = vec![b'a'; 17];
        oversized.push(RECORD_SEPARATOR);
        let mut cursor = Cursor::new(oversized);
        assert!(matches!(
            read_frame(&mut cursor, 16),
            Err(OmarchyCompatError::FrameTooLarge { limit: 16 })
        ));

        // Oversized without terminator also fails with FrameTooLarge.
        let mut cursor = Cursor::new(vec![b'b'; 64]);
        assert!(matches!(
            read_frame(&mut cursor, 16),
            Err(OmarchyCompatError::FrameTooLarge { limit: 16 })
        ));

        // Truncated frame without 0x1e fails with TruncatedFrame.
        let mut cursor = Cursor::new(b"shell\x1fping".to_vec());
        assert!(matches!(
            read_frame(&mut cursor, MAX_FRAME_BYTES),
            Err(OmarchyCompatError::TruncatedFrame)
        ));

        // Empty EOF fails with TruncatedFrame.
        let mut cursor = Cursor::new(Vec::<u8>::new());
        assert!(matches!(
            read_frame(&mut cursor, MAX_FRAME_BYTES),
            Err(OmarchyCompatError::TruncatedFrame)
        ));

        // Encoding rejects embedded separator bytes.
        assert!(matches!(
            encode_request("shell", "ping", &["bad\x1farg"]),
            Err(OmarchyCompatError::InvalidRequest(_))
        ));
        assert!(matches!(
            encode_request("shell", "ping", &["bad\x1earg"]),
            Err(OmarchyCompatError::InvalidRequest(_))
        ));
    }

    #[test]
    fn server_enforces_permissions_live_owner_stale_cleanup_concurrency_and_drop_unlink() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sock_path = dir.path().join("omarchy-shell-test.sock");

        // 1. Stale socket cleanup: bind a UnixListener and drop it without removing the path.
        {
            let _stale = UnixListener::bind(&sock_path).expect("bind stale socket");
        }
        assert!(sock_path.exists(), "stale socket file should remain");

        // 2. Bind server: removes stale socket, sets 0o600 permissions, serves requests.
        let server = OmarchyCompatServer::bind(&sock_path, |req| {
            match (req.target.as_str(), req.method.as_str()) {
                ("shell", "ping") => OmarchyCompatReply::ok("pong"),
                ("shell", "echo") => OmarchyCompatReply::ok(req.args.join("|")),
                ("shell", "empty") => OmarchyCompatReply::ok_empty(),
                _ => OmarchyCompatReply::Skip,
            }
        })
        .expect("bind over stale socket");

        let mode = fs::symlink_metadata(&sock_path)
            .expect("stat socket")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "socket permissions must be 0o600");

        // 3. Live-owner protection: binding again must fail with AlreadyInUse without clobbering.
        let err = OmarchyCompatServer::bind(&sock_path, |_| OmarchyCompatReply::Skip)
            .expect_err("second bind must fail while first server is live");
        assert!(
            matches!(err, OmarchyCompatError::AlreadyInUse { .. }),
            "expected AlreadyInUse, got {err:?}"
        );
        assert!(server.still_owns_socket());

        // 4. Concurrent client calls.
        let worker_count = 8;
        let barrier = Arc::new(Barrier::new(worker_count));
        let mut handles = Vec::with_capacity(worker_count);
        for idx in 0..worker_count {
            let path = sock_path.clone();
            let barrier = Arc::clone(&barrier);
            handles.push(thread::spawn(move || {
                barrier.wait();
                let arg = format!("client-{idx}");
                let reply = OmarchyCompatClient::call(
                    &path,
                    "shell",
                    "echo",
                    &[&arg, "ok"],
                    Duration::from_secs(2),
                )
                .expect("client echo call");
                assert_eq!(reply, OmarchyCompatReply::Ok(format!("client-{idx}|ok")));
            }));
        }
        for handle in handles {
            handle.join().expect("client worker thread");
        }

        // Empty OK and Skip replies over the live socket.
        assert_eq!(
            OmarchyCompatClient::call(&sock_path, "shell", "empty", &[], Duration::from_secs(2))
                .expect("empty call"),
            OmarchyCompatReply::Ok(String::new())
        );
        assert_eq!(
            OmarchyCompatClient::call(&sock_path, "unknown", "nope", &[], Duration::from_secs(2))
                .expect("skip call"),
            OmarchyCompatReply::Skip
        );

        // 5. Drop cleanly shuts down and unlinks the owned socket.
        drop(server);
        assert!(
            !sock_path.exists(),
            "dropping OmarchyCompatServer must unlink owned socket"
        );
    }

    #[test]
    fn drop_does_not_unlink_replaced_socket_inode() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sock_path = dir.path().join("omarchy-shell-replaced.sock");

        let server = OmarchyCompatServer::bind(&sock_path, |_| OmarchyCompatReply::ok("old"))
            .expect("bind initial server");

        // Simulate external unlink + replacement by a new server owning a different inode.
        fs::remove_file(&sock_path).expect("unlink initial socket");
        let replacement = OmarchyCompatServer::bind(&sock_path, |_| OmarchyCompatReply::ok("new"))
            .expect("bind replacement server");

        assert!(!server.still_owns_socket());
        drop(server);

        // Replacement socket must remain intact and functional.
        assert!(sock_path.exists());
        assert!(replacement.still_owns_socket());
        let reply =
            OmarchyCompatClient::call(&sock_path, "shell", "ping", &[], Duration::from_secs(2))
                .expect("call replacement server");
        assert_eq!(reply, OmarchyCompatReply::Ok("new".to_owned()));

        drop(replacement);
        assert!(!sock_path.exists());
    }

    #[test]
    fn live_server_rejects_oversized_and_truncated_frames_and_keeps_serving() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sock_path = dir.path().join("omarchy-shell-bad-frames.sock");

        let server = OmarchyCompatServer::bind(&sock_path, |req| {
            if req.target == "shell" && req.method == "ping" {
                OmarchyCompatReply::ok("ok")
            } else {
                OmarchyCompatReply::Skip
            }
        })
        .expect("bind server");

        // 1. Truncated request (no 0x1e, immediate write shutdown): server closes cleanly.
        {
            let mut stream = UnixStream::connect(&sock_path).expect("connect truncated client");
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .expect("set read timeout");
            stream
                .write_all(b"shell\x1fping")
                .expect("write truncated request");
            stream.shutdown(Shutdown::Write).expect("shutdown write");
            let mut reply = Vec::new();
            stream
                .read_to_end(&mut reply)
                .expect("read eof on truncated request");
            assert!(
                reply.is_empty(),
                "server should close without replying on truncated frame"
            );
        }

        // 2. Oversized request (> MAX_FRAME_BYTES): server closes cleanly without crashing.
        {
            let mut stream = UnixStream::connect(&sock_path).expect("connect oversized client");
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .expect("set read timeout");
            stream
                .set_write_timeout(Some(Duration::from_secs(2)))
                .expect("set write timeout");
            let mut payload = vec![b'x'; MAX_FRAME_BYTES + 128];
            payload.push(RECORD_SEPARATOR);
            let _ = stream.write_all(&payload);
            let _ = stream.shutdown(Shutdown::Write);
            let mut reply = Vec::new();
            let _ = stream.read_to_end(&mut reply);
            assert!(
                reply.is_empty(),
                "server should close without replying on oversized frame"
            );
        }

        // 3. Subsequent valid client request must still succeed.
        let reply =
            OmarchyCompatClient::call(&sock_path, "shell", "ping", &[], Duration::from_secs(2))
                .expect("valid request after malformed frames");
        assert_eq!(reply, OmarchyCompatReply::ok("ok"));

        drop(server);
        assert!(!sock_path.exists());
    }

    #[test]
    fn bind_refuses_to_remove_non_socket_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file_path = dir.path().join("not-a-socket.sock");
        fs::write(&file_path, b"keep-me").expect("write regular file");

        let err = OmarchyCompatServer::bind(&file_path, |_| OmarchyCompatReply::Skip)
            .expect_err("bind must fail on regular file");
        assert!(matches!(err, OmarchyCompatError::Bind { .. }));
        assert_eq!(
            fs::read(&file_path).expect("regular file preserved"),
            b"keep-me"
        );
    }
}
