//! Minimal, safe Linux-PAM authentication service and zeroizing secret buffer for
//! RuneShell's native session locker.
//!
//! Uses `"omarchy-lock-password"` when `/etc/pam.d/omarchy-lock-password` exists and falls
//! back to `"login"` otherwise. Every password buffer is overwritten with volatile zeroes
//! immediately after PAM conversation completes, on clear/backspace, and on `Drop`.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{Ordering, compiler_fence};

use serde::{Deserialize, Serialize};

/// Primary PAM service name configured by Omarchy for password unlock.
pub const DEFAULT_PAM_SERVICE: &str = "omarchy-lock-password";

/// Fallback PAM service name used when `/etc/pam.d/omarchy-lock-password` is absent.
pub const FALLBACK_PAM_SERVICE: &str = "login";

/// Default system directory holding PAM service policy files.
pub const DEFAULT_PAM_DIR: &str = "/etc/pam.d";

/// Overwrites every byte in `bytes` with `0` using volatile writes followed by a `SeqCst`
/// compiler fence so the compiler cannot elide dead stores before drop or deallocation.
#[expect(
    unsafe_code,
    reason = "std::ptr::write_volatile is required to prevent dead-store elimination when zeroizing secrets"
)]
pub fn zeroize_bytes(bytes: &mut [u8]) {
    for slot in bytes.iter_mut() {
        // SAFETY: `slot` is a valid, aligned, exclusively borrowed mutable reference to a `u8`.
        unsafe { std::ptr::write_volatile(slot, 0u8) };
    }
    compiler_fence(Ordering::SeqCst);
}

/// Initial heap capacity pre-allocated for [`SecretBuffer`] so typical passwords avoid
/// reallocation altogether.
const INITIAL_SECRET_CAPACITY: usize = 64;

/// Password/secret byte buffer that automatically zeroizes its contents on `clear`, `pop_char`,
/// reallocation, and `Drop`, and never prints its contents in `Debug` output.
pub struct SecretBuffer {
    bytes: Vec<u8>,
}

impl Default for SecretBuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl SecretBuffer {
    /// Creates an empty [`SecretBuffer`] with pre-allocated capacity to avoid early reallocations.
    #[must_use]
    pub fn new() -> Self {
        Self {
            bytes: Vec::with_capacity(INITIAL_SECRET_CAPACITY),
        }
    }

    /// Creates a [`SecretBuffer`] initialized from a UTF-8 string slice.
    #[must_use]
    pub fn from_str_secret(secret: &str) -> Self {
        Self::from_bytes(secret.as_bytes())
    }

    /// Creates a [`SecretBuffer`] initialized from raw bytes.
    #[must_use]
    pub fn from_bytes(secret: &[u8]) -> Self {
        let mut bytes = Vec::with_capacity(secret.len().max(INITIAL_SECRET_CAPACITY));
        bytes.extend_from_slice(secret);
        Self { bytes }
    }

    /// Appends a single UTF-8 character to the secret buffer.
    ///
    /// When growth is required, allocates a fresh backing buffer, copies the bytes, and zeroizes
    /// the old allocation before freeing it so plaintext never lingers in freed heap memory.
    pub fn push_char(&mut self, ch: char) {
        let mut encoded = [0u8; 4];
        let slice = ch.encode_utf8(&mut encoded);
        let needed = slice.len();
        if self.bytes.len().saturating_add(needed) > self.bytes.capacity() {
            let new_cap = self
                .bytes
                .capacity()
                .saturating_mul(2)
                .max(self.bytes.len().saturating_add(needed))
                .max(INITIAL_SECRET_CAPACITY);
            let mut next = Vec::with_capacity(new_cap);
            next.extend_from_slice(&self.bytes);
            next.extend_from_slice(slice.as_bytes());
            zeroize_bytes(&mut self.bytes);
            self.bytes = next;
        } else {
            self.bytes.extend_from_slice(slice.as_bytes());
        }
        zeroize_bytes(&mut encoded);
    }

    /// Removes the last UTF-8 character from the secret buffer, zeroizing its bytes before
    /// shrinking the buffer length. Returns `true` if a character was removed.
    pub fn pop_char(&mut self) -> bool {
        if self.bytes.is_empty() {
            return false;
        }
        // Walk backwards over UTF-8 continuation bytes (`10xxxxxx`) to find the char boundary.
        let mut idx = self.bytes.len() - 1;
        while idx > 0 && (self.bytes[idx] & 0b1100_0000) == 0b1000_0000 {
            idx -= 1;
        }
        zeroize_bytes(&mut self.bytes[idx..]);
        self.bytes.truncate(idx);
        true
    }

    /// Zeroizes all stored secret bytes and resets the logical length to `0`.
    pub fn clear(&mut self) {
        zeroize_bytes(&mut self.bytes);
        self.bytes.clear();
    }

    /// Moves the secret bytes out into a fresh [`SecretBuffer`], leaving `self` empty without
    /// duplicating the secret in heap memory.
    #[must_use]
    pub fn take_secret(&mut self) -> Self {
        Self {
            bytes: std::mem::take(&mut self.bytes),
        }
    }

    /// Returns `true` if the buffer contains no bytes.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// Returns the number of UTF-8 bytes stored.
    #[must_use]
    pub fn len_bytes(&self) -> usize {
        self.bytes.len()
    }

    /// Returns the number of Unicode scalar values stored (used to display masked dots).
    #[must_use]
    pub fn char_count(&self) -> usize {
        std::str::from_utf8(&self.bytes).map_or_else(|_| self.bytes.len(), |s| s.chars().count())
    }

    /// Borrows the raw secret bytes for immediate authentication.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }
}

impl Drop for SecretBuffer {
    fn drop(&mut self) {
        zeroize_bytes(&mut self.bytes);
        self.bytes.clear();
    }
}

impl fmt::Debug for SecretBuffer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretBuffer([REDACTED])")
    }
}

/// Outcome of a PAM authentication attempt.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PamAuthResult {
    /// Credentials and account checks succeeded.
    Authenticated,
    /// Credentials were rejected (wrong password, expired account, or permission denied).
    Denied { message: String },
    /// Account is temporarily locked out (e.g. `pam_faillock` threshold reached).
    LockedOut { message: String },
    /// PAM infrastructure or system error prevented authentication from completing.
    Error(String),
}

impl PamAuthResult {
    /// Returns `true` if authentication succeeded.
    #[must_use]
    pub const fn is_authenticated(&self) -> bool {
        matches!(self, Self::Authenticated)
    }

    /// Returns a human-readable status message for non-authenticated outcomes.
    #[must_use]
    pub fn message(&self) -> Option<&str> {
        match self {
            Self::Authenticated => None,
            Self::Denied { message } | Self::LockedOut { message } | Self::Error(message) => {
                Some(message.as_str())
            }
        }
    }
}

/// Resolves the PAM service name to use on this host: `"omarchy-lock-password"` when
/// `/etc/pam.d/omarchy-lock-password` exists, otherwise `"login"`.
#[must_use]
pub fn resolve_pam_service() -> String {
    resolve_pam_service_in(Path::new(DEFAULT_PAM_DIR))
}

/// Resolves the PAM service name against an explicit PAM configuration directory
/// (deterministic for offline tests).
#[must_use]
pub fn resolve_pam_service_in(pam_dir: &Path) -> String {
    if is_pam_service_configured_in(pam_dir, DEFAULT_PAM_SERVICE) {
        DEFAULT_PAM_SERVICE.to_owned()
    } else {
        FALLBACK_PAM_SERVICE.to_owned()
    }
}

/// Returns `true` if `/etc/pam.d/<service>` exists as a regular file (or symlink to one).
#[must_use]
pub fn is_pam_service_configured(service: &str) -> bool {
    is_pam_service_configured_in(Path::new(DEFAULT_PAM_DIR), service)
}

/// Returns `true` if `<pam_dir>/<service>` exists as a regular file, rejecting empty names
/// or path separators.
#[must_use]
pub fn is_pam_service_configured_in(pam_dir: &Path, service: &str) -> bool {
    if service.is_empty()
        || service.contains('/')
        || service.contains('\\')
        || service.contains('\0')
        || service == "."
        || service == ".."
    {
        return false;
    }
    pam_dir.join(service).is_file()
}

/// Resolves a sanitized username from candidate sources (`getpwuid_r`, `$USER`, `$LOGNAME`).
#[must_use]
pub fn resolve_username_with(
    pw_name: Option<String>,
    env_user: Option<String>,
    env_logname: Option<String>,
) -> Option<String> {
    [pw_name, env_user, env_logname]
        .into_iter()
        .find_map(|cand| {
            cand.and_then(|raw| {
                let trimmed = raw.trim();
                if trimmed.is_empty() || trimmed.contains('\0') {
                    None
                } else {
                    Some(trimmed.to_owned())
                }
            })
        })
}

/// Resolves the current effective user's login name via thread-safe `getpwuid_r(geteuid())`,
/// falling back to `$USER` and `$LOGNAME`.
#[must_use]
pub fn current_username() -> Option<String> {
    let pw_name = lookup_effective_passwd_username();
    let env_user = std::env::var("USER").ok();
    let env_logname = std::env::var("LOGNAME").ok();
    resolve_username_with(pw_name, env_user, env_logname)
}

#[cfg(unix)]
#[expect(
    unsafe_code,
    reason = "POSIX geteuid/getpwuid_r FFI is required to resolve the effective UID login name safely"
)]
fn lookup_effective_passwd_username() -> Option<String> {
    use std::ffi::CStr;
    use std::mem::MaybeUninit;

    // SAFETY: `geteuid` is always safe to call and has no preconditions.
    let uid = unsafe { libc::geteuid() };
    let mut buf_size = 1024usize;
    let max_buf_size = 64 * 1024usize;

    loop {
        let mut pwd = MaybeUninit::<libc::passwd>::uninit();
        let mut buf = vec![0u8; buf_size];
        let mut result: *mut libc::passwd = std::ptr::null_mut();

        // SAFETY: `pwd` points to valid writable storage, `buf` has length `buf_size`, and
        // `result` receives either a pointer to `pwd` or null.
        let rc = unsafe {
            libc::getpwuid_r(
                uid,
                pwd.as_mut_ptr(),
                buf.as_mut_ptr().cast::<libc::c_char>(),
                buf.len(),
                &raw mut result,
            )
        };

        if rc == libc::ERANGE && buf_size < max_buf_size {
            buf_size = buf_size.saturating_mul(2).min(max_buf_size);
            continue;
        }
        if rc != 0 || result.is_null() {
            return None;
        }

        // SAFETY: `rc == 0` and `result` is non-null, so `getpwuid_r` initialized `pwd`.
        let pwd = unsafe { pwd.assume_init() };
        if pwd.pw_name.is_null() {
            return None;
        }

        // SAFETY: `pw_name` is a valid NUL-terminated C string stored inside `buf`.
        let cstr = unsafe { CStr::from_ptr(pwd.pw_name) };
        return cstr.to_str().ok().map(str::to_owned);
    }
}

#[cfg(not(unix))]
fn lookup_effective_passwd_username() -> Option<String> {
    None
}

/// Abstract PAM authentication backend allowing deterministic offline testing.
pub trait PamAuthenticator: Send + Sync {
    /// Authenticates `username` with `password` bytes.
    fn authenticate(&self, username: &str, password: &[u8]) -> PamAuthResult;

    /// Returns the configured PAM service name.
    fn service_name(&self) -> &str;

    /// Returns `true` when the underlying PAM configuration is available.
    fn is_configured(&self) -> bool {
        true
    }
}

/// Production Linux-PAM authenticator linking `-lpam`.
#[derive(Clone, Debug)]
pub struct SystemPamAuthenticator {
    service: String,
    pam_dir: PathBuf,
}

impl SystemPamAuthenticator {
    /// Creates an authenticator pinned to a specific PAM service name (e.g. `"omarchy-lock-password"`).
    #[must_use]
    pub fn new(service: impl Into<String>) -> Self {
        Self {
            service: service.into(),
            pam_dir: PathBuf::from(DEFAULT_PAM_DIR),
        }
    }

    /// Creates an authenticator using `"omarchy-lock-password"` if configured, falling back to `"login"`.
    #[must_use]
    pub fn with_default_service() -> Self {
        Self::with_pam_dir(Path::new(DEFAULT_PAM_DIR))
    }

    /// Creates an authenticator resolving its service name inside `pam_dir`.
    #[must_use]
    pub fn with_pam_dir(pam_dir: &Path) -> Self {
        Self {
            service: resolve_pam_service_in(pam_dir),
            pam_dir: pam_dir.to_path_buf(),
        }
    }
}

impl PamAuthenticator for SystemPamAuthenticator {
    fn authenticate(&self, username: &str, password: &[u8]) -> PamAuthResult {
        #[cfg(target_os = "linux")]
        {
            linux_pam::authenticate(&self.service, username, password)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (username, password);
            PamAuthResult::Error("PAM authentication is only supported on Linux".to_owned())
        }
    }

    fn service_name(&self) -> &str {
        &self.service
    }

    fn is_configured(&self) -> bool {
        is_pam_service_configured_in(&self.pam_dir, &self.service)
    }
}

/// Deterministic mock [`PamAuthenticator`] for offline unit tests across crates.
pub struct MockPamAuthenticator {
    service: String,
    configured: bool,
    state: Mutex<MockPamState>,
}

struct MockPamState {
    expected_password: SecretBuffer,
    max_failures_before_lockout: Option<u32>,
    consecutive_failures: u32,
    forced_result: Option<PamAuthResult>,
    calls: u32,
}

impl MockPamAuthenticator {
    /// Creates a mock authenticator that accepts `expected_password` and denies anything else.
    #[must_use]
    pub fn accepting(expected_password: &str) -> Self {
        Self {
            service: DEFAULT_PAM_SERVICE.to_owned(),
            configured: true,
            state: Mutex::new(MockPamState {
                expected_password: SecretBuffer::from_str_secret(expected_password),
                max_failures_before_lockout: None,
                consecutive_failures: 0,
                forced_result: None,
                calls: 0,
            }),
        }
    }

    /// Configures the mock to return `PamAuthResult::LockedOut` after `limit` consecutive failures.
    #[must_use]
    pub fn with_lockout_after(self, limit: u32) -> Self {
        {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.max_failures_before_lockout = Some(limit);
        }
        self
    }

    /// Configures whether [`PamAuthenticator::is_configured`] returns `true`.
    #[must_use]
    pub const fn with_configured(mut self, configured: bool) -> Self {
        self.configured = configured;
        self
    }

    /// Forces a fixed [`PamAuthResult`] for all subsequent calls.
    pub fn set_forced_result(&self, result: Option<PamAuthResult>) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.forced_result = result;
    }

    /// Returns how many times [`PamAuthenticator::authenticate`] has been called.
    #[must_use]
    pub fn call_count(&self) -> u32 {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .calls
    }
}

impl PamAuthenticator for MockPamAuthenticator {
    fn authenticate(&self, username: &str, password: &[u8]) -> PamAuthResult {
        if username.trim().is_empty() {
            return PamAuthResult::Error("username cannot be empty".to_owned());
        }
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.calls = guard.calls.saturating_add(1);

        if let Some(forced) = &guard.forced_result {
            return forced.clone();
        }
        if let Some(limit) = guard.max_failures_before_lockout
            && guard.consecutive_failures >= limit
        {
            return PamAuthResult::LockedOut {
                message: format!("Account locked due to {limit} failed logins."),
            };
        }
        if password == guard.expected_password.as_bytes() {
            guard.consecutive_failures = 0;
            PamAuthResult::Authenticated
        } else {
            guard.consecutive_failures = guard.consecutive_failures.saturating_add(1);
            if let Some(limit) = guard.max_failures_before_lockout
                && guard.consecutive_failures >= limit
            {
                return PamAuthResult::LockedOut {
                    message: format!("Account locked due to {limit} failed logins."),
                };
            }
            PamAuthResult::Denied {
                message: "Authentication failed".to_owned(),
            }
        }
    }

    fn service_name(&self) -> &str {
        &self.service
    }

    fn is_configured(&self) -> bool {
        self.configured
    }
}

// Linux-PAM return code constants (from `<security/_pam_types.h>`).
pub(crate) const PAM_SUCCESS: i32 = 0;
pub(crate) const PAM_PERM_DENIED: i32 = 6;
pub(crate) const PAM_AUTH_ERR: i32 = 7;
pub(crate) const PAM_CRED_INSUFFICIENT: i32 = 8;
pub(crate) const PAM_AUTHINFO_UNAVAIL: i32 = 9;
pub(crate) const PAM_USER_UNKNOWN: i32 = 10;
pub(crate) const PAM_MAXTRIES: i32 = 11;
pub(crate) const PAM_NEW_AUTHTOK_REQD: i32 = 12;
pub(crate) const PAM_ACCT_EXPIRED: i32 = 13;
pub(crate) const PAM_AUTHTOK_EXPIRED: i32 = 27;

/// Maps a Linux-PAM return status plus any `PAM_ERROR_MSG` / `PAM_TEXT_INFO` conversation messages
/// (such as `pam_faillock` lockout banners) into a [`PamAuthResult`].
#[must_use]
pub fn map_pam_status(
    status: i32,
    error_messages: &[String],
    info_messages: &[String],
    strerror: &str,
) -> PamAuthResult {
    if status == PAM_SUCCESS {
        return PamAuthResult::Authenticated;
    }

    let combined = combine_pam_messages(error_messages, info_messages);
    let looks_locked_out = status == PAM_MAXTRIES || is_lockout_message(&combined);

    if looks_locked_out {
        let message = if !combined.is_empty() {
            combined
        } else if !strerror.trim().is_empty() {
            strerror.trim().to_owned()
        } else {
            "Account temporarily locked due to too many failed attempts".to_owned()
        };
        return PamAuthResult::LockedOut { message };
    }

    match status {
        PAM_AUTH_ERR
        | PAM_PERM_DENIED
        | PAM_CRED_INSUFFICIENT
        | PAM_AUTHINFO_UNAVAIL
        | PAM_USER_UNKNOWN
        | PAM_ACCT_EXPIRED
        | PAM_AUTHTOK_EXPIRED
        | PAM_NEW_AUTHTOK_REQD => {
            let message = if !combined.is_empty() {
                combined
            } else if status == PAM_AUTH_ERR {
                "Authentication failed".to_owned()
            } else if !strerror.trim().is_empty() {
                strerror.trim().to_owned()
            } else {
                "Authentication denied".to_owned()
            };
            PamAuthResult::Denied { message }
        }
        _ => {
            let message = if !combined.is_empty() {
                combined
            } else if !strerror.trim().is_empty() {
                format!("PAM error ({status}): {}", strerror.trim())
            } else {
                format!("PAM error ({status})")
            };
            PamAuthResult::Error(message)
        }
    }
}

fn combine_pam_messages(error_messages: &[String], info_messages: &[String]) -> String {
    let mut parts = Vec::new();
    for msg in error_messages.iter().chain(info_messages.iter()) {
        let trimmed = msg.trim();
        if !trimmed.is_empty() && !parts.iter().any(|existing: &String| existing == trimmed) {
            parts.push(trimmed.to_owned());
        }
    }
    parts.join(" ")
}

fn is_lockout_message(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("account is locked")
        || lower.contains("account locked")
        || lower.contains("locked due to")
        || lower.contains("lockout")
        || lower.contains("too many failed")
        || lower.contains("left to unlock")
}

#[cfg(target_os = "linux")]
mod linux_pam {
    use std::ffi::{CStr, CString, c_char, c_int, c_void};
    use std::ptr;

    use super::{PAM_SUCCESS, PamAuthResult, SecretBuffer, map_pam_status, zeroize_bytes};

    const PAM_BUF_ERR: c_int = 5;
    const PAM_CONV_ERR: c_int = 19;
    const PAM_PROMPT_ECHO_OFF: c_int = 1;
    const PAM_PROMPT_ECHO_ON: c_int = 2;
    const PAM_ERROR_MSG: c_int = 3;
    const PAM_TEXT_INFO: c_int = 4;
    const PAM_MAX_NUM_MSG: c_int = 32;

    #[repr(C)]
    struct PamHandle {
        _opaque: [u8; 0],
    }

    #[repr(C)]
    struct PamMessage {
        msg_style: c_int,
        msg: *const c_char,
    }

    #[repr(C)]
    struct PamResponse {
        resp: *mut c_char,
        resp_retcode: c_int,
    }

    type PamConvFn = unsafe extern "C" fn(
        num_msg: c_int,
        msg: *mut *const PamMessage,
        resp: *mut *mut PamResponse,
        appdata_ptr: *mut c_void,
    ) -> c_int;

    #[repr(C)]
    struct PamConv {
        conv: Option<PamConvFn>,
        appdata_ptr: *mut c_void,
    }

    #[expect(
        unsafe_code,
        reason = "linking libpam for native Linux session lock authentication"
    )]
    #[link(name = "pam")]
    unsafe extern "C" {
        fn pam_start(
            service_name: *const c_char,
            user: *const c_char,
            pam_conversation: *const PamConv,
            pamh: *mut *mut PamHandle,
        ) -> c_int;
        fn pam_authenticate(pamh: *mut PamHandle, flags: c_int) -> c_int;
        fn pam_acct_mgmt(pamh: *mut PamHandle, flags: c_int) -> c_int;
        fn pam_end(pamh: *mut PamHandle, pam_status: c_int) -> c_int;
        fn pam_strerror(pamh: *mut PamHandle, errnum: c_int) -> *const c_char;
    }

    struct ConvData {
        username: Vec<u8>,
        password: SecretBuffer,
        error_messages: Vec<String>,
        info_messages: Vec<String>,
    }

    impl Drop for ConvData {
        fn drop(&mut self) {
            self.password.clear();
        }
    }

    struct PamHandleGuard {
        handle: *mut PamHandle,
        last_status: c_int,
    }

    impl Drop for PamHandleGuard {
        #[expect(
            unsafe_code,
            reason = "pam_end releases the native libpam session handle"
        )]
        fn drop(&mut self) {
            if !self.handle.is_null() {
                // SAFETY: `self.handle` was initialized by a successful `pam_start` call and is
                // ended exactly once here.
                let _ = unsafe { pam_end(self.handle, self.last_status) };
                self.handle = ptr::null_mut();
            }
        }
    }

    /// Allocates a NUL-terminated C string via `libc::malloc` because Linux-PAM frees
    /// `pam_response.resp` with C `free()`.
    #[expect(
        unsafe_code,
        reason = "PAM contract requires response strings to be heap-allocated with C malloc/calloc"
    )]
    fn alloc_c_bytes(bytes: &[u8]) -> Option<*mut c_char> {
        let len = bytes.len();
        let alloc_len = len.checked_add(1)?;
        // SAFETY: `alloc_len` is non-zero (`len + 1`).
        let raw = unsafe { libc::malloc(alloc_len) }.cast::<u8>();
        if raw.is_null() {
            return None;
        }
        if len > 0 {
            // SAFETY: `bytes.as_ptr()` is valid for `len` bytes and `raw` is a fresh non-overlapping
            // allocation of size `len + 1`.
            unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), raw, len) };
        }
        // SAFETY: `raw.add(len)` is within the `len + 1` allocation.
        let nul_slot = unsafe { raw.add(len) };
        // SAFETY: `nul_slot` is a valid aligned writable pointer to the trailing NUL byte.
        unsafe { ptr::write(nul_slot, 0u8) };
        Some(raw.cast::<c_char>())
    }

    /// Zeroizes and frees any partially constructed `PamResponse` array on conversation failure.
    #[expect(
        unsafe_code,
        reason = "cleaning up C malloc/calloc buffers allocated inside pam_conv on error"
    )]
    fn free_partial_responses(responses: *mut PamResponse, count: usize) {
        if responses.is_null() {
            return;
        }
        for idx in 0..count {
            // SAFETY: `idx < count` is within the allocated `PamResponse` array.
            let slot = unsafe { responses.add(idx) };
            // SAFETY: `slot` points to an initialized `PamResponse` element.
            let resp_ptr = unsafe { (*slot).resp };
            if !resp_ptr.is_null() {
                // SAFETY: `resp_ptr` is a valid NUL-terminated C string allocated by `alloc_c_bytes`.
                let len = unsafe { libc::strlen(resp_ptr) };
                if len > 0 {
                    // SAFETY: `resp_ptr` is valid for `len` writable bytes.
                    let slice =
                        unsafe { std::slice::from_raw_parts_mut(resp_ptr.cast::<u8>(), len) };
                    zeroize_bytes(slice);
                }
                // SAFETY: `resp_ptr` was allocated by `libc::malloc`.
                unsafe { libc::free(resp_ptr.cast::<c_void>()) };
            }
        }
        // SAFETY: `responses` was allocated by `libc::calloc`.
        unsafe { libc::free(responses.cast::<c_void>()) };
    }

    #[expect(
        unsafe_code,
        reason = "Linux-PAM invokes an extern C conversation callback with raw pointers"
    )]
    unsafe extern "C" fn pam_conv_callback(
        num_msg: c_int,
        msg: *mut *const PamMessage,
        resp: *mut *mut PamResponse,
        appdata_ptr: *mut c_void,
    ) -> c_int {
        let outcome = std::panic::catch_unwind(|| {
            if num_msg <= 0
                || num_msg > PAM_MAX_NUM_MSG
                || msg.is_null()
                || resp.is_null()
                || appdata_ptr.is_null()
            {
                return PAM_CONV_ERR;
            }

            let count = usize::try_from(num_msg).unwrap_or(0);
            if count == 0 {
                return PAM_CONV_ERR;
            }

            // SAFETY: `appdata_ptr` points to our `ConvData` living on the stack of `authenticate`
            // for the entire duration of the PAM call, and PAM invokes `conv` synchronously.
            let conv_data = unsafe { &mut *appdata_ptr.cast::<ConvData>() };

            // SAFETY: `count > 0` and `size_of::<PamResponse>() > 0`.
            let resp_array = unsafe { libc::calloc(count, std::mem::size_of::<PamResponse>()) }
                .cast::<PamResponse>();
            if resp_array.is_null() {
                return PAM_BUF_ERR;
            }

            for idx in 0..count {
                // SAFETY: `msg` points to an array of `count` `*const PamMessage` pointers.
                let msg_ptr_slot = unsafe { msg.add(idx) };
                // SAFETY: `msg_ptr_slot` is within the `count`-element array provided by libpam.
                let msg_ptr = unsafe { *msg_ptr_slot };
                if msg_ptr.is_null() {
                    free_partial_responses(resp_array, count);
                    return PAM_CONV_ERR;
                }
                // SAFETY: `msg_ptr` is non-null and valid per the Linux-PAM conversation contract.
                let pam_msg = unsafe { &*msg_ptr };
                // SAFETY: `idx < count` is within `resp_array`.
                let resp_slot = unsafe { resp_array.add(idx) };

                match pam_msg.msg_style {
                    PAM_PROMPT_ECHO_OFF => {
                        let Some(pw_c) = alloc_c_bytes(conv_data.password.as_bytes()) else {
                            free_partial_responses(resp_array, count);
                            return PAM_BUF_ERR;
                        };
                        // SAFETY: `resp_slot` points to a zero-initialized `PamResponse`.
                        unsafe {
                            (*resp_slot).resp = pw_c;
                        }
                    }
                    PAM_PROMPT_ECHO_ON => {
                        let Some(user_c) = alloc_c_bytes(&conv_data.username) else {
                            free_partial_responses(resp_array, count);
                            return PAM_BUF_ERR;
                        };
                        // SAFETY: `resp_slot` points to a zero-initialized `PamResponse`.
                        unsafe {
                            (*resp_slot).resp = user_c;
                        }
                    }
                    PAM_ERROR_MSG => {
                        if !pam_msg.msg.is_null() {
                            // SAFETY: `pam_msg.msg` is a NUL-terminated C string from PAM.
                            let text = unsafe { CStr::from_ptr(pam_msg.msg) }
                                .to_string_lossy()
                                .trim()
                                .to_owned();
                            if !text.is_empty() {
                                conv_data.error_messages.push(text);
                            }
                        }
                    }
                    PAM_TEXT_INFO => {
                        if !pam_msg.msg.is_null() {
                            // SAFETY: `pam_msg.msg` is a NUL-terminated C string from PAM.
                            let text = unsafe { CStr::from_ptr(pam_msg.msg) }
                                .to_string_lossy()
                                .trim()
                                .to_owned();
                            if !text.is_empty() {
                                conv_data.info_messages.push(text);
                            }
                        }
                    }
                    _ => {
                        free_partial_responses(resp_array, count);
                        return PAM_CONV_ERR;
                    }
                }
            }

            // SAFETY: `resp` is a non-null out-pointer provided by libpam.
            unsafe {
                *resp = resp_array;
            }
            PAM_SUCCESS
        });

        outcome.unwrap_or(PAM_CONV_ERR)
    }

    #[expect(
        unsafe_code,
        reason = "pam_strerror returns a static/handle-owned C string describing a PAM error code"
    )]
    fn pam_error_string(handle: *mut PamHandle, status: c_int) -> String {
        // SAFETY: `pam_strerror` accepts either a valid `PamHandle` or null.
        let ptr = unsafe { pam_strerror(handle, status) };
        if ptr.is_null() {
            return String::new();
        }
        // SAFETY: `ptr` is non-null and NUL-terminated per libpam contract.
        unsafe { CStr::from_ptr(ptr) }
            .to_string_lossy()
            .into_owned()
    }

    #[expect(
        unsafe_code,
        reason = "invoking libpam pam_start, pam_authenticate, and pam_acct_mgmt"
    )]
    pub(super) fn authenticate(service: &str, username: &str, password: &[u8]) -> PamAuthResult {
        if service.is_empty() || service.contains('\0') {
            return PamAuthResult::Error("invalid PAM service name".to_owned());
        }
        if username.is_empty() || username.contains('\0') {
            return PamAuthResult::Error("invalid username".to_owned());
        }
        if password.contains(&0u8) {
            return PamAuthResult::Denied {
                message: "Authentication failed".to_owned(),
            };
        }

        let Ok(c_service) = CString::new(service) else {
            return PamAuthResult::Error("invalid PAM service name".to_owned());
        };
        let Ok(c_username) = CString::new(username) else {
            return PamAuthResult::Error("invalid username".to_owned());
        };

        let mut conv_data = ConvData {
            username: username.as_bytes().to_vec(),
            password: SecretBuffer::from_bytes(password),
            error_messages: Vec::new(),
            info_messages: Vec::new(),
        };

        let conv = PamConv {
            conv: Some(pam_conv_callback),
            appdata_ptr: (&raw mut conv_data).cast::<c_void>(),
        };

        let mut raw_handle: *mut PamHandle = ptr::null_mut();
        // SAFETY: `c_service`, `c_username`, `conv`, and `raw_handle` are all valid pointers for
        // the duration of `pam_start`, and `conv_data` outlives `guard`.
        let start_rc = unsafe {
            pam_start(
                c_service.as_ptr(),
                c_username.as_ptr(),
                &raw const conv,
                &raw mut raw_handle,
            )
        };

        if start_rc != PAM_SUCCESS {
            conv_data.password.clear();
            let err_str = pam_error_string(raw_handle, start_rc);
            if !raw_handle.is_null() {
                // SAFETY: `raw_handle` was populated by `pam_start` and must be ended.
                let _ = unsafe { pam_end(raw_handle, start_rc) };
            }
            return map_pam_status(
                start_rc,
                &conv_data.error_messages,
                &conv_data.info_messages,
                &err_str,
            );
        }

        if raw_handle.is_null() {
            conv_data.password.clear();
            return PamAuthResult::Error("pam_start returned a null handle".to_owned());
        }

        let mut guard = PamHandleGuard {
            handle: raw_handle,
            last_status: start_rc,
        };

        // SAFETY: `guard.handle` is a valid active PAM handle and `conv_data` is pinned on stack.
        let auth_rc = unsafe { pam_authenticate(guard.handle, 0) };
        guard.last_status = auth_rc;

        // Immediately zeroize our copy of the password as soon as `pam_authenticate` returns.
        conv_data.password.clear();

        if auth_rc != PAM_SUCCESS {
            let err_str = pam_error_string(guard.handle, auth_rc);
            return map_pam_status(
                auth_rc,
                &conv_data.error_messages,
                &conv_data.info_messages,
                &err_str,
            );
        }

        // SAFETY: `guard.handle` is valid and `pam_authenticate` succeeded.
        let acct_rc = unsafe { pam_acct_mgmt(guard.handle, 0) };
        guard.last_status = acct_rc;

        let err_str = if acct_rc == PAM_SUCCESS {
            String::new()
        } else {
            pam_error_string(guard.handle, acct_rc)
        };
        map_pam_status(
            acct_rc,
            &conv_data.error_messages,
            &conv_data.info_messages,
            &err_str,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zeroize_bytes_overwrites_entire_slice() {
        let mut buf = b"super-secret-password-123".to_vec();
        zeroize_bytes(&mut buf);
        assert!(buf.iter().all(|&b| b == 0));
    }

    #[test]
    fn secret_buffer_utf8_editing_redacted_debug_and_clear() {
        let mut secret = SecretBuffer::new();
        assert!(secret.is_empty());
        assert_eq!(secret.char_count(), 0);

        secret.push_char('p');
        secret.push_char('ä');
        secret.push_char('🔒');
        assert_eq!(secret.char_count(), 3);
        assert_eq!(secret.as_bytes(), "pä🔒".as_bytes());
        assert_eq!(format!("{secret:?}"), "SecretBuffer([REDACTED])");

        assert!(secret.pop_char());
        assert_eq!(secret.char_count(), 2);
        assert_eq!(secret.as_bytes(), "pä".as_bytes());

        assert!(secret.pop_char());
        assert_eq!(secret.as_bytes(), b"p");

        let taken = secret.take_secret();
        assert!(secret.is_empty());
        assert_eq!(taken.as_bytes(), b"p");

        let mut to_clear = SecretBuffer::from_str_secret("hunter2");
        to_clear.clear();
        assert!(to_clear.is_empty());
        assert_eq!(to_clear.len_bytes(), 0);
        assert!(!to_clear.pop_char());
    }

    #[test]
    fn pam_service_resolution_prefers_omarchy_then_falls_back_to_login() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert_eq!(resolve_pam_service_in(dir.path()), FALLBACK_PAM_SERVICE);
        assert!(!is_pam_service_configured_in(
            dir.path(),
            DEFAULT_PAM_SERVICE
        ));

        std::fs::write(dir.path().join(DEFAULT_PAM_SERVICE), "#%PAM-1.0\n").expect("write pam");
        assert_eq!(resolve_pam_service_in(dir.path()), DEFAULT_PAM_SERVICE);
        assert!(is_pam_service_configured_in(
            dir.path(),
            DEFAULT_PAM_SERVICE
        ));
        assert!(!is_pam_service_configured_in(dir.path(), "../passwd"));
        assert!(!is_pam_service_configured_in(dir.path(), ""));
    }

    #[test]
    fn username_resolution_priority_and_sanitization() {
        assert_eq!(
            resolve_username_with(
                Some("alice".to_owned()),
                Some("bob".to_owned()),
                Some("carol".to_owned()),
            ),
            Some("alice".to_owned())
        );
        assert_eq!(
            resolve_username_with(
                Some("   ".to_owned()),
                Some("bob".to_owned()),
                Some("carol".to_owned()),
            ),
            Some("bob".to_owned())
        );
        assert_eq!(
            resolve_username_with(None, Some("bad\0name".to_owned()), Some("carol".to_owned()),),
            Some("carol".to_owned())
        );
        assert_eq!(resolve_username_with(None, None, None), None);
        assert!(current_username().is_some());
    }

    #[test]
    fn map_pam_status_handles_success_denied_faillock_and_errors() {
        assert_eq!(
            map_pam_status(PAM_SUCCESS, &[], &[], ""),
            PamAuthResult::Authenticated
        );

        assert_eq!(
            map_pam_status(PAM_AUTH_ERR, &[], &[], "Authentication failure"),
            PamAuthResult::Denied {
                message: "Authentication failed".to_owned(),
            }
        );

        // `pam_faillock` surfaces lockout messages via PAM_ERROR_MSG / PAM_TEXT_INFO with PAM_AUTH_ERR.
        assert_eq!(
            map_pam_status(
                PAM_AUTH_ERR,
                &["The account is locked due to 10 failed logins.".to_owned()],
                &["(2 minutes left to unlock)".to_owned()],
                "Authentication failure",
            ),
            PamAuthResult::LockedOut {
                message:
                    "The account is locked due to 10 failed logins. (2 minutes left to unlock)"
                        .to_owned(),
            }
        );

        assert_eq!(
            map_pam_status(PAM_MAXTRIES, &[], &[], "Maximum number of tries exceeded"),
            PamAuthResult::LockedOut {
                message: "Maximum number of tries exceeded".to_owned(),
            }
        );

        assert_eq!(
            map_pam_status(PAM_ACCT_EXPIRED, &[], &[], "User account has expired"),
            PamAuthResult::Denied {
                message: "User account has expired".to_owned(),
            }
        );

        assert_eq!(
            map_pam_status(4, &[], &[], "System error"),
            PamAuthResult::Error("PAM error (4): System error".to_owned())
        );
    }

    #[test]
    fn mock_pam_authenticator_tracks_attempts_and_lockout() {
        let auth = MockPamAuthenticator::accepting("correct-horse").with_lockout_after(2);
        assert_eq!(auth.service_name(), DEFAULT_PAM_SERVICE);
        assert!(auth.is_configured());

        assert!(matches!(
            auth.authenticate("alice", b"wrong1"),
            PamAuthResult::Denied { .. }
        ));
        assert!(matches!(
            auth.authenticate("alice", b"wrong2"),
            PamAuthResult::LockedOut { .. }
        ));
        // Even the right password stays locked out once limit reached.
        assert!(matches!(
            auth.authenticate("alice", b"correct-horse"),
            PamAuthResult::LockedOut { .. }
        ));
        assert_eq!(auth.call_count(), 3);

        let fresh = MockPamAuthenticator::accepting("secret");
        assert_eq!(
            fresh.authenticate("alice", b"secret"),
            PamAuthResult::Authenticated
        );
    }

    #[test]
    fn secret_buffer_manual_reallocation_grows_beyond_initial_capacity() {
        let mut secret = SecretBuffer::new();
        let expected: String = (0..180)
            .map(|i| if i % 5 == 0 { 'é' } else { 'a' })
            .collect();
        for ch in expected.chars() {
            secret.push_char(ch);
        }
        assert_eq!(secret.char_count(), 180);
        assert_eq!(secret.as_bytes(), expected.as_bytes());
        assert!(secret.len_bytes() > INITIAL_SECRET_CAPACITY);

        secret.clear();
        assert!(secret.is_empty());
        assert_eq!(secret.len_bytes(), 0);
    }
}
