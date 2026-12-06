//! Reusable async/non-blocking I/O helpers backing `runeshell-luau`'s `HostBridge`:
//! HTTP (`ureq` on `spawn_blocking` with TTL disk caching), child processes (stdin + timeout +
//! detached spawn), binary-safe TCP & Unix socket pools with background readers (for `omargb`
//! OpenRGB binary SDK), and Wayland clipboard (`wl-copy` / `wl-paste`).

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, UnixStream};
use tokio::process::Command;
use tokio::sync::{Mutex as AsyncMutex, Notify};

use crate::ServiceError;
use crate::config::write_file_atomic;

const DEFAULT_HTTP_TIMEOUT_MS: u64 = 15_000;
const MAX_SOCKET_BUFFER_BYTES: usize = 4 * 1024 * 1024;
const SOCKET_READ_CHUNK_BYTES: usize = 16 * 1024;

/// Request specification for [`http_get`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HttpHostRequest {
    pub url: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

/// Response returned by [`http_get`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HttpHostResponse {
    pub status: u16,
    pub body: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
}

/// Request specification for [`process_run`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessRunSpec {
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

/// Output returned by [`process_run`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessRunResult {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

/// Request specification for [`process_spawn_detached`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessSpawnSpec {
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

/// Performs an HTTP GET request via `ureq` on `rt`'s blocking thread pool so callers never stall
/// async workers or the UI thread.
///
/// # Errors
/// Returns [`ServiceError::Http`] if the transport fails or the body cannot be read.
pub async fn http_get(
    rt: &tokio::runtime::Handle,
    req: HttpHostRequest,
) -> Result<HttpHostResponse, ServiceError> {
    rt.spawn_blocking(move || http_get_blocking(req))
        .await
        .map_err(|e| ServiceError::Http(format!("http task join error: {e}")))?
}

fn http_get_blocking(req: HttpHostRequest) -> Result<HttpHostResponse, ServiceError> {
    let timeout = Duration::from_millis(req.timeout_ms.unwrap_or(DEFAULT_HTTP_TIMEOUT_MS).max(100));
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .http_status_as_error(false)
        .build();
    let agent = ureq::Agent::new_with_config(config);

    let mut builder = agent.get(&req.url);
    for (k, v) in &req.headers {
        builder = builder.header(k.as_str(), v.as_str());
    }

    let mut response = builder
        .call()
        .map_err(|e| ServiceError::Http(e.to_string()))?;
    let status = response.status().as_u16();

    let mut headers = BTreeMap::new();
    for (name, val) in response.headers() {
        if let Ok(text) = val.to_str() {
            headers.insert(name.as_str().to_owned(), text.to_owned());
        }
    }

    let body = response
        .body_mut()
        .read_to_string()
        .map_err(|e| ServiceError::Http(e.to_string()))?;

    Ok(HttpHostResponse {
        status,
        body,
        headers,
    })
}

/// Computes a deterministic, filesystem-safe cache key for `url` using 128-bit FNV-1a.
#[must_use]
pub fn cache_key_for_url(url: &str) -> String {
    let mut hash: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    for byte in url.as_bytes() {
        hash ^= u128::from(*byte);
        hash = hash.wrapping_mul(0x0000_0000_0100_0000_0000_0000_0000_013b);
    }
    format!("{hash:032x}")
}

/// Downloads `url` into `cache_dir` with a `ttl_secs` freshness window, returning the local cached
/// file path. Uses atomic temp-file + rename writes so concurrent readers never observe partial
/// downloads.
///
/// # Errors
/// Returns [`ServiceError::Http`] or [`ServiceError::Io`] on network or disk errors.
pub async fn http_download_cached(
    rt: &tokio::runtime::Handle,
    cache_dir: &Path,
    url: &str,
    ttl_secs: u64,
) -> Result<PathBuf, ServiceError> {
    let key = cache_key_for_url(url);
    let path = cache_dir.join(format!("{key}.cache"));

    if is_cache_fresh(&path, ttl_secs) {
        return Ok(path);
    }

    let url_owned = url.to_owned();
    let path_owned = path.clone();
    rt.spawn_blocking(move || -> Result<PathBuf, ServiceError> {
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_millis(DEFAULT_HTTP_TIMEOUT_MS)))
            .build();
        let agent = ureq::Agent::new_with_config(config);
        let response = agent
            .get(&url_owned)
            .call()
            .map_err(|e| ServiceError::Http(e.to_string()))?;

        let mut bytes = Vec::new();
        response
            .into_body()
            .into_reader()
            .take(32 * 1024 * 1024)
            .read_to_end(&mut bytes)?;

        write_file_atomic(&path_owned, &bytes)?;
        Ok(path_owned)
    })
    .await
    .map_err(|e| ServiceError::Http(format!("download task join error: {e}")))?
}

fn is_cache_fresh(path: &Path, ttl_secs: u64) -> bool {
    if ttl_secs == 0 {
        return false;
    }
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    let Ok(modified) = meta.modified() else {
        return false;
    };
    SystemTime::now()
        .duration_since(modified)
        .is_ok_and(|age| age < Duration::from_secs(ttl_secs))
}

/// Runs a child process asynchronously with optional `stdin` and `timeout_ms`.
///
/// # Errors
/// Returns [`ServiceError::Io`] if spawning or writing stdin fails.
pub async fn process_run(spec: ProcessRunSpec) -> Result<ProcessRunResult, ServiceError> {
    let mut cmd = Command::new(&spec.program);
    cmd.args(&spec.args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(if spec.stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .kill_on_drop(true);

    if let Some(cwd) = &spec.cwd
        && !cwd.trim().is_empty()
    {
        cmd.current_dir(cwd);
    }
    if !spec.env.is_empty() {
        cmd.envs(&spec.env);
    }

    let mut child = cmd.spawn()?;
    if let Some(input) = spec.stdin
        && let Some(mut stdin) = child.stdin.take()
    {
        stdin.write_all(input.as_bytes()).await?;
        stdin.shutdown().await?;
    }

    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();

    let stdout_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(ref mut pipe) = stdout_pipe {
            let _ = pipe.read_to_end(&mut buf).await;
        }
        buf
    });
    let stderr_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(ref mut pipe) = stderr_pipe {
            let _ = pipe.read_to_end(&mut buf).await;
        }
        buf
    });

    let wait_res = if let Some(ms) = spec.timeout_ms {
        match tokio::time::timeout(Duration::from_millis(ms.max(1)), child.wait()).await {
            Ok(status_res) => Some(status_res?),
            Err(_) => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                None
            }
        }
    } else {
        Some(child.wait().await?)
    };

    let stdout_bytes = stdout_task.await.unwrap_or_default();
    let stderr_bytes = stderr_task.await.unwrap_or_default();

    let (exit_code, timed_out) = match wait_res {
        Some(status) => (status.code().unwrap_or(-1), false),
        None => (-1, true),
    };

    Ok(ProcessRunResult {
        exit_code,
        stdout: String::from_utf8_lossy(&stdout_bytes).into_owned(),
        stderr: String::from_utf8_lossy(&stderr_bytes).into_owned(),
        timed_out,
    })
}

/// Spawns a detached child process with null stdio and returns its OS PID.
///
/// # Errors
/// Returns [`ServiceError::Io`] if spawning fails.
pub fn process_spawn_detached(spec: &ProcessSpawnSpec) -> Result<u32, ServiceError> {
    let mut cmd = std::process::Command::new(&spec.program);
    cmd.args(&spec.args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(cwd) = &spec.cwd
        && !cwd.trim().is_empty()
    {
        cmd.current_dir(cwd);
    }
    if !spec.env.is_empty() {
        cmd.envs(&spec.env);
    }
    let child = cmd.spawn()?;
    Ok(child.id())
}

/// Copies `text` to the Wayland clipboard using `wl-copy` via stdin (never argv).
///
/// # Errors
/// Returns [`ServiceError`] if `wl-copy` fails or times out.
pub async fn clipboard_copy(text: &str) -> Result<(), ServiceError> {
    let res = process_run(ProcessRunSpec {
        program: "wl-copy".to_owned(),
        args: Vec::new(),
        stdin: Some(text.to_owned()),
        timeout_ms: Some(3_000),
        cwd: None,
        env: BTreeMap::new(),
    })
    .await?;
    if res.timed_out || res.exit_code != 0 {
        return Err(ServiceError::Dbus(format!(
            "wl-copy failed (code {}, timed_out={}): {}",
            res.exit_code,
            res.timed_out,
            res.stderr.trim()
        )));
    }
    Ok(())
}

/// Reads the current Wayland clipboard text using `wl-paste --no-newline`.
///
/// # Errors
/// Returns [`ServiceError`] if `wl-paste` fails or times out.
pub async fn clipboard_read() -> Result<String, ServiceError> {
    let res = process_run(ProcessRunSpec {
        program: "wl-paste".to_owned(),
        args: vec!["--no-newline".to_owned()],
        stdin: None,
        timeout_ms: Some(3_000),
        cwd: None,
        env: BTreeMap::new(),
    })
    .await?;
    if res.timed_out || res.exit_code != 0 {
        return Err(ServiceError::Dbus(format!(
            "wl-paste failed (code {}, timed_out={}): {}",
            res.exit_code,
            res.timed_out,
            res.stderr.trim()
        )));
    }
    Ok(res.stdout)
}

// ============================================================================
// Binary-Safe Async Socket Pools (TCP + Unix) with Background Readers
// ============================================================================

struct StreamReadBuffer {
    bytes: Mutex<VecDeque<u8>>,
    eof: AtomicBool,
    notify: Notify,
}

impl StreamReadBuffer {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            bytes: Mutex::new(VecDeque::new()),
            eof: AtomicBool::new(false),
            notify: Notify::new(),
        })
    }

    fn push(&self, chunk: &[u8]) {
        let mut guard = self
            .bytes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let overflow = (guard.len() + chunk.len()).saturating_sub(MAX_SOCKET_BUFFER_BYTES);
        if overflow > 0 {
            let drain = overflow.min(guard.len());
            guard.drain(..drain);
        }
        guard.extend(chunk);
        drop(guard);
        self.notify.notify_waiters();
    }

    fn mark_eof(&self) {
        self.eof.store(true, Ordering::Release);
        self.notify.notify_waiters();
    }

    fn pop(&self, max_bytes: usize) -> Vec<u8> {
        let mut guard = self
            .bytes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let count = max_bytes.min(guard.len());
        guard.drain(..count).collect()
    }

    async fn recv(&self, max_bytes: usize, timeout_ms: Option<u64>) -> Vec<u8> {
        let limit = max_bytes.max(1);
        let immediate = self.pop(limit);
        if !immediate.is_empty() || self.eof.load(Ordering::Acquire) {
            return immediate;
        }

        let wait_fut = async {
            loop {
                let notified = self.notify.notified();
                let data = self.pop(limit);
                if !data.is_empty() || self.eof.load(Ordering::Acquire) {
                    return data;
                }
                notified.await;
            }
        };

        match timeout_ms {
            Some(ms) => tokio::time::timeout(Duration::from_millis(ms), wait_fut)
                .await
                .unwrap_or_default(),
            None => wait_fut.await,
        }
    }
}

struct ManagedTcpConn {
    writer: Arc<AsyncMutex<tokio::net::tcp::OwnedWriteHalf>>,
    read_buf: Arc<StreamReadBuffer>,
    reader_task: tokio::task::JoinHandle<()>,
}

/// Binary-safe async TCP stream pool with `TCP_NODELAY` and background reader tasks (built for
/// binary protocols such as `omargb`'s pure-Luau OpenRGB TCP SDK).
#[derive(Clone)]
pub struct TcpSocketManager {
    rt: tokio::runtime::Handle,
    next_id: Arc<AtomicU64>,
    conns: Arc<Mutex<HashMap<String, ManagedTcpConn>>>,
}

impl TcpSocketManager {
    /// Creates a new [`TcpSocketManager`] spawning background readers onto `rt`.
    #[must_use]
    pub fn new(rt: tokio::runtime::Handle) -> Self {
        Self {
            rt,
            next_id: Arc::new(AtomicU64::new(1)),
            conns: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Connects to `host:port`, configures `TCP_NODELAY`, starts a background reader, and returns
    /// an opaque handle string.
    ///
    /// # Errors
    /// Returns [`ServiceError::Io`] if connecting or configuring the socket fails.
    pub async fn connect(
        &self,
        host: &str,
        port: u16,
        nodelay: bool,
    ) -> Result<String, ServiceError> {
        let stream = TcpStream::connect((host, port)).await?;
        stream.set_nodelay(nodelay)?;
        let (mut reader, writer) = stream.into_split();
        let read_buf = StreamReadBuffer::new();
        let buf_clone = Arc::clone(&read_buf);
        let reader_task = self.rt.spawn(async move {
            let mut tmp = vec![0u8; SOCKET_READ_CHUNK_BYTES];
            loop {
                match reader.read(&mut tmp).await {
                    Ok(0) | Err(_) => {
                        buf_clone.mark_eof();
                        break;
                    }
                    Ok(n) => {
                        buf_clone.push(&tmp[..n]);
                    }
                }
            }
        });

        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let handle = format!("tcp-{id}");
        self.conns
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                handle.clone(),
                ManagedTcpConn {
                    writer: Arc::new(AsyncMutex::new(writer)),
                    read_buf,
                    reader_task,
                },
            );
        Ok(handle)
    }

    /// Writes raw `bytes` to `handle`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if the handle is unknown or the socket write fails.
    pub async fn send_bytes(&self, handle: &str, bytes: &[u8]) -> Result<usize, ServiceError> {
        let writer = {
            let guard = self
                .conns
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .get(handle)
                .map(|c| Arc::clone(&c.writer))
                .ok_or_else(|| ServiceError::InvalidArgs(format!("unknown TCP handle: {handle}")))?
        };
        let mut w = writer.lock().await;
        w.write_all(bytes).await?;
        w.flush().await?;
        Ok(bytes.len())
    }

    /// Reads up to `max_bytes` from `handle`'s background buffer, waiting up to `timeout_ms`.
    ///
    /// # Errors
    /// Returns [`ServiceError::InvalidArgs`] if the handle is unknown.
    pub async fn recv_bytes(
        &self,
        handle: &str,
        max_bytes: usize,
        timeout_ms: Option<u64>,
    ) -> Result<Vec<u8>, ServiceError> {
        let read_buf = {
            let guard = self
                .conns
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .get(handle)
                .map(|c| Arc::clone(&c.read_buf))
                .ok_or_else(|| ServiceError::InvalidArgs(format!("unknown TCP handle: {handle}")))?
        };
        Ok(read_buf.recv(max_bytes, timeout_ms).await)
    }

    /// Closes `handle` and aborts its background reader task.
    ///
    /// # Errors
    /// Returns [`ServiceError::InvalidArgs`] if the handle is unknown.
    pub fn close(&self, handle: &str) -> Result<(), ServiceError> {
        let removed = self
            .conns
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(handle)
            .ok_or_else(|| ServiceError::InvalidArgs(format!("unknown TCP handle: {handle}")))?;
        removed.reader_task.abort();
        Ok(())
    }
}

struct ManagedUnixConn {
    writer: Arc<AsyncMutex<tokio::net::unix::OwnedWriteHalf>>,
    read_buf: Arc<StreamReadBuffer>,
    reader_task: tokio::task::JoinHandle<()>,
}

/// Binary-safe async Unix domain socket pool with background reader tasks.
#[derive(Clone)]
pub struct UnixSocketManager {
    rt: tokio::runtime::Handle,
    next_id: Arc<AtomicU64>,
    conns: Arc<Mutex<HashMap<String, ManagedUnixConn>>>,
}

impl UnixSocketManager {
    /// Creates a new [`UnixSocketManager`] spawning background readers onto `rt`.
    #[must_use]
    pub fn new(rt: tokio::runtime::Handle) -> Self {
        Self {
            rt,
            next_id: Arc::new(AtomicU64::new(1)),
            conns: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Connects to a Unix stream socket at `path` and returns an opaque handle string.
    ///
    /// # Errors
    /// Returns [`ServiceError::Io`] if connecting fails.
    pub async fn connect(&self, path: &Path) -> Result<String, ServiceError> {
        let stream = UnixStream::connect(path).await?;
        let (mut reader, writer) = stream.into_split();
        let read_buf = StreamReadBuffer::new();
        let buf_clone = Arc::clone(&read_buf);
        let reader_task = self.rt.spawn(async move {
            let mut tmp = vec![0u8; SOCKET_READ_CHUNK_BYTES];
            loop {
                match reader.read(&mut tmp).await {
                    Ok(0) | Err(_) => {
                        buf_clone.mark_eof();
                        break;
                    }
                    Ok(n) => {
                        buf_clone.push(&tmp[..n]);
                    }
                }
            }
        });

        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let handle = format!("unix-{id}");
        self.conns
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                handle.clone(),
                ManagedUnixConn {
                    writer: Arc::new(AsyncMutex::new(writer)),
                    read_buf,
                    reader_task,
                },
            );
        Ok(handle)
    }

    /// Writes raw `bytes` to `handle`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if the handle is unknown or the write fails.
    pub async fn send_bytes(&self, handle: &str, bytes: &[u8]) -> Result<usize, ServiceError> {
        let writer = {
            let guard = self
                .conns
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .get(handle)
                .map(|c| Arc::clone(&c.writer))
                .ok_or_else(|| {
                    ServiceError::InvalidArgs(format!("unknown Unix handle: {handle}"))
                })?
        };
        let mut w = writer.lock().await;
        w.write_all(bytes).await?;
        w.flush().await?;
        Ok(bytes.len())
    }

    /// Reads up to `max_bytes` from `handle`'s background buffer, waiting up to `timeout_ms`.
    ///
    /// # Errors
    /// Returns [`ServiceError::InvalidArgs`] if the handle is unknown.
    pub async fn recv_bytes(
        &self,
        handle: &str,
        max_bytes: usize,
        timeout_ms: Option<u64>,
    ) -> Result<Vec<u8>, ServiceError> {
        let read_buf = {
            let guard = self
                .conns
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .get(handle)
                .map(|c| Arc::clone(&c.read_buf))
                .ok_or_else(|| {
                    ServiceError::InvalidArgs(format!("unknown Unix handle: {handle}"))
                })?
        };
        Ok(read_buf.recv(max_bytes, timeout_ms).await)
    }

    /// Closes `handle` and aborts its background reader task.
    ///
    /// # Errors
    /// Returns [`ServiceError::InvalidArgs`] if the handle is unknown.
    pub fn close(&self, handle: &str) -> Result<(), ServiceError> {
        let removed = self
            .conns
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(handle)
            .ok_or_else(|| ServiceError::InvalidArgs(format!("unknown Unix handle: {handle}")))?;
        removed.reader_task.abort();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::{TcpListener, UnixListener};

    #[test]
    fn tcp_socket_manager_binary_echo_round_trip() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("rt");

        rt.block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind tcp");
            let addr = listener.local_addr().expect("local_addr");

            let server = tokio::spawn(async move {
                let (mut sock, _) = listener.accept().await.expect("accept");
                let mut buf = [0u8; 64];
                let n = sock.read(&mut buf).await.expect("read");
                sock.write_all(&buf[..n]).await.expect("write");
            });

            let mgr = TcpSocketManager::new(tokio::runtime::Handle::current());
            let handle = mgr
                .connect("127.0.0.1", addr.port(), true)
                .await
                .expect("connect");

            // OpenRGB-like 16-byte binary header with embedded NUL bytes.
            let payload: Vec<u8> = vec![
                b'O', b'R', b'G', b'B', 0x00, 0x00, 0x00, 0x00, 0x28, 0x00, 0x00, 0x00, 0x04, 0x00,
                0x00, 0x00, 0xDE, 0xAD, 0xBE, 0xEF,
            ];
            let written = mgr.send_bytes(&handle, &payload).await.expect("send");
            assert_eq!(written, payload.len());

            let mut received = Vec::new();
            while received.len() < payload.len() {
                let chunk = mgr
                    .recv_bytes(&handle, 64, Some(2_000))
                    .await
                    .expect("recv");
                assert!(
                    !chunk.is_empty(),
                    "unexpected empty read before echo finished"
                );
                received.extend_from_slice(&chunk);
            }
            assert_eq!(received, payload);

            mgr.close(&handle).expect("close");
            server.await.expect("server");
        });
    }

    #[test]
    fn unix_socket_manager_binary_round_trip() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("rt");

        let dir = tempfile::tempdir().expect("tempdir");
        let sock_path = dir.path().join("echo.sock");

        rt.block_on(async {
            let listener = UnixListener::bind(&sock_path).expect("bind unix");
            let server = tokio::spawn(async move {
                let (mut sock, _) = listener.accept().await.expect("accept");
                let mut buf = [0u8; 32];
                let n = sock.read(&mut buf).await.expect("read");
                sock.write_all(&buf[..n]).await.expect("write");
            });

            let mgr = UnixSocketManager::new(tokio::runtime::Handle::current());
            let handle = mgr.connect(&sock_path).await.expect("connect");
            let payload = vec![0x01, 0x00, 0xFF, 0x42];
            mgr.send_bytes(&handle, &payload).await.expect("send");
            let echoed = mgr
                .recv_bytes(&handle, 32, Some(2_000))
                .await
                .expect("recv");
            assert_eq!(echoed, payload);
            mgr.close(&handle).expect("close");
            server.await.expect("server");
        });
    }

    #[test]
    fn http_get_and_cached_download_against_local_server() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("rt");

        let dir = tempfile::tempdir().expect("tempdir");
        let hit_counter = Arc::new(AtomicU64::new(0));
        let hit_clone = Arc::clone(&hit_counter);

        rt.block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind http");
            let addr = listener.local_addr().expect("addr");

            let server = tokio::spawn(async move {
                for _ in 0..2 {
                    let Ok((mut sock, _)) = listener.accept().await else {
                        break;
                    };
                    hit_clone.fetch_add(1, Ordering::AcqRel);
                    let mut req_buf = [0u8; 1024];
                    let _ = sock.read(&mut req_buf).await;
                    let body = r#"{"ok":true}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.shutdown().await;
                }
            });

            let url = format!("http://127.0.0.1:{}/test", addr.port());
            let handle = tokio::runtime::Handle::current();
            let resp = http_get(
                &handle,
                HttpHostRequest {
                    url: url.clone(),
                    headers: BTreeMap::new(),
                    timeout_ms: Some(3_000),
                },
            )
            .await
            .expect("http_get");
            assert_eq!(resp.status, 200);
            assert_eq!(resp.body, r#"{"ok":true}"#);

            // First download fetches from local server; second hits disk cache without another HTTP hit.
            let p1 = http_download_cached(&handle, dir.path(), &url, 3600)
                .await
                .expect("download 1");
            let p2 = http_download_cached(&handle, dir.path(), &url, 3600)
                .await
                .expect("download 2");
            assert_eq!(p1, p2);
            assert_eq!(fs::read_to_string(&p1).expect("read cache"), r#"{"ok":true}"#);
            assert_eq!(hit_counter.load(Ordering::Acquire), 2);

            server.await.expect("server");
        });
    }

    #[test]
    fn process_run_pipes_stdin_and_enforces_timeout() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("rt");

        let ok = rt
            .block_on(process_run(ProcessRunSpec {
                program: "cat".to_owned(),
                args: Vec::new(),
                stdin: Some("hello-runeshell".to_owned()),
                timeout_ms: Some(2_000),
                cwd: None,
                env: BTreeMap::new(),
            }))
            .expect("cat");
        assert_eq!(ok.exit_code, 0);
        assert!(!ok.timed_out);
        assert_eq!(ok.stdout, "hello-runeshell");

        let timed = rt
            .block_on(process_run(ProcessRunSpec {
                program: "sleep".to_owned(),
                args: vec!["5".to_owned()],
                stdin: None,
                timeout_ms: Some(80),
                cwd: None,
                env: BTreeMap::new(),
            }))
            .expect("sleep timeout");
        assert!(timed.timed_out);
        assert_eq!(timed.exit_code, -1);
    }
}
