//! Native PolicyKit1 Authentication Agent (`org.freedesktop.PolicyKit1.AuthenticationAgent`)
//! and LUKS encrypted drive unlock helper (`omarchy-drive-unlock` via `udisksctl` stdin).

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex, RwLock};

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::oneshot;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};
use zbus::{Connection, Proxy};
use zeroize::Zeroize;

use crate::ServiceError;

pub const POLKIT_BUS_NAME: &str = "org.freedesktop.PolicyKit1";
pub const POLKIT_AUTHORITY_PATH: &str = "/org/freedesktop/PolicyKit1/Authority";
pub const POLKIT_AUTHORITY_INTERFACE: &str = "org.freedesktop.PolicyKit1.Authority";
pub const POLKIT_AGENT_PATH: &str = "/org/freedesktop/PolicyKit1/AuthenticationAgent";
pub const POLKIT_AGENT_INTERFACE: &str = "org.freedesktop.PolicyKit1.AuthenticationAgent";
pub const DEFAULT_POLKIT_HELPER_PATH: &str = "/usr/lib/polkit-1/polkit-agent-helper-1";
pub const DEFAULT_UDISKSCTL_PROGRAM: &str = "udisksctl";

const LOGIND_BUS_NAME: &str = "org.freedesktop.login1";
const LOGIND_MANAGER_PATH: &str = "/org/freedesktop/login1";
const LOGIND_MANAGER_INTERFACE: &str = "org.freedesktop.login1.Manager";
const LOGIND_SESSION_INTERFACE: &str = "org.freedesktop.login1.Session";

/// D-Bus error returned from `BeginAuthentication` when cancelled or failed.
#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.freedesktop.PolicyKit1.Error")]
pub enum PolkitDbusError {
    #[zbus(error)]
    ZBus(zbus::Error),
    Cancelled(String),
    Failed(String),
}

/// Distinguishes standard Polkit authorization prompts from `omarchy-drive-unlock` LUKS prompts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum PolkitPromptKind {
    Polkit,
    DriveUnlock { device: String, label: String },
}

/// Resolved user identity eligible to authenticate a Polkit request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolkitIdentity {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uid: Option<u32>,
    pub username: String,
}

/// Lifecycle state of an active [`PolkitPrompt`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", content = "message", rename_all = "kebab-case")]
pub enum PolkitPromptStatus {
    #[default]
    AwaitingInput,
    Authenticating,
    Error(String),
}

/// Active or queued authentication prompt displayed to the user.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolkitPrompt {
    pub cookie: String,
    pub kind: PolkitPromptKind,
    pub action_id: String,
    pub message: String,
    pub icon_name: String,
    pub identities: Vec<PolkitIdentity>,
    pub selected_identity: String,
    pub status: PolkitPromptStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_text: Option<String>,
    #[serde(default)]
    pub echo_on: bool,
}

/// Reactive snapshot of the Polkit agent state and pending prompt queue.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolkitSnapshot {
    pub registered: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active: Option<PolkitPrompt>,
    pub queue: Vec<PolkitPrompt>,
}

/// Configurable helper binary paths (overridable for deterministic offline unit tests).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PolkitHelperConfig {
    pub polkit_helper_program: PathBuf,
    pub udisksctl_program: PathBuf,
}

impl Default for PolkitHelperConfig {
    fn default() -> Self {
        Self {
            polkit_helper_program: PathBuf::from(DEFAULT_POLKIT_HELPER_PATH),
            udisksctl_program: PathBuf::from(DEFAULT_UDISKSCTL_PROGRAM),
        }
    }
}

/// Parsed message emitted on stdout by `polkit-agent-helper-1`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HelperLine {
    PamPromptEchoOff(String),
    PamPromptEchoOn(String),
    PamErrorMsg(String),
    PamTextInfo(String),
    Success,
    Failure,
    Unknown(String),
}

/// Parses a single stdout line from `/usr/lib/polkit-1/polkit-agent-helper-1`.
#[must_use]
pub fn parse_helper_line(line: &str) -> HelperLine {
    let trimmed = line.trim_end_matches(['\r', '\n']);
    if trimmed == "SUCCESS" {
        return HelperLine::Success;
    }
    if trimmed == "FAILURE" {
        return HelperLine::Failure;
    }
    if let Some(rest) = trimmed.strip_prefix("PAM_PROMPT_ECHO_OFF") {
        return HelperLine::PamPromptEchoOff(rest.trim().to_owned());
    }
    if let Some(rest) = trimmed.strip_prefix("PAM_PROMPT_ECHO_ON") {
        return HelperLine::PamPromptEchoOn(rest.trim().to_owned());
    }
    if let Some(rest) = trimmed.strip_prefix("PAM_ERROR_MSG") {
        return HelperLine::PamErrorMsg(rest.trim().to_owned());
    }
    if let Some(rest) = trimmed.strip_prefix("PAM_TEXT_INFO") {
        return HelperLine::PamTextInfo(rest.trim().to_owned());
    }
    HelperLine::Unknown(trimmed.to_owned())
}

/// Outcome of a single authentication or drive-unlock attempt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SubmitOutcome {
    Succeeded,
    Failed(String),
    Cancelled,
}

/// Guarded byte buffer that overwrites its contents with zeroes on drop or explicit clear.
pub struct SecretBytes(Vec<u8>);

impl SecretBytes {
    /// Wraps raw secret bytes for zeroization on drop.
    #[must_use]
    pub fn from_string(mut secret: String) -> Self {
        let bytes = std::mem::take(&mut secret).into_bytes();
        secret.zeroize();
        Self(bytes)
    }

    /// Returns a read-only view of the secret bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// Immediately overwrites every byte in the buffer with `0` and clears the length.
    pub fn zeroize_now(&mut self) {
        self.0.zeroize();
    }
}

impl Drop for SecretBytes {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

/// Looks up a Unix username for `uid` by scanning `/etc/passwd` (100% safe Rust, no libc FFI).
#[must_use]
pub fn lookup_username_by_uid(uid: u32) -> Option<String> {
    let contents = fs::read_to_string("/etc/passwd").ok()?;
    parse_username_from_passwd(&contents, uid)
}

/// Parses an `/etc/passwd`-formatted string to resolve `uid` -> username.
#[must_use]
pub fn parse_username_from_passwd(passwd: &str, uid: u32) -> Option<String> {
    for line in passwd.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut fields = trimmed.split(':');
        let name = fields.next()?;
        let _pw = fields.next()?;
        let uid_field = fields.next()?;
        if uid_field.parse::<u32>().ok() == Some(uid) && !name.is_empty() {
            return Some(name.to_owned());
        }
    }
    None
}

/// Resolves Polkit `identities` tuples (`a(sa{sv})`) into structured [`PolkitIdentity`] entries.
#[must_use]
pub fn parse_polkit_identities(
    raw: &[(String, HashMap<String, OwnedValue>)],
) -> Vec<PolkitIdentity> {
    let mut out = Vec::new();
    for (kind, details) in raw {
        if kind == "unix-user" {
            let uid = details.get("uid").and_then(value_as_u32);
            let username = uid
                .and_then(lookup_username_by_uid)
                .or_else(|| uid.map(|u| u.to_string()))
                .unwrap_or_else(|| "root".to_owned());
            out.push(PolkitIdentity {
                kind: kind.clone(),
                uid,
                username,
            });
        }
    }
    out
}

fn value_as_u32(val: &OwnedValue) -> Option<u32> {
    if let Ok(v) = u32::try_from(val) {
        return Some(v);
    }
    if let Ok(v) = i32::try_from(val) {
        return u32::try_from(v).ok();
    }
    None
}

fn select_default_identity(identities: &[PolkitIdentity]) -> String {
    if let Ok(current_user) = std::env::var("USER")
        && let Some(matched) = identities.iter().find(|id| id.username == current_user)
    {
        return matched.username.clone();
    }
    identities
        .first()
        .map(|id| id.username.clone())
        .unwrap_or_else(|| "root".to_owned())
}

type Subscriber = Arc<dyn Fn(&PolkitSnapshot) + Send + Sync>;

struct PromptEntry {
    prompt: PolkitPrompt,
    reply_tx: Option<oneshot::Sender<Result<(), PolkitDbusError>>>,
}

struct PolkitState {
    registered: bool,
    prompts: VecDeque<PromptEntry>,
}

impl PolkitState {
    fn snapshot(&self) -> PolkitSnapshot {
        let queue: Vec<PolkitPrompt> = self.prompts.iter().map(|e| e.prompt.clone()).collect();
        let active = queue.first().cloned();
        PolkitSnapshot {
            registered: self.registered,
            active,
            queue,
        }
    }
}

struct PolkitAgentInner {
    helpers: PolkitHelperConfig,
    state: RwLock<PolkitState>,
    active_cancels: Mutex<HashMap<String, oneshot::Sender<()>>>,
    subscribers: Mutex<Vec<Subscriber>>,
    connection: Mutex<Option<Connection>>,
    session_id: Mutex<Option<String>>,
    rt_handle: Mutex<Option<tokio::runtime::Handle>>,
}

impl PolkitAgentInner {
    fn notify(&self) {
        let snap = self
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .snapshot();
        let listeners: Vec<Subscriber> = self
            .subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        for cb in listeners {
            cb(&snap);
        }
    }

    fn enqueue_polkit_prompt(
        &self,
        action_id: String,
        message: String,
        icon_name: String,
        cookie: String,
        identities: Vec<PolkitIdentity>,
        reply_tx: Option<oneshot::Sender<Result<(), PolkitDbusError>>>,
    ) {
        let selected_identity = select_default_identity(&identities);
        let prompt = PolkitPrompt {
            cookie,
            kind: PolkitPromptKind::Polkit,
            action_id,
            message,
            icon_name,
            identities,
            selected_identity,
            status: PolkitPromptStatus::AwaitingInput,
            prompt_text: None,
            echo_on: false,
        };
        {
            let mut st = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            // Polkit prompts take priority ahead of queued DriveUnlock prompts (matching Omarchy).
            let insert_pos = st
                .prompts
                .iter()
                .position(|p| matches!(p.prompt.kind, PolkitPromptKind::DriveUnlock { .. }))
                .unwrap_or(st.prompts.len());
            st.prompts
                .insert(insert_pos, PromptEntry { prompt, reply_tx });
        }
        self.notify();
    }

    fn cancel_prompt(&self, cookie: &str, reason: &str) -> bool {
        if let Some(cancel_tx) = self
            .active_cancels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(cookie)
        {
            let _ = cancel_tx.send(());
        }

        let removed = {
            let mut st = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(pos) = st.prompts.iter().position(|e| e.prompt.cookie == cookie) {
                st.prompts.remove(pos)
            } else {
                None
            }
        };

        if let Some(entry) = removed {
            if let Some(tx) = entry.reply_tx {
                let _ = tx.send(Err(PolkitDbusError::Cancelled(reason.to_owned())));
            }
            self.notify();
            true
        } else {
            false
        }
    }

    fn complete_prompt_success(&self, cookie: &str) {
        let _ = self
            .active_cancels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(cookie);

        let removed = {
            let mut st = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(pos) = st.prompts.iter().position(|e| e.prompt.cookie == cookie) {
                st.prompts.remove(pos)
            } else {
                None
            }
        };

        if let Some(entry) = removed {
            if let Some(tx) = entry.reply_tx {
                let _ = tx.send(Ok(()));
            }
            self.notify();
        }
    }

    fn mark_prompt_status(&self, cookie: &str, status: PolkitPromptStatus) -> bool {
        let updated = {
            let mut st = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(entry) = st.prompts.iter_mut().find(|e| e.prompt.cookie == cookie) {
                entry.prompt.status = status;
                true
            } else {
                false
            }
        };
        if updated {
            self.notify();
        }
        updated
    }

    fn cancel_all(&self) {
        let cancels: Vec<oneshot::Sender<()>> = self
            .active_cancels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain()
            .map(|(_, tx)| tx)
            .collect();
        for tx in cancels {
            let _ = tx.send(());
        }

        let entries: Vec<PromptEntry> = {
            let mut st = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.prompts.drain(..).collect()
        };
        for entry in entries {
            if let Some(tx) = entry.reply_tx {
                let _ = tx.send(Err(PolkitDbusError::Cancelled(
                    "Polkit agent shutting down".to_owned(),
                )));
            }
        }
    }
}

struct PolkitDbusInterface {
    inner: Arc<PolkitAgentInner>,
}

#[zbus::interface(name = "org.freedesktop.PolicyKit1.AuthenticationAgent")]
impl PolkitDbusInterface {
    #[zbus(name = "BeginAuthentication")]
    async fn begin_authentication(
        &self,
        action_id: String,
        message: String,
        icon_name: String,
        _details: HashMap<String, String>,
        cookie: String,
        identities: Vec<(String, HashMap<String, OwnedValue>)>,
    ) -> Result<(), PolkitDbusError> {
        let resolved = parse_polkit_identities(&identities);
        let (reply_tx, reply_rx) = oneshot::channel();
        self.inner.enqueue_polkit_prompt(
            action_id,
            message,
            icon_name,
            cookie,
            resolved,
            Some(reply_tx),
        );
        match reply_rx.await {
            Ok(result) => result,
            Err(_) => Err(PolkitDbusError::Cancelled(
                "Authentication prompt dropped".to_owned(),
            )),
        }
    }

    #[zbus(name = "CancelAuthentication")]
    async fn cancel_authentication(&self, cookie: String) -> Result<(), PolkitDbusError> {
        self.inner
            .cancel_prompt(&cookie, "Cancelled by polkit authority");
        Ok(())
    }
}

/// Native PolicyKit1 Authentication Agent and encrypted drive-unlock coordinator.
pub struct PolkitAgent {
    inner: Arc<PolkitAgentInner>,
}

impl PolkitAgent {
    /// Creates an offline [`PolkitAgent`] without connecting to the system D-Bus (ideal for
    /// unit tests and headless execution).
    #[must_use]
    pub fn offline() -> Self {
        Self::offline_with_helpers(PolkitHelperConfig::default())
    }

    /// Creates an offline [`PolkitAgent`] with custom helper binary paths (for deterministic
    /// mock-script tests).
    #[must_use]
    pub fn offline_with_helpers(helpers: PolkitHelperConfig) -> Self {
        Self {
            inner: Arc::new(PolkitAgentInner {
                helpers,
                state: RwLock::new(PolkitState {
                    registered: false,
                    prompts: VecDeque::new(),
                }),
                active_cancels: Mutex::new(HashMap::new()),
                subscribers: Mutex::new(Vec::new()),
                connection: Mutex::new(None),
                session_id: Mutex::new(None),
                rt_handle: Mutex::new(None),
            }),
        }
    }

    /// Returns a cloned snapshot of registration status and queued prompts.
    #[must_use]
    pub fn snapshot(&self) -> PolkitSnapshot {
        self.inner
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .snapshot()
    }

    /// Registers a reactive listener notified whenever the prompt queue or status changes.
    pub fn subscribe(&self, callback: impl Fn(&PolkitSnapshot) + Send + Sync + 'static) {
        self.inner
            .subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(Arc::new(callback));
    }

    /// Connects to the system D-Bus, exports `org.freedesktop.PolicyKit1.AuthenticationAgent` at
    /// `/org/freedesktop/PolicyKit1/AuthenticationAgent`, and registers with
    /// `org.freedesktop.PolicyKit1.Authority` for the active logind session.
    ///
    /// # Errors
    /// Returns [`ServiceError::Dbus`] if the system bus, session ID lookup, or authority
    /// registration fails.
    pub async fn register(&self, rt: &tokio::runtime::Handle) -> Result<(), ServiceError> {
        let conn = Connection::system()
            .await
            .map_err(|e| ServiceError::Dbus(format!("system bus unavailable: {e}")))?;

        let session_id = resolve_session_id(&conn).await?;
        let iface = PolkitDbusInterface {
            inner: Arc::clone(&self.inner),
        };
        conn.object_server()
            .at(POLKIT_AGENT_PATH, iface)
            .await
            .map_err(|e| ServiceError::Dbus(format!("failed to export polkit agent: {e}")))?;

        let authority = Proxy::new(
            &conn,
            POLKIT_BUS_NAME,
            POLKIT_AUTHORITY_PATH,
            POLKIT_AUTHORITY_INTERFACE,
        )
        .await
        .map_err(|e| ServiceError::Dbus(format!("polkit authority proxy failed: {e}")))?;

        let locale = std::env::var("LC_ALL")
            .or_else(|_| std::env::var("LANG"))
            .unwrap_or_default();
        let mut subject_details: HashMap<&str, Value<'_>> = HashMap::new();
        subject_details.insert("session-id", Value::from(session_id.as_str()));

        authority
            .call_method(
                "RegisterAuthenticationAgent",
                &(
                    ("unix-session", subject_details),
                    locale.as_str(),
                    POLKIT_AGENT_PATH,
                ),
            )
            .await
            .map_err(|e| ServiceError::Dbus(format!("RegisterAuthenticationAgent failed: {e}")))?;

        *self
            .inner
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(conn);
        *self
            .inner
            .session_id
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(session_id);
        *self
            .inner
            .rt_handle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(rt.clone());
        {
            let mut st = self
                .inner
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.registered = true;
        }
        self.inner.notify();
        Ok(())
    }

    /// Unregisters the Polkit authentication agent cleanly from `org.freedesktop.PolicyKit1.Authority`.
    pub async fn unregister(&self) {
        self.inner.cancel_all();
        let conn = self
            .inner
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        let session_id = self
            .inner
            .session_id
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();

        {
            let mut st = self
                .inner
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.registered = false;
        }
        self.inner.notify();

        if let (Some(conn), Some(session_id)) = (conn, session_id) {
            unregister_on_connection(&conn, &session_id).await;
        }
    }

    /// Enqueues a synthetic Polkit prompt directly (useful for deterministic offline testing).
    pub fn enqueue_test_prompt(
        &self,
        cookie: impl Into<String>,
        action_id: impl Into<String>,
        message: impl Into<String>,
        icon_name: impl Into<String>,
        identities: Vec<PolkitIdentity>,
    ) -> oneshot::Receiver<Result<(), PolkitDbusError>> {
        let (tx, rx) = oneshot::channel();
        self.inner.enqueue_polkit_prompt(
            action_id.into(),
            message.into(),
            icon_name.into(),
            cookie.into(),
            identities,
            Some(tx),
        );
        rx
    }

    /// Queues an encrypted drive unlock prompt (`omarchy-drive-unlock`) returning its cookie.
    /// Duplicate requests for the same `device` reuse the existing cookie.
    pub fn unlock_drive(&self, device: impl Into<String>, label: impl Into<String>) -> String {
        let device = device.into();
        let label = label.into();
        let cookie = format!("drive-unlock:{device}");
        let inserted = {
            let mut st = self
                .inner
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if st.prompts.iter().any(|e| e.prompt.cookie == cookie) {
                false
            } else {
                st.prompts.push_back(PromptEntry {
                    prompt: PolkitPrompt {
                        cookie: cookie.clone(),
                        kind: PolkitPromptKind::DriveUnlock {
                            device,
                            label: label.clone(),
                        },
                        action_id: "org.omarchy.drive-unlock".to_owned(),
                        message: format!("Unlock {label}"),
                        icon_name: "drive-harddisk-encrypted".to_owned(),
                        identities: Vec::new(),
                        selected_identity: String::new(),
                        status: PolkitPromptStatus::AwaitingInput,
                        prompt_text: Some("Passphrase".to_owned()),
                        echo_on: false,
                    },
                    reply_tx: None,
                });
                true
            }
        };
        if inserted {
            self.inner.notify();
        }
        cookie
    }

    /// Selects a different eligible user identity for the prompt identified by `cookie`.
    pub fn select_identity(&self, cookie: &str, username: &str) -> bool {
        let updated = {
            let mut st = self
                .inner
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(entry) = st.prompts.iter_mut().find(|e| e.prompt.cookie == cookie)
                && entry
                    .prompt
                    .identities
                    .iter()
                    .any(|id| id.username == username)
            {
                entry.prompt.selected_identity = username.to_owned();
                true
            } else {
                false
            }
        };
        if updated {
            self.inner.notify();
        }
        updated
    }

    /// Cancels an active or queued prompt, killing any in-flight helper process and replying
    /// cleanly to `BeginAuthentication`.
    pub fn cancel(&self, cookie: &str) -> bool {
        self.inner
            .cancel_prompt(cookie, "Authentication cancelled by user")
    }

    /// Submits credentials for `cookie`.
    ///
    /// - For Polkit prompts: spawns `polkit-agent-helper-1 <username>`, writes
    ///   `<cookie>\n<password>\n` to stdin, zeroizes password bytes immediately, and parses the
    ///   PAM line protocol (`PAM_PROMPT_ECHO_OFF` / `PAM_ERROR_MSG` / `SUCCESS` / `FAILURE`).
    ///   On `FAILURE`, keeps the prompt active in `Error(...)` state so the user can retry.
    /// - For `DriveUnlock` prompts: spawns `udisksctl unlock --no-user-interaction -b <device> --key-file /dev/stdin`,
    ///   writes passphrase ONLY on stdin (never argv), and zeroizes password bytes immediately.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if `cookie` is unknown or spawning the helper fails.
    pub async fn submit(
        &self,
        cookie: &str,
        username: &str,
        password: String,
    ) -> Result<SubmitOutcome, ServiceError> {
        let mut secret = SecretBytes::from_string(password);

        let prompt_kind = {
            let st = self
                .inner
                .state
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.prompts
                .iter()
                .find(|e| e.prompt.cookie == cookie)
                .map(|e| (e.prompt.kind.clone(), e.prompt.selected_identity.clone()))
        }
        .ok_or_else(|| {
            secret.zeroize_now();
            ServiceError::InvalidArgs(format!("unknown polkit prompt cookie: {cookie}"))
        })?;

        let (kind, fallback_user) = prompt_kind;
        let effective_user = if username.trim().is_empty() {
            fallback_user
        } else {
            username.trim().to_owned()
        };

        self.inner
            .mark_prompt_status(cookie, PolkitPromptStatus::Authenticating);

        let (cancel_tx, cancel_rx) = oneshot::channel();
        {
            let mut map = self
                .inner
                .active_cancels
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(prev) = map.insert(cookie.to_owned(), cancel_tx) {
                let _ = prev.send(());
            }
        }

        let outcome = match kind {
            PolkitPromptKind::Polkit => {
                run_polkit_helper(
                    &self.inner.helpers.polkit_helper_program,
                    cookie,
                    &effective_user,
                    secret,
                    cancel_rx,
                )
                .await
            }
            PolkitPromptKind::DriveUnlock { device, .. } => {
                run_udisks_unlock(
                    &self.inner.helpers.udisksctl_program,
                    &device,
                    secret,
                    cancel_rx,
                )
                .await
            }
        };

        let _ = self
            .inner
            .active_cancels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(cookie);

        match outcome {
            Ok(SubmitOutcome::Succeeded) => {
                self.inner.complete_prompt_success(cookie);
                Ok(SubmitOutcome::Succeeded)
            }
            Ok(SubmitOutcome::Failed(msg)) => {
                self.inner
                    .mark_prompt_status(cookie, PolkitPromptStatus::Error(msg.clone()));
                Ok(SubmitOutcome::Failed(msg))
            }
            Ok(SubmitOutcome::Cancelled) => Ok(SubmitOutcome::Cancelled),
            Err(err) => {
                self.inner
                    .mark_prompt_status(cookie, PolkitPromptStatus::Error(err.to_string()));
                Err(err)
            }
        }
    }
}

impl Drop for PolkitAgent {
    fn drop(&mut self) {
        self.inner.cancel_all();
        let conn = self
            .inner
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        let session_id = self
            .inner
            .session_id
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        let rt = self
            .inner
            .rt_handle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();

        if let (Some(conn), Some(session_id), Some(rt)) = (conn, session_id, rt) {
            rt.spawn(async move {
                unregister_on_connection(&conn, &session_id).await;
            });
        }
    }
}

async fn unregister_on_connection(conn: &Connection, session_id: &str) {
    if let Ok(authority) = Proxy::new(
        conn,
        POLKIT_BUS_NAME,
        POLKIT_AUTHORITY_PATH,
        POLKIT_AUTHORITY_INTERFACE,
    )
    .await
    {
        let mut subject_details: HashMap<&str, Value<'_>> = HashMap::new();
        subject_details.insert("session-id", Value::from(session_id));
        let _ = authority
            .call_method(
                "UnregisterAuthenticationAgent",
                &(("unix-session", subject_details), POLKIT_AGENT_PATH),
            )
            .await;
    }
    let _ = conn
        .object_server()
        .remove::<PolkitDbusInterface, _>(POLKIT_AGENT_PATH)
        .await;
}

async fn resolve_session_id(conn: &Connection) -> Result<String, ServiceError> {
    if let Ok(session_id) = std::env::var("XDG_SESSION_ID")
        && !session_id.trim().is_empty()
    {
        return Ok(session_id.trim().to_owned());
    }

    let manager = Proxy::new(
        conn,
        LOGIND_BUS_NAME,
        LOGIND_MANAGER_PATH,
        LOGIND_MANAGER_INTERFACE,
    )
    .await
    .map_err(|e| ServiceError::Dbus(format!("logind manager proxy failed: {e}")))?;

    let reply = manager
        .call_method("GetSessionByPID", &(std::process::id(),))
        .await
        .map_err(|e| ServiceError::Dbus(format!("logind GetSessionByPID failed: {e}")))?;
    let session_path: OwnedObjectPath = reply
        .body()
        .deserialize()
        .map_err(|e| ServiceError::Dbus(format!("invalid logind session path: {e}")))?;

    let session_proxy = Proxy::new(
        conn,
        LOGIND_BUS_NAME,
        session_path,
        LOGIND_SESSION_INTERFACE,
    )
    .await
    .map_err(|e| ServiceError::Dbus(format!("logind session proxy failed: {e}")))?;
    let id: String = session_proxy
        .get_property("Id")
        .await
        .map_err(|e| ServiceError::Dbus(format!("logind Session.Id lookup failed: {e}")))?;
    if id.trim().is_empty() {
        return Err(ServiceError::Dbus(
            "logind returned empty session id".to_owned(),
        ));
    }
    Ok(id)
}

async fn run_polkit_helper(
    program: &PathBuf,
    cookie: &str,
    username: &str,
    mut secret: SecretBytes,
    mut cancel_rx: oneshot::Receiver<()>,
) -> Result<SubmitOutcome, ServiceError> {
    let mut child = Command::new(program)
        .arg(username)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;

    if let Some(mut stdin) = child.stdin.take() {
        let mut payload = Vec::with_capacity(cookie.len() + secret.as_bytes().len() + 2);
        payload.extend_from_slice(cookie.as_bytes());
        payload.push(b'\n');
        payload.extend_from_slice(secret.as_bytes());
        payload.push(b'\n');
        secret.zeroize_now();
        let write_res = stdin.write_all(&payload).await;
        payload.zeroize();
        let flush_res = stdin.flush().await;
        drop(stdin);
        if let Err(err) = write_res.and(flush_res) {
            tracing::debug!(error = %err, "polkit helper closed stdin early");
        }
    } else {
        secret.zeroize_now();
    }

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| ServiceError::Dbus("polkit helper missing stdout".to_owned()))?;
    let mut lines = BufReader::new(stdout).lines();

    let mut saw_success = false;
    let mut saw_failure = false;
    let mut last_error: Option<String> = None;

    loop {
        tokio::select! {
            _ = &mut cancel_rx => {
                let _ = child.start_kill();
                let _ = child.wait().await;
                return Ok(SubmitOutcome::Cancelled);
            }
            next = lines.next_line() => {
                match next {
                    Ok(Some(line)) => {
                        match parse_helper_line(&line) {
                            HelperLine::Success => {
                                saw_success = true;
                                break;
                            }
                            HelperLine::Failure => {
                                saw_failure = true;
                                break;
                            }
                            HelperLine::PamErrorMsg(msg) if !msg.is_empty() => {
                                last_error = Some(msg);
                            }
                            HelperLine::PamPromptEchoOff(_)
                            | HelperLine::PamPromptEchoOn(_)
                            | HelperLine::PamTextInfo(_)
                            | HelperLine::PamErrorMsg(_)
                            | HelperLine::Unknown(_) => {}
                        }
                    }
                    Ok(None) => break,
                    Err(err) => {
                        let _ = child.start_kill();
                        let _ = child.wait().await;
                        return Err(ServiceError::Io(err));
                    }
                }
            }
        }
    }

    let status = tokio::select! {
        _ = &mut cancel_rx => {
            let _ = child.start_kill();
            let _ = child.wait().await;
            return Ok(SubmitOutcome::Cancelled);
        }
        st = child.wait() => st?,
    };

    if saw_success || (!saw_failure && status.success()) {
        Ok(SubmitOutcome::Succeeded)
    } else {
        Ok(SubmitOutcome::Failed(
            last_error.unwrap_or_else(|| "Authentication failed".to_owned()),
        ))
    }
}

async fn run_udisks_unlock(
    program: &PathBuf,
    device: &str,
    mut secret: SecretBytes,
    mut cancel_rx: oneshot::Receiver<()>,
) -> Result<SubmitOutcome, ServiceError> {
    let mut child = Command::new(program)
        .args([
            "unlock",
            "--no-user-interaction",
            "-b",
            device,
            "--key-file",
            "/dev/stdin",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;

    if let Some(mut stdin) = child.stdin.take() {
        let write_res = stdin.write_all(secret.as_bytes()).await;
        secret.zeroize_now();
        let flush_res = stdin.flush().await;
        drop(stdin);
        if let Err(err) = write_res.and(flush_res) {
            tracing::debug!(error = %err, "udisksctl closed stdin early");
        }
    } else {
        secret.zeroize_now();
    }

    let mut stderr_pipe = child.stderr.take();
    let stderr_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stderr_pipe.take() {
            let _ = pipe.read_to_end(&mut buf).await;
        }
        buf
    });

    let status = tokio::select! {
        _ = &mut cancel_rx => {
            let _ = child.start_kill();
            let _ = child.wait().await;
            stderr_task.abort();
            return Ok(SubmitOutcome::Cancelled);
        }
        st = child.wait() => st?,
    };

    let stderr_bytes = stderr_task.await.unwrap_or_default();
    if status.success() {
        Ok(SubmitOutcome::Succeeded)
    } else {
        let stderr = String::from_utf8_lossy(&stderr_bytes).trim().to_owned();
        let msg = if stderr.is_empty() {
            "Incorrect passphrase".to_owned()
        } else {
            stderr
        };
        Ok(SubmitOutcome::Failed(msg))
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn write_executable_script(dir: &tempfile::TempDir, name: &str, body: &str) -> PathBuf {
        let path = dir.path().join(name);
        fs::write(&path, body).expect("write mock script");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod");
        path
    }

    #[test]
    fn parses_helper_line_protocol_and_passwd_entries() {
        assert_eq!(
            parse_helper_line("PAM_PROMPT_ECHO_OFF Password: \n"),
            HelperLine::PamPromptEchoOff("Password:".to_owned())
        );
        assert_eq!(
            parse_helper_line("PAM_PROMPT_ECHO_ON Verification code:"),
            HelperLine::PamPromptEchoOn("Verification code:".to_owned())
        );
        assert_eq!(
            parse_helper_line("PAM_ERROR_MSG Incorrect password"),
            HelperLine::PamErrorMsg("Incorrect password".to_owned())
        );
        assert_eq!(
            parse_helper_line("PAM_TEXT_INFO Touch sensor"),
            HelperLine::PamTextInfo("Touch sensor".to_owned())
        );
        assert_eq!(parse_helper_line("SUCCESS\n"), HelperLine::Success);
        assert_eq!(parse_helper_line("FAILURE\r\n"), HelperLine::Failure);

        let passwd =
            "root:x:0:0:root:/root:/bin/bash\nalice:x:1000:1000:Alice:/home/alice:/bin/zsh\n";
        assert_eq!(
            parse_username_from_passwd(passwd, 1000).as_deref(),
            Some("alice")
        );
        assert_eq!(parse_username_from_passwd(passwd, 9999), None);
    }

    #[test]
    fn zeroizes_secret_bytes_buffer_immediately() {
        let mut secret = SecretBytes::from_string("top-secret-passphrase".to_owned());
        assert_eq!(secret.as_bytes(), b"top-secret-passphrase");
        secret.zeroize_now();
        assert!(secret.as_bytes().is_empty());
    }

    #[test]
    fn handles_polkit_retry_success_and_cancellation_offline() {
        let dir = tempfile::tempdir().expect("tempdir");
        let helper = write_executable_script(
            &dir,
            "mock-polkit-helper.sh",
            r#"#!/bin/sh
IFS= read -r cookie
IFS= read -r password
echo "PAM_PROMPT_ECHO_OFF Password:"
if [ "$cookie" = "cookie-1" ] && [ "$password" = "correct-horse" ]; then
  echo "SUCCESS"
  exit 0
else
  echo "PAM_ERROR_MSG Wrong password"
  echo "FAILURE"
  exit 1
fi
"#,
        );

        let agent = PolkitAgent::offline_with_helpers(PolkitHelperConfig {
            polkit_helper_program: helper,
            udisksctl_program: PathBuf::from("udisksctl"),
        });

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("rt");

        let reply1 = agent.enqueue_test_prompt(
            "cookie-1",
            "org.freedesktop.policykit.exec",
            "Authentication is required to run /usr/bin/pacman",
            "security-high",
            vec![PolkitIdentity {
                kind: "unix-user".to_owned(),
                uid: Some(1000),
                username: "alice".to_owned(),
            }],
        );
        let reply2 = agent.enqueue_test_prompt(
            "cookie-2",
            "org.freedesktop.policykit.exec",
            "Second queued prompt",
            "security-high",
            vec![PolkitIdentity {
                kind: "unix-user".to_owned(),
                uid: Some(0),
                username: "root".to_owned(),
            }],
        );
        assert_eq!(agent.snapshot().queue.len(), 2);
        assert_eq!(
            agent.snapshot().active.as_ref().map(|p| p.cookie.as_str()),
            Some("cookie-1")
        );

        // Wrong password returns Failure and retains prompt in Error state for retry.
        let wrong = rt
            .block_on(agent.submit("cookie-1", "alice", "wrong-pass".to_owned()))
            .expect("submit wrong");
        assert_eq!(wrong, SubmitOutcome::Failed("Wrong password".to_owned()));
        assert_eq!(
            agent.snapshot().active.as_ref().map(|p| &p.status),
            Some(&PolkitPromptStatus::Error("Wrong password".to_owned()))
        );

        // Retry with correct password succeeds and resolves BeginAuthentication reply.
        let right = rt
            .block_on(agent.submit("cookie-1", "alice", "correct-horse".to_owned()))
            .expect("submit right");
        assert_eq!(right, SubmitOutcome::Succeeded);
        assert!(rt.block_on(reply1).expect("reply1 channel").is_ok());
        assert_eq!(agent.snapshot().queue.len(), 1);

        // Cancelling cookie-2 removes it and resolves BeginAuthentication with Cancelled error.
        assert!(agent.cancel("cookie-2"));
        let cancel_res = rt.block_on(reply2).expect("reply2 channel");
        assert!(matches!(cancel_res, Err(PolkitDbusError::Cancelled(_))));
        assert!(agent.snapshot().queue.is_empty());
    }

    #[test]
    fn cancels_in_flight_helper_process_cleanly() {
        let dir = tempfile::tempdir().expect("tempdir");
        let helper = write_executable_script(
            &dir,
            "slow-polkit-helper.sh",
            "#!/bin/sh\nIFS= read -r _cookie\nIFS= read -r _pw\nexec sleep 30\n",
        );

        let agent = Arc::new(PolkitAgent::offline_with_helpers(PolkitHelperConfig {
            polkit_helper_program: helper,
            udisksctl_program: PathBuf::from("udisksctl"),
        }));

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("rt");

        let reply_rx = agent.enqueue_test_prompt(
            "slow-cookie",
            "org.freedesktop.policykit.exec",
            "Slow auth",
            "",
            vec![PolkitIdentity {
                kind: "unix-user".to_owned(),
                uid: Some(1000),
                username: "alice".to_owned(),
            }],
        );

        let outcome = rt.block_on(async {
            let a1 = Arc::clone(&agent);
            let submit_fut =
                tokio::spawn(
                    async move { a1.submit("slow-cookie", "alice", "pw".to_owned()).await },
                );
            tokio::time::sleep(std::time::Duration::from_millis(60)).await;
            assert!(agent.cancel("slow-cookie"));
            submit_fut.await.expect("join submit").expect("submit ok")
        });

        assert_eq!(outcome, SubmitOutcome::Cancelled);
        assert!(matches!(
            rt.block_on(reply_rx).expect("reply"),
            Err(PolkitDbusError::Cancelled(_))
        ));
    }

    #[test]
    fn unlock_drive_passes_passphrase_strictly_over_stdin_never_argv() {
        let dir = tempfile::tempdir().expect("tempdir");
        let argv_dump = dir.path().join("argv.txt");
        let stdin_dump = dir.path().join("stdin.txt");
        let mock_udisks = write_executable_script(
            &dir,
            "mock-udisksctl.sh",
            &format!(
                r#"#!/bin/sh
printf '%s\n' "$@" > '{}'
cat > '{}'
pw=$(cat '{}')
if [ "$pw" = "luks-secret-123" ]; then
  exit 0
else
  echo "Error unlocking: Incorrect passphrase" >&2
  exit 1
fi
"#,
                argv_dump.display(),
                stdin_dump.display(),
                stdin_dump.display()
            ),
        );

        let agent = PolkitAgent::offline_with_helpers(PolkitHelperConfig {
            polkit_helper_program: PathBuf::from(DEFAULT_POLKIT_HELPER_PATH),
            udisksctl_program: mock_udisks,
        });

        let cookie = agent.unlock_drive("/dev/nvme0n1p3", "Backup SSD · 1T");
        // Duplicate queue for same device deduplicates cleanly.
        assert_eq!(
            agent.unlock_drive("/dev/nvme0n1p3", "Backup SSD · 1T"),
            cookie
        );
        assert_eq!(agent.snapshot().queue.len(), 1);

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("rt");

        // Wrong passphrase -> stays queued with Error for retry.
        let fail = rt
            .block_on(agent.submit(&cookie, "", "bad-pass".to_owned()))
            .expect("submit bad");
        assert!(matches!(fail, SubmitOutcome::Failed(_)));
        assert_eq!(agent.snapshot().queue.len(), 1);

        // Correct passphrase -> succeeds and never appears in argv!
        let ok = rt
            .block_on(agent.submit(&cookie, "", "luks-secret-123".to_owned()))
            .expect("submit good");
        assert_eq!(ok, SubmitOutcome::Succeeded);
        assert!(agent.snapshot().queue.is_empty());

        let argv_text = fs::read_to_string(&argv_dump).expect("read argv");
        assert!(!argv_text.contains("luks-secret-123"));
        assert!(argv_text.contains("unlock"));
        assert!(argv_text.contains("/dev/nvme0n1p3"));
        assert!(argv_text.contains("--key-file"));
        assert!(argv_text.contains("/dev/stdin"));

        let stdin_text = fs::read_to_string(&stdin_dump).expect("read stdin");
        assert_eq!(stdin_text, "luks-secret-123");
    }
}
