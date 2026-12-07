use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use runeshell_luau::{
    Capability, ExtensionKind, ExtensionManager, ExtensionStatus, HostBridge, HostError,
    HostResult, ImageFit, ManifestSource, ModalChrome, ModalCtx, ModalKeyPolicy, ModalPlacement,
    ProcessSpawnRequest, UiCommand, ViewNode,
};
use serde_json::{Value, json};

fn extensions_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("extensions")
}

fn default_modal_ctx() -> ModalCtx {
    ModalCtx {
        monitor_name: "DP-1".to_owned(),
        monitor_width: 1920,
        monitor_height: 1080,
        scale: 1.0,
        font_scale: 1.0,
        corner_radius: 12.0,
        reduce_motion: false,
        is_light: false,
        open_generation: 1,
        args: Value::Null,
    }
}

fn key_ev(key: &str) -> Value {
    json!({
        "key": key,
        "text": null,
        "shift": false,
        "ctrl": false,
        "alt": false,
        "super": false,
        "repeat": false,
    })
}

fn key_ev_mods(key: &str, shift: bool, ctrl: bool) -> Value {
    json!({
        "key": key,
        "text": null,
        "shift": shift,
        "ctrl": ctrl,
        "alt": false,
        "super": false,
        "repeat": false,
    })
}

fn text_key_ev(text: &str) -> Value {
    json!({
        "key": text,
        "text": text,
        "shift": false,
        "ctrl": false,
        "alt": false,
        "super": false,
        "repeat": false,
    })
}

fn type_string(mgr: &mut ExtensionManager, ext_id: &str, text: &str) {
    for ch in text.chars() {
        let s = ch.to_string();
        assert!(
            mgr.on_modal_key(ext_id, text_key_ev(&s)),
            "expected key '{s}' to be handled by {ext_id}"
        );
    }
}

fn collect_texts(node: &ViewNode, out: &mut Vec<String>) {
    match node {
        ViewNode::Text { text, .. } => out.push(text.clone()),
        ViewNode::Button { label, .. } => out.push(label.clone()),
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Box { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. } => {
            for child in children {
                collect_texts(child, out);
            }
        }
        _ => {}
    }
}

#[derive(Debug, Clone)]
struct ImageInfo {
    source: String,
    fit: ImageFit,
    decode_width: Option<f32>,
    decode_height: Option<f32>,
}

fn collect_images(node: &ViewNode, out: &mut Vec<ImageInfo>) {
    match node {
        ViewNode::Image {
            source,
            fit,
            decode_width,
            decode_height,
            ..
        } => out.push(ImageInfo {
            source: source.clone(),
            fit: *fit,
            decode_width: *decode_width,
            decode_height: *decode_height,
        }),
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Box { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. } => {
            for child in children {
                collect_images(child, out);
            }
        }
        _ => {}
    }
}

#[derive(Debug, Clone)]
struct RowStyleInfo {
    bg: Option<String>,
    hover_bg: Option<String>,
}

fn collect_rows_with_prefix(node: &ViewNode, prefix: &str, out: &mut Vec<RowStyleInfo>) {
    match node {
        ViewNode::Row { props, children } => {
            if let Some(key) = props.events.key.as_deref()
                && key.starts_with(prefix)
            {
                out.push(RowStyleInfo {
                    bg: props.style.bg.clone(),
                    hover_bg: props.style.hover_bg.clone(),
                });
            }
            for child in children {
                collect_rows_with_prefix(child, prefix, out);
            }
        }
        ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Box { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. } => {
            for child in children {
                collect_rows_with_prefix(child, prefix, out);
            }
        }
        _ => {}
    }
}

#[derive(Default)]
struct MockHostState {
    polkit_queue: VecDeque<Value>,
    polkit_calls: Vec<(String, Value)>,
    polkit_submit_response: Option<Value>,
    polkit_unlock_error: Option<String>,
    clipboard_entries: Vec<Value>,
    clipboard_calls: Vec<(String, Value)>,
    fail_clipboard_copy: bool,
    ui_commands: Vec<(String, UiCommand)>,
    spawned: Vec<(String, ProcessSpawnRequest)>,
    scheduled_timers: Vec<(String, String, runeshell_luau::TimerSpec)>,
    ordered_events: Vec<String>,
    registered_ipc: Vec<(String, String)>,
    next_pid: u32,
    next_timer: u32,
}

struct PolkitClipboardMockHost {
    state: Mutex<MockHostState>,
}

impl PolkitClipboardMockHost {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(MockHostState {
                next_pid: 5000,
                ..MockHostState::default()
            }),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, MockHostState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn set_polkit_active(&self, active: Option<Value>) {
        let mut s = self.lock();
        s.polkit_queue.clear();
        if let Some(prompt) = active {
            s.polkit_queue.push_back(prompt);
        }
    }

    fn set_polkit_queue(&self, prompts: Vec<Value>) {
        let mut s = self.lock();
        s.polkit_queue = prompts.into();
    }

    fn set_polkit_submit_response(&self, resp: Value) {
        self.lock().polkit_submit_response = Some(resp);
    }

    fn set_polkit_unlock_error(&self, err: Option<&str>) {
        self.lock().polkit_unlock_error = err.map(str::to_owned);
    }

    fn set_clipboard_entries(&self, entries: Vec<Value>) {
        self.lock().clipboard_entries = entries;
    }

    fn set_fail_clipboard_copy(&self, fail: bool) {
        self.lock().fail_clipboard_copy = fail;
    }

    fn polkit_calls(&self) -> Vec<(String, Value)> {
        self.lock().polkit_calls.clone()
    }

    fn clipboard_calls(&self) -> Vec<(String, Value)> {
        self.lock().clipboard_calls.clone()
    }

    fn ui_commands(&self) -> Vec<(String, UiCommand)> {
        self.lock().ui_commands.clone()
    }

    fn spawned(&self) -> Vec<(String, ProcessSpawnRequest)> {
        self.lock().spawned.clone()
    }

    fn ordered_events(&self) -> Vec<String> {
        self.lock().ordered_events.clone()
    }

    fn scheduled_timers(&self) -> Vec<(String, String, runeshell_luau::TimerSpec)> {
        self.lock().scheduled_timers.clone()
    }

    fn clear_records(&self) {
        let mut s = self.lock();
        s.polkit_calls.clear();
        s.clipboard_calls.clear();
        s.ui_commands.clear();
        s.spawned.clear();
        s.scheduled_timers.clear();
        s.ordered_events.clear();
    }
}

impl HostBridge for PolkitClipboardMockHost {
    fn ui_command(&self, ext_id: &str, command: UiCommand) -> HostResult<Value> {
        let mut s = self.lock();
        if matches!(command, UiCommand::CloseModal { .. }) {
            s.ordered_events.push("ui:close_modal".to_owned());
        }
        s.ui_commands.push((ext_id.to_owned(), command));
        Ok(json!({ "ok": true }))
    }

    fn ipc_register(&self, ext_id: &str, target: &str) -> HostResult<()> {
        self.lock()
            .registered_ipc
            .push((ext_id.to_owned(), target.to_owned()));
        Ok(())
    }

    fn process_spawn(&self, ext_id: &str, request: ProcessSpawnRequest) -> HostResult<u32> {
        let mut s = self.lock();
        let pid = s.next_pid;
        s.next_pid += 1;
        s.ordered_events
            .push(format!("process:{}", request.program));
        s.spawned.push((ext_id.to_owned(), request));
        Ok(pid)
    }

    fn timer_schedule(&self, ext_id: &str, spec: runeshell_luau::TimerSpec) -> HostResult<String> {
        let mut s = self.lock();
        s.next_timer += 1;
        let tid = format!("t-{}", s.next_timer);
        let topic = match &spec {
            runeshell_luau::TimerSpec::AfterMs { topic, .. }
            | runeshell_luau::TimerSpec::EveryMs { topic, .. }
            | runeshell_luau::TimerSpec::WallClock { topic, .. } => topic.clone(),
        };
        s.ordered_events.push(format!("timer:{topic}"));
        s.scheduled_timers
            .push((ext_id.to_owned(), tid.clone(), spec));
        Ok(tid)
    }

    fn timer_cancel(&self, _ext_id: &str, _timer_id: &str) -> HostResult<bool> {
        Ok(true)
    }

    fn polkit_call(&self, _ext_id: &str, method: &str, params: Value) -> HostResult<Value> {
        let mut s = self.lock();
        s.polkit_calls.push((method.to_owned(), params.clone()));
        match method {
            "active" => Ok(s.polkit_queue.front().cloned().unwrap_or(Value::Null)),
            "select_identity" => {
                if let Some(arr) = params.as_array()
                    && let Some(user) = arr.get(1).and_then(Value::as_str)
                    && let Some(active) = s.polkit_queue.front_mut()
                {
                    active["selected_identity"] = Value::String(user.to_owned());
                }
                Ok(Value::Bool(true))
            }
            "submit" => {
                let cookie = params
                    .as_array()
                    .and_then(|a| a.first())
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let resp = s
                    .polkit_submit_response
                    .clone()
                    .unwrap_or_else(|| json!({ "ok": true, "outcome": "succeeded" }));
                if resp["ok"] == Value::Bool(true) {
                    if let Some(c) = cookie {
                        s.polkit_queue
                            .retain(|p| p.get("cookie").and_then(Value::as_str) != Some(&c));
                    } else {
                        s.polkit_queue.pop_front();
                    }
                }
                Ok(resp)
            }
            "cancel" => {
                let cookie = params
                    .as_str()
                    .or_else(|| params.get("cookie").and_then(Value::as_str))
                    .map(str::to_owned);
                if let Some(c) = cookie {
                    s.polkit_queue
                        .retain(|p| p.get("cookie").and_then(Value::as_str) != Some(&c));
                } else {
                    s.polkit_queue.pop_front();
                }
                Ok(Value::Bool(true))
            }
            "unlock_drive" => {
                if let Some(err) = s.polkit_unlock_error.clone() {
                    return Err(HostError::InvalidArgument(err));
                }
                let arr = params.as_array().ok_or_else(|| {
                    HostError::InvalidArgument("unlock_drive expects [device, label]".to_owned())
                })?;
                let device = arr
                    .first()
                    .and_then(Value::as_str)
                    .filter(|d| d.starts_with("/dev/"))
                    .ok_or_else(|| {
                        HostError::InvalidArgument("invalid block device path".to_owned())
                    })?;
                let label = arr.get(1).and_then(Value::as_str).unwrap_or(device);
                let cookie = format!("drive-unlock:{device}");
                if !s
                    .polkit_queue
                    .iter()
                    .any(|p| p.get("cookie").and_then(Value::as_str) == Some(&cookie))
                {
                    s.polkit_queue.push_back(json!({
                        "cookie": cookie,
                        "kind": { "kind": "drive-unlock", "device": device, "label": label },
                        "action_id": "org.omarchy.drive-unlock",
                        "message": format!("Unlock {label}"),
                        "icon_name": "drive-harddisk-encrypted",
                        "identities": [],
                        "selected_identity": "",
                        "status": { "state": "awaiting-input" },
                        "prompt_text": "Passphrase",
                        "echo_on": false
                    }));
                }
                Ok(Value::String(cookie))
            }
            _ => Ok(Value::Null),
        }
    }

    fn clipboard_call(&self, _ext_id: &str, method: &str, params: Value) -> HostResult<Value> {
        let mut s = self.lock();
        s.clipboard_calls.push((method.to_owned(), params.clone()));
        match method {
            "list" => Ok(Value::Array(s.clipboard_entries.clone())),
            "copy" => {
                s.ordered_events.push("clipboard:copy".to_owned());
                if s.fail_clipboard_copy {
                    return Err(HostError::OperationFailed("wl-copy failed".to_owned()));
                }
                Ok(Value::Bool(true))
            }
            "delete" => {
                let id = params
                    .as_str()
                    .or_else(|| params.get("id").and_then(Value::as_str))
                    .map(str::to_owned);
                if let Some(target_id) = id {
                    let before = s.clipboard_entries.len();
                    s.clipboard_entries
                        .retain(|e| e.get("id").and_then(Value::as_str) != Some(&target_id));
                    Ok(Value::Bool(s.clipboard_entries.len() != before))
                } else {
                    Ok(Value::Bool(false))
                }
            }
            "clear" => {
                s.clipboard_entries.clear();
                Ok(Value::Bool(true))
            }
            _ => Ok(Value::Null),
        }
    }
}

fn load_extension(host: Arc<PolkitClipboardMockHost>, name: &str) -> ExtensionManager {
    let mut mgr = ExtensionManager::new(host);
    let dir = extensions_dir().join(name);
    let loaded_id = mgr
        .load_extension_dir(&dir, ManifestSource::Bundled)
        .unwrap_or_else(|e| panic!("failed to load {name}: {e}"));
    assert_eq!(loaded_id, name);
    assert_eq!(mgr.extension_status(name), Some(&ExtensionStatus::Active));
    mgr
}

fn ipc_state(mgr: &mut ExtensionManager, target: &str) -> Value {
    mgr.on_ipc(target, "state", vec![])
        .unwrap_or_else(|e| panic!("ipc state({target}) failed: {e}"))
}

fn sample_polkit_prompt(cookie: &str) -> Value {
    json!({
        "cookie": cookie,
        "kind": { "kind": "polkit" },
        "action_id": "org.freedesktop.policykit.exec",
        "message": "Authentication is required to run /usr/bin/pacman",
        "icon_name": "dialog-password",
        "identities": [
            { "kind": "unix-user", "uid": 1000, "username": "alice" },
            { "kind": "unix-user", "uid": 0, "username": "root" }
        ],
        "selected_identity": "alice",
        "status": { "state": "awaiting-input" },
        "prompt_text": "Password:",
        "echo_on": false
    })
}

// ============================================================================
// 1. runeshell.polkit Tests
// ============================================================================

#[test]
fn polkit_manifest_masked_password_submit_clears_secret_and_closes() {
    let host = PolkitClipboardMockHost::new();
    host.set_polkit_active(Some(sample_polkit_prompt("cookie-1")));

    let mut mgr = load_extension(host.clone(), "runeshell.polkit");
    let manifest = mgr
        .extension_manifest("runeshell.polkit")
        .expect("polkit manifest");
    assert!(manifest.has_kind(ExtensionKind::Modal));
    assert!(manifest.has_capability(Capability::Polkit));
    assert!(manifest.has_capability(Capability::Ui));
    assert!(manifest.has_capability(Capability::Ipc));

    let spec = mgr
        .modal_spec("runeshell.polkit")
        .expect("polkit modal spec");
    assert_eq!(spec.placement, ModalPlacement::Center);
    assert_eq!(spec.chrome, ModalChrome::Card);
    assert_eq!(spec.keys, ModalKeyPolicy::Exclusive);
    assert!(spec.backdrop_dim);
    assert!(!spec.dismiss_on_outside_click);
    assert!(!spec.dismiss_on_escape);
    assert_eq!(
        mgr.resolve_modal_id("polkit").as_deref(),
        Some("runeshell.polkit")
    );

    let ctx = default_modal_ctx();
    let outcome = mgr
        .on_modal_open("runeshell.polkit", json!({}), &ctx)
        .expect("polkit on_modal_open");
    assert!(!outcome.cancel);

    // Type a multi-byte UTF-8 password ("sëcr🔒t" = 6 codepoints, more bytes)
    type_string(&mut mgr, "runeshell.polkit", "sëcr🔒t");
    // UTF-8 safe Backspace removes 't' -> 5 chars ("sëcr🔒")
    assert!(mgr.on_modal_key("runeshell.polkit", key_ev("Backspace")));

    let tree = mgr
        .render_modal("runeshell.polkit", &ctx)
        .expect("polkit render");
    let mut texts = Vec::new();
    collect_texts(&tree, &mut texts);

    assert!(
        texts
            .iter()
            .any(|t| t == "Authentication is required to run /usr/bin/pacman"),
        "prompt message must render"
    );
    assert!(
        texts.iter().any(|t| t == "org.freedesktop.policykit.exec"),
        "action_id sublabel must render"
    );
    assert!(
        texts.iter().any(|t| t == "•••••"),
        "expected exactly 5 masked bullets for 5 UTF-8 chars, got: {texts:?}"
    );
    // Strict security check: plaintext must NEVER appear anywhere in rendered tree or IPC state
    for t in &texts {
        assert!(
            !t.contains("sëcr"),
            "plaintext leaked in rendered text: {t}"
        );
        assert!(!t.contains('🔒'), "plaintext leaked in rendered text: {t}");
    }
    let st = ipc_state(&mut mgr, "runeshell.polkit");
    assert_eq!(st["password_len"], 5);
    assert!(!st.to_string().contains("sëcr"));

    // Submit with Enter -> calls polkit.submit(cookie, identity, password) and wipes password immediately
    host.clear_records();
    assert!(mgr.on_modal_key("runeshell.polkit", key_ev("Enter")));

    let calls = host.polkit_calls();
    assert!(
        calls
            .iter()
            .any(|(m, p)| { m == "submit" && p == &json!(["cookie-1", "alice", "sëcr🔒"]) }),
        "expected submit(cookie, identity, password), got: {calls:?}"
    );
    assert_eq!(ipc_state(&mut mgr, "runeshell.polkit")["password_len"], 0);
    assert!(host.ui_commands().iter().any(|(id, cmd)| {
        id == "runeshell.polkit"
            && matches!(cmd, UiCommand::CloseModal { reason: Some(r), .. } if r == "apply")
    }));
}

#[test]
fn polkit_auth_failure_displays_error_clears_password_and_allows_retry() {
    let host = PolkitClipboardMockHost::new();
    host.set_polkit_active(Some(sample_polkit_prompt("cookie-retry")));
    host.set_polkit_submit_response(json!({
        "ok": false,
        "outcome": "failed",
        "error": "Authentication failed"
    }));

    let mut mgr = load_extension(host.clone(), "runeshell.polkit");
    let ctx = default_modal_ctx();
    mgr.on_modal_open("runeshell.polkit", json!({}), &ctx);

    type_string(&mut mgr, "runeshell.polkit", "wrongpw");
    host.clear_records();
    assert!(mgr.on_modal_key("runeshell.polkit", key_ev("KP_Enter")));

    // Failure must keep modal open, clear password immediately, and display error banner
    let st = ipc_state(&mut mgr, "runeshell.polkit");
    assert_eq!(st["opened"], true);
    assert_eq!(st["password_len"], 0);
    assert_eq!(st["error_text"], "Authentication failed");
    assert!(
        host.ui_commands().is_empty(),
        "must not close modal on auth failure"
    );

    let tree = mgr
        .render_modal("runeshell.polkit", &ctx)
        .expect("error render");
    let mut texts = Vec::new();
    collect_texts(&tree, &mut texts);
    assert!(texts.iter().any(|t| t == "Authentication failed"));
    assert!(texts.iter().all(|t| !t.contains("wrongpw")));

    // Ctrl+U clears typed draft cleanly, then retry with valid password succeeds
    type_string(&mut mgr, "runeshell.polkit", "typo");
    assert!(mgr.on_modal_key("runeshell.polkit", key_ev_mods("u", false, true)));
    assert_eq!(ipc_state(&mut mgr, "runeshell.polkit")["password_len"], 0);

    host.set_polkit_submit_response(json!({ "ok": true, "outcome": "succeeded" }));
    type_string(&mut mgr, "runeshell.polkit", "rightpw");
    host.clear_records();
    assert!(mgr.on_modal_key("runeshell.polkit", key_ev("Enter")));

    let calls = host.polkit_calls();
    assert!(
        calls
            .iter()
            .any(|(m, p)| m == "submit" && p == &json!(["cookie-retry", "alice", "rightpw"]))
    );
    assert!(host.ui_commands().iter().any(|(id, cmd)| {
        id == "runeshell.polkit"
            && matches!(cmd, UiCommand::CloseModal { reason: Some(r), .. } if r == "apply")
    }));
}

#[test]
fn polkit_multi_identity_tab_cycling_and_verifying_blocks_duplicate_submit() {
    let host = PolkitClipboardMockHost::new();
    host.set_polkit_active(Some(sample_polkit_prompt("cookie-id")));
    host.set_polkit_submit_response(json!({ "pending": true, "outcome": "pending" }));

    let mut mgr = load_extension(host.clone(), "runeshell.polkit");
    let ctx = default_modal_ctx();
    mgr.on_modal_open("runeshell.polkit", json!({}), &ctx);

    assert_eq!(
        ipc_state(&mut mgr, "runeshell.polkit")["selected_identity"],
        "alice"
    );
    assert!(mgr.on_modal_key("runeshell.polkit", key_ev("Tab")));
    assert_eq!(
        ipc_state(&mut mgr, "runeshell.polkit")["selected_identity"],
        "root"
    );
    // Cycling again wraps back to alice, then Tab back to root
    assert!(mgr.on_modal_key("runeshell.polkit", key_ev("Tab")));
    assert_eq!(
        ipc_state(&mut mgr, "runeshell.polkit")["selected_identity"],
        "alice"
    );
    assert!(mgr.on_modal_key("runeshell.polkit", key_ev_mods("Tab", true, false)));
    assert_eq!(
        ipc_state(&mut mgr, "runeshell.polkit")["selected_identity"],
        "root"
    );

    type_string(&mut mgr, "runeshell.polkit", "rootpw");
    host.clear_records();
    assert!(mgr.on_modal_key("runeshell.polkit", key_ev("Enter")));
    assert_eq!(
        ipc_state(&mut mgr, "runeshell.polkit")["authenticating"],
        true
    );
    assert_eq!(ipc_state(&mut mgr, "runeshell.polkit")["password_len"], 0);

    // Duplicate Enter while authenticating must NOT invoke a second submit
    assert!(mgr.on_modal_key("runeshell.polkit", key_ev("Enter")));
    let submits: Vec<_> = host
        .polkit_calls()
        .into_iter()
        .filter(|(m, _)| m == "submit")
        .collect();
    assert_eq!(submits.len(), 1);
    assert_eq!(submits[0].1, json!(["cookie-id", "root", "rootpw"]));

    // `polkit.changed` error status clears authenticating and shows error
    let mut err_prompt = sample_polkit_prompt("cookie-id");
    err_prompt["status"] = json!({ "state": "error", "message": "PAM rejected credentials" });
    let notified = mgr.on_event(
        "polkit.changed",
        json!({ "registered": true, "active": err_prompt, "queue": [] }),
    );
    assert_eq!(notified, vec!["runeshell.polkit"]);
    let st = ipc_state(&mut mgr, "runeshell.polkit");
    assert_eq!(st["authenticating"], false);
    assert_eq!(st["error_text"], "PAM rejected credentials");
}

#[test]
fn polkit_cancel_on_escape_and_on_close_and_idle_event_no_redraw() {
    let host = PolkitClipboardMockHost::new();
    host.set_polkit_active(Some(sample_polkit_prompt("cookie-esc")));

    let mut mgr = load_extension(host.clone(), "runeshell.polkit");

    // Idle `polkit.changed` while closed returns false AND performs zero host `active` calls
    host.clear_records();
    let idle_notified = mgr.on_event("polkit.changed", json!({}));
    assert!(idle_notified.is_empty());
    assert!(
        host.polkit_calls().is_empty(),
        "closed polkit modal must not query shell.polkit.active() on idle events, got: {:?}",
        host.polkit_calls()
    );

    let ctx = default_modal_ctx();
    mgr.on_modal_open("runeshell.polkit", json!({}), &ctx);
    // Embedded control bytes in text must be rejected (full-string scan, UTF-8 safe)
    assert!(!mgr.on_modal_key("runeshell.polkit", text_key_ev("a\nb")));
    assert!(!mgr.on_modal_key("runeshell.polkit", text_key_ev("x\0y")));
    assert!(!mgr.on_modal_key("runeshell.polkit", text_key_ev("hi\r")));
    assert_eq!(ipc_state(&mut mgr, "runeshell.polkit")["password_len"], 0);

    type_string(&mut mgr, "runeshell.polkit", "secret");
    host.clear_records();

    // Escape wipes password, cancels cookie, and closes modal
    assert!(mgr.on_modal_key("runeshell.polkit", key_ev("Escape")));
    assert_eq!(ipc_state(&mut mgr, "runeshell.polkit")["password_len"], 0);
    assert!(
        host.polkit_calls()
            .iter()
            .any(|(m, p)| m == "cancel" && p == &json!("cookie-esc"))
    );
    assert!(host.ui_commands().iter().any(|(id, cmd)| {
        id == "runeshell.polkit"
            && matches!(cmd, UiCommand::CloseModal { reason: Some(r), .. } if r == "escape")
    }));

    // Reopen and close via host `on_modal_close` while pending -> wipes password & cancels cookie
    host.set_polkit_active(Some(sample_polkit_prompt("cookie-close")));
    mgr.on_modal_open("runeshell.polkit", json!({}), &ctx);
    type_string(&mut mgr, "runeshell.polkit", "draft-secret");
    host.clear_records();

    mgr.on_modal_close("runeshell.polkit", "replaced");
    assert_eq!(ipc_state(&mut mgr, "runeshell.polkit")["password_len"], 0);
    assert!(
        host.polkit_calls()
            .iter()
            .any(|(m, p)| m == "cancel" && p == &json!("cookie-close"))
    );
}

#[test]
fn polkit_drive_unlock_two_step_unlock_and_submit_error_and_success() {
    let host = PolkitClipboardMockHost::new();
    let mut mgr = load_extension(host.clone(), "runeshell.polkit");
    let ctx = default_modal_ctx();

    mgr.on_modal_open(
        "runeshell.polkit",
        json!({
            "mode": "drive_unlock",
            "device": "/dev/nvme0n1p3",
            "label": "Backup Vault"
        }),
        &ctx,
    );

    type_string(&mut mgr, "runeshell.polkit", "bad-pass");
    let tree = mgr
        .render_modal("runeshell.polkit", &ctx)
        .expect("drive unlock render");
    let mut texts = Vec::new();
    collect_texts(&tree, &mut texts);
    assert!(texts.iter().any(|t| t == "Unlock Backup Vault"));
    assert!(texts.iter().any(|t| t == "/dev/nvme0n1p3"));
    assert!(texts.iter().any(|t| t == "••••••••"));
    assert!(texts.iter().any(|t| t == "Unlock"));
    assert!(texts.iter().all(|t| !t.contains("bad-pass")));

    // Wrong passphrase -> step 1: unlock_drive(device, label) queues prompt and returns cookie
    // (NEVER receives passphrase!), step 2: submit(cookie, "", passphrase) returns error, wipes secret
    host.set_polkit_submit_response(json!({
        "ok": false,
        "outcome": "failed",
        "error": "Incorrect passphrase"
    }));
    host.clear_records();
    assert!(mgr.on_modal_key("runeshell.polkit", key_ev("Enter")));

    let calls = host.polkit_calls();
    assert_eq!(
        calls[0],
        (
            "unlock_drive".to_owned(),
            json!(["/dev/nvme0n1p3", "Backup Vault"])
        ),
        "unlock_drive must receive (device, label), NEVER passphrase"
    );
    assert_eq!(
        calls[1],
        (
            "submit".to_owned(),
            json!(["drive-unlock:/dev/nvme0n1p3", "", "bad-pass"])
        ),
        "credentials must be submitted via polkit.submit(cookie, '', passphrase)"
    );
    let st = ipc_state(&mut mgr, "runeshell.polkit");
    assert_eq!(st["opened"], true);
    assert_eq!(st["cookie"], "drive-unlock:/dev/nvme0n1p3");
    assert_eq!(st["password_len"], 0);
    assert_eq!(st["error_text"], "Incorrect passphrase");
    assert!(host.ui_commands().is_empty());

    // Correct passphrase retries directly against stored cookie via submit(), succeeds and closes
    host.set_polkit_submit_response(json!({ "ok": true, "outcome": "succeeded" }));
    type_string(&mut mgr, "runeshell.polkit", "correct-passphrase");
    host.clear_records();
    assert!(mgr.on_modal_key("runeshell.polkit", key_ev("Enter")));

    let retry_calls = host.polkit_calls();
    assert!(
        retry_calls.iter().all(|(m, _)| m != "unlock_drive"),
        "should reuse stored cookie on retry"
    );
    assert!(retry_calls.iter().any(|(m, p)| {
        m == "submit" && p == &json!(["drive-unlock:/dev/nvme0n1p3", "", "correct-passphrase"])
    }));
    assert_eq!(ipc_state(&mut mgr, "runeshell.polkit")["password_len"], 0);
    assert!(host.ui_commands().iter().any(|(id, cmd)| {
        id == "runeshell.polkit"
            && matches!(cmd, UiCommand::CloseModal { reason: Some(r), .. } if r == "apply")
    }));

    // IPC `unlockDrive` calls unlock_drive(device, label) first and passes returned cookie to open_modal
    host.clear_records();
    let ipc_ok = mgr
        .on_ipc(
            "polkit",
            "unlockDrive",
            vec![json!("/dev/sdb1"), json!("USB Vault")],
        )
        .expect("ipc unlockDrive");
    assert_eq!(ipc_ok, json!("ok"));
    assert!(
        host.polkit_calls()
            .iter()
            .any(|(m, p)| m == "unlock_drive" && p == &json!(["/dev/sdb1", "USB Vault"]))
    );
    assert!(host.ui_commands().iter().any(|(id, cmd)| {
        id == "runeshell.polkit"
            && matches!(
                cmd,
                UiCommand::OpenModal { modal_id, args, .. }
                if modal_id == "runeshell.polkit"
                    && args["mode"] == "drive_unlock"
                    && args["cookie"] == "drive-unlock:/dev/sdb1"
            )
    }));

    // IPC `unlockDrive` surfaces unlock_drive rejection cleanly without opening modal
    host.clear_records();
    host.set_polkit_unlock_error(Some("invalid block device path"));
    let ipc_err = mgr
        .on_ipc("polkit", "unlockDrive", vec![json!("../bad"), json!("Bad")])
        .expect("ipc unlockDrive err");
    assert!(
        ipc_err
            .as_str()
            .is_some_and(|s| s.starts_with("error:") && s.contains("invalid block device path")),
        "expected error reply, got: {ipc_err:?}"
    );
    assert!(host.ui_commands().is_empty());
}

#[test]
fn polkit_advances_to_next_queued_prompt_on_drive_success_and_cancel() {
    let host = PolkitClipboardMockHost::new();
    let drive_prompt = json!({
        "cookie": "drive-unlock:/dev/sda2",
        "kind": { "kind": "drive-unlock", "device": "/dev/sda2", "label": "Archive HDD" },
        "action_id": "org.omarchy.drive-unlock",
        "message": "Unlock Archive HDD",
        "icon_name": "drive-harddisk-encrypted",
        "identities": [],
        "selected_identity": "",
        "status": { "state": "awaiting-input" },
        "prompt_text": "Passphrase",
        "echo_on": false
    });
    let polkit_1 = sample_polkit_prompt("cookie-queued-1");
    let polkit_2 = sample_polkit_prompt("cookie-queued-2");
    host.set_polkit_queue(vec![drive_prompt, polkit_1, polkit_2]);

    let mut mgr = load_extension(host.clone(), "runeshell.polkit");
    let ctx = default_modal_ctx();
    mgr.on_modal_open(
        "runeshell.polkit",
        json!({
            "mode": "drive_unlock",
            "cookie": "drive-unlock:/dev/sda2",
            "device": "/dev/sda2",
            "label": "Archive HDD"
        }),
        &ctx,
    );

    // Succeeding on drive_unlock advances to cookie-queued-1 WITHOUT closing modal
    type_string(&mut mgr, "runeshell.polkit", "luks-key");
    host.clear_records();
    assert!(mgr.on_modal_key("runeshell.polkit", key_ev("Enter")));
    assert!(
        host.polkit_calls()
            .iter()
            .any(|(m, p)| m == "submit" && p == &json!(["drive-unlock:/dev/sda2", "", "luks-key"]))
    );
    let st_next = ipc_state(&mut mgr, "runeshell.polkit");
    assert_eq!(st_next["opened"], true);
    assert_eq!(st_next["mode"], "polkit");
    assert_eq!(st_next["cookie"], "cookie-queued-1");
    assert!(
        host.ui_commands().is_empty(),
        "must advance to queued prompt instead of closing modal"
    );

    // Cancelling cookie-queued-1 via Escape advances to cookie-queued-2 WITHOUT closing modal
    host.clear_records();
    assert!(mgr.on_modal_key("runeshell.polkit", key_ev("Escape")));
    assert!(
        host.polkit_calls()
            .iter()
            .any(|(m, p)| m == "cancel" && p == &json!("cookie-queued-1"))
    );
    let st_third = ipc_state(&mut mgr, "runeshell.polkit");
    assert_eq!(st_third["opened"], true);
    assert_eq!(st_third["cookie"], "cookie-queued-2");
    assert!(
        host.ui_commands().is_empty(),
        "cancelling with another prompt queued must stay open"
    );

    // Cancelling the final prompt closes modal cleanly
    host.clear_records();
    assert!(mgr.on_modal_key("runeshell.polkit", key_ev("Escape")));
    assert!(host.ui_commands().iter().any(|(id, cmd)| {
        id == "runeshell.polkit"
            && matches!(cmd, UiCommand::CloseModal { reason: Some(r), .. } if r == "escape")
    }));
}

// ============================================================================
// 2. runeshell.clipboard Tests
// ============================================================================

fn sample_clipboard_entries() -> Vec<Value> {
    vec![
        json!({
            "id": "entry-1",
            "type": "text",
            "text": "Rust clipboard manager\nSecond line preview",
            "capturedAt": "Monday 14:30"
        }),
        json!({
            "id": "entry-img",
            "type": "image",
            "path": "/mock/state/omarchy/clipboard-images/shot01.png",
            "mime": "image/png",
            "width": 1920,
            "height": 1080,
            "size_bytes": 245760,
            "capturedAt": "Monday 14:25"
        }),
        json!({
            "id": "entry-3",
            "type": "text",
            "text": "touché latte recipe",
            "capturedAt": "Monday 14:10"
        }),
    ]
}

#[test]
fn clipboard_manifest_renders_mixed_text_and_bounded_image_entries() {
    let host = PolkitClipboardMockHost::new();
    host.set_clipboard_entries(sample_clipboard_entries());

    let mut mgr = load_extension(host.clone(), "runeshell.clipboard");
    let manifest = mgr
        .extension_manifest("runeshell.clipboard")
        .expect("clipboard manifest");
    assert!(manifest.has_kind(ExtensionKind::Modal));
    assert!(manifest.has_capability(Capability::Clipboard));
    assert!(manifest.has_capability(Capability::Process));
    assert!(manifest.has_capability(Capability::Ui));
    assert!(manifest.has_capability(Capability::Ipc));

    let spec = mgr
        .modal_spec("runeshell.clipboard")
        .expect("clipboard modal spec");
    assert_eq!(spec.placement, ModalPlacement::Center);
    assert_eq!(spec.chrome, ModalChrome::Card);
    assert_eq!(spec.keys, ModalKeyPolicy::Exclusive);
    assert!(spec.backdrop_dim);
    assert!(spec.dismiss_on_outside_click);
    assert!(!spec.dismiss_on_escape);
    assert_eq!(
        mgr.resolve_modal_id("clipboard").as_deref(),
        Some("runeshell.clipboard")
    );
    assert_eq!(
        mgr.resolve_modal_id("clipboard-history").as_deref(),
        Some("runeshell.clipboard")
    );

    let ctx = default_modal_ctx();
    let outcome = mgr
        .on_modal_open("runeshell.clipboard", json!({}), &ctx)
        .expect("clipboard on_modal_open");
    assert!(!outcome.cancel);

    let tree = mgr
        .render_modal("runeshell.clipboard", &ctx)
        .expect("clipboard modal tree");
    let mut texts = Vec::new();
    collect_texts(&tree, &mut texts);
    assert!(texts.iter().any(|t| t.contains("Rust clipboard manager")));
    assert!(
        texts
            .iter()
            .any(|t| t.contains("42 chars") && t.contains("Monday 14:30"))
    );
    assert!(
        texts.iter().any(|t| t.contains("1920×1080")
            && t.contains("240.0 KB")
            && t.contains("Monday 14:25"))
    );

    let mut images = Vec::new();
    collect_images(&tree, &mut images);
    assert!(
        !images.is_empty(),
        "expected bounded thumbnail image node in rendered tree"
    );
    for img in &images {
        assert_eq!(
            img.source,
            "/mock/state/omarchy/clipboard-images/shot01.png"
        );
        assert_eq!(img.fit, ImageFit::Cover);
        assert!(
            matches!(img.decode_width, Some(64.0) | Some(320.0)),
            "expected 64px list thumb or 320px preview decode, got {:?}",
            img.decode_width
        );
        assert_eq!(img.decode_width, img.decode_height);
    }
    assert!(
        images.iter().any(|img| img.decode_width == Some(64.0)),
        "expected 64px list thumbnail decode"
    );

    // Selecting the image row (`Down`) renders the 320px preview pane image.
    assert!(mgr.on_modal_key("runeshell.clipboard", key_ev("Down")));
    let preview_tree = mgr
        .render_modal("runeshell.clipboard", &ctx)
        .expect("clipboard image preview");
    let mut preview_images = Vec::new();
    collect_images(&preview_tree, &mut preview_images);
    assert!(
        preview_images
            .iter()
            .any(|img| img.decode_width == Some(320.0) && img.decode_height == Some(320.0)),
        "expected 320px preview decode when image entry is selected"
    );
}

#[test]
fn clipboard_fuzzy_filter_utf8_backspace_navigation_and_select_autopaste() {
    let host = PolkitClipboardMockHost::new();
    host.set_clipboard_entries(sample_clipboard_entries());

    let mut mgr = load_extension(host.clone(), "runeshell.clipboard");
    let ctx = default_modal_ctx();
    mgr.on_modal_open("runeshell.clipboard", json!({}), &ctx);

    // Navigation: Down -> entry-img, Down -> entry-3, Up -> entry-img, Home -> entry-1, End -> entry-3
    assert_eq!(
        ipc_state(&mut mgr, "runeshell.clipboard")["selected_id"],
        "entry-1"
    );
    assert!(mgr.on_modal_key("runeshell.clipboard", key_ev("Down")));
    assert_eq!(
        ipc_state(&mut mgr, "runeshell.clipboard")["selected_id"],
        "entry-img"
    );
    assert!(mgr.on_modal_key("runeshell.clipboard", key_ev_mods("n", false, true)));
    assert_eq!(
        ipc_state(&mut mgr, "runeshell.clipboard")["selected_id"],
        "entry-3"
    );
    assert!(mgr.on_modal_key("runeshell.clipboard", key_ev_mods("p", false, true)));
    assert_eq!(
        ipc_state(&mut mgr, "runeshell.clipboard")["selected_id"],
        "entry-img"
    );
    assert!(mgr.on_modal_key("runeshell.clipboard", key_ev("Home")));
    assert_eq!(
        ipc_state(&mut mgr, "runeshell.clipboard")["selected_id"],
        "entry-1"
    );
    assert!(mgr.on_modal_key("runeshell.clipboard", key_ev("End")));
    assert_eq!(
        ipc_state(&mut mgr, "runeshell.clipboard")["selected_id"],
        "entry-3"
    );
    assert!(mgr.on_modal_key("runeshell.clipboard", key_ev("PageUp")));
    assert_eq!(
        ipc_state(&mut mgr, "runeshell.clipboard")["selected_id"],
        "entry-1"
    );
    assert!(mgr.on_modal_key("runeshell.clipboard", key_ev("PageDown")));
    assert_eq!(
        ipc_state(&mut mgr, "runeshell.clipboard")["selected_id"],
        "entry-3"
    );

    // Fuzzy subsequence search: "rcm" matches "Rust clipboard manager"
    type_string(&mut mgr, "runeshell.clipboard", "rcm");
    let st_fuzzy = ipc_state(&mut mgr, "runeshell.clipboard");
    assert_eq!(st_fuzzy["filtered"], 1);
    assert_eq!(st_fuzzy["selected_id"], "entry-1");

    // Ctrl+U clears query, then UTF-8 typing + Backspace ("touché" -> Backspace -> "touch")
    assert!(mgr.on_modal_key("runeshell.clipboard", key_ev_mods("u", false, true)));
    assert_eq!(ipc_state(&mut mgr, "runeshell.clipboard")["filtered"], 3);
    type_string(&mut mgr, "runeshell.clipboard", "touché");
    assert_eq!(ipc_state(&mut mgr, "runeshell.clipboard")["filtered"], 1);
    assert_eq!(
        ipc_state(&mut mgr, "runeshell.clipboard")["selected_id"],
        "entry-3"
    );
    assert!(mgr.on_modal_key("runeshell.clipboard", key_ev("Backspace")));
    assert_eq!(ipc_state(&mut mgr, "runeshell.clipboard")["query"], "touch");
    assert_eq!(ipc_state(&mut mgr, "runeshell.clipboard")["filtered"], 1);

    // Embedded control bytes in clipboard query text must be rejected
    assert!(!mgr.on_modal_key("runeshell.clipboard", text_key_ev("bad\nquery")));
    assert!(!mgr.on_modal_key("runeshell.clipboard", text_key_ev("null\0byte")));
    assert_eq!(ipc_state(&mut mgr, "runeshell.clipboard")["query"], "touch");

    // Verify selected-row contrast uses `accent.bg` and unselected rows use `hover`
    let rendered = mgr
        .render_modal("runeshell.clipboard", &ctx)
        .expect("clipboard row styles");
    let mut row_styles = Vec::new();
    collect_rows_with_prefix(&rendered, "clipboard-row:", &mut row_styles);
    assert_eq!(row_styles.len(), 1);
    assert_eq!(row_styles[0].bg.as_deref(), Some("accent.bg"));
    assert_eq!(row_styles[0].hover_bg.as_deref(), Some("accent.bg"));

    // Enter selects entry-3 -> copy_entry("entry-3") -> close_modal -> 150ms auto-paste timer -> hyprctl o.universal_paste
    host.clear_records();
    assert!(mgr.on_modal_key("runeshell.clipboard", key_ev("Enter")));

    assert!(
        host.clipboard_calls()
            .iter()
            .any(|(m, p)| m == "copy" && p == &json!("entry-3"))
    );
    assert_eq!(
        host.ordered_events(),
        vec![
            "clipboard:copy",
            "ui:close_modal",
            "timer:clipboard.auto_paste"
        ],
        "modal must close and wait 150ms before dispatching o.universal_paste so focus returns to target app"
    );
    let timers = host.scheduled_timers();
    assert_eq!(timers.len(), 1);
    assert_eq!(
        timers[0].2,
        runeshell_luau::TimerSpec::AfterMs {
            delay_ms: 150,
            topic: "clipboard.auto_paste".to_owned(),
        }
    );
    assert!(
        host.spawned().is_empty(),
        "must not paste before 150ms delay"
    );

    // Fire the 150ms post-close timer -> dispatches `hyprctl dispatch o.universal_paste`.
    let tid = timers[0].1.clone();
    mgr.on_event("clipboard.auto_paste", json!({ "timer_id": tid }));
    let spawned = host.spawned();
    assert_eq!(spawned.len(), 1);
    assert_eq!(spawned[0].1.program, "hyprctl");
    assert_eq!(spawned[0].1.args, vec!["dispatch", "o.universal_paste"]);
    assert!(spawned[0].1.detached);
    assert!(host.ui_commands().iter().any(|(id, cmd)| {
        id == "runeshell.clipboard"
            && matches!(cmd, UiCommand::CloseModal { reason: Some(r), .. } if r == "apply")
    }));

    // Verify unselected row uses `hover` hover_bg and copy failure suppresses auto-paste
    host.clear_records();
    mgr.on_modal_open("runeshell.clipboard", json!({}), &ctx);
    let full_tree = mgr
        .render_modal("runeshell.clipboard", &ctx)
        .expect("clipboard full rows");
    let mut all_rows = Vec::new();
    collect_rows_with_prefix(&full_tree, "clipboard-row:", &mut all_rows);
    assert_eq!(all_rows.len(), 3);
    assert_eq!(all_rows[0].bg.as_deref(), Some("accent.bg"));
    assert_eq!(all_rows[0].hover_bg.as_deref(), Some("accent.bg"));
    assert_eq!(all_rows[1].bg.as_deref(), Some("surface.raised"));
    assert_eq!(all_rows[1].hover_bg.as_deref(), Some("hover"));

    host.set_fail_clipboard_copy(true);
    assert!(mgr.on_modal_key("runeshell.clipboard", key_ev("Enter")));
    assert_eq!(
        host.ordered_events(),
        vec!["clipboard:copy", "ui:close_modal"],
        "failed copy_entry must NOT spawn hyprctl o.universal_paste"
    );
    assert!(host.spawned().is_empty());
    host.set_fail_clipboard_copy(false);

    // Reopen with auto_paste = false -> Enter copies WITHOUT spawning hyprctl
    host.clear_records();
    mgr.on_modal_open("runeshell.clipboard", json!({ "auto_paste": false }), &ctx);
    assert!(mgr.on_modal_key("runeshell.clipboard", key_ev("Enter")));
    assert!(
        host.clipboard_calls()
            .iter()
            .any(|(m, p)| m == "copy" && p == &json!("entry-1"))
    );
    assert!(host.spawned().is_empty());
}

#[test]
fn clipboard_delete_two_step_clear_escape_and_idle_event_suppression() {
    let host = PolkitClipboardMockHost::new();
    host.set_clipboard_entries(sample_clipboard_entries());

    let mut mgr = load_extension(host.clone(), "runeshell.clipboard");

    // While modal is closed, `clipboard.changed` MUST return false (not in notified list)
    let closed_notified = mgr.on_event("clipboard.changed", json!(sample_clipboard_entries()));
    assert!(
        closed_notified.is_empty(),
        "expected zero redraws on clipboard.changed while closed, got: {closed_notified:?}"
    );

    let ctx = default_modal_ctx();
    mgr.on_modal_open("runeshell.clipboard", json!({}), &ctx);

    // While modal is open, `clipboard.changed` updates live and returns true
    let mut updated = sample_clipboard_entries();
    updated.insert(
        0,
        json!({
            "id": "entry-new",
            "type": "text",
            "text": "Freshly copied item",
            "capturedAt": "Monday 14:35"
        }),
    );
    let open_notified = mgr.on_event("clipboard.changed", json!(updated));
    assert_eq!(open_notified, vec!["runeshell.clipboard"]);
    assert_eq!(ipc_state(&mut mgr, "runeshell.clipboard")["count"], 4);
    assert_eq!(
        ipc_state(&mut mgr, "runeshell.clipboard")["selected_id"],
        "entry-new"
    );

    // Delete via Delete key calls clipboard.delete("entry-new")
    host.clear_records();
    assert!(mgr.on_modal_key("runeshell.clipboard", key_ev("Delete")));
    assert!(
        host.clipboard_calls()
            .iter()
            .any(|(m, p)| m == "delete" && p == &json!("entry-new"))
    );
    assert_eq!(ipc_state(&mut mgr, "runeshell.clipboard")["count"], 3);

    // Delete via Ctrl+D removes next selected entry ("entry-1")
    host.clear_records();
    assert!(mgr.on_modal_key("runeshell.clipboard", key_ev_mods("d", false, true)));
    assert!(
        host.clipboard_calls()
            .iter()
            .any(|(m, p)| m == "delete" && p == &json!("entry-1"))
    );
    assert_eq!(ipc_state(&mut mgr, "runeshell.clipboard")["count"], 2);

    // 2-step Clear All confirmation
    host.clear_records();
    mgr.on_action("runeshell.clipboard", "clear_all", Value::Null)
        .expect("arm clear_all");
    assert_eq!(
        ipc_state(&mut mgr, "runeshell.clipboard")["clear_confirm"],
        true
    );
    assert!(
        host.clipboard_calls().is_empty(),
        "first Clear all click must only arm confirmation"
    );
    let confirm_tree = mgr
        .render_modal("runeshell.clipboard", &ctx)
        .expect("confirm tree");
    let mut confirm_texts = Vec::new();
    collect_texts(&confirm_tree, &mut confirm_texts);
    assert!(confirm_texts.iter().any(|t| t == "Confirm clear?"));

    // Second click executes shell.clipboard.clear()
    mgr.on_action("runeshell.clipboard", "clear_all", Value::Null)
        .expect("arm clear_all");
    assert!(host.clipboard_calls().iter().any(|(m, _)| m == "clear"));
    assert_eq!(ipc_state(&mut mgr, "runeshell.clipboard")["count"], 0);
    assert_eq!(
        ipc_state(&mut mgr, "runeshell.clipboard")["clear_confirm"],
        false
    );

    // Escape clears search filter first, then closes on second Escape
    host.clear_records();
    type_string(&mut mgr, "runeshell.clipboard", "needle");
    assert!(mgr.on_modal_key("runeshell.clipboard", key_ev("Escape")));
    assert_eq!(ipc_state(&mut mgr, "runeshell.clipboard")["query"], "");
    assert!(host.ui_commands().is_empty());

    assert!(mgr.on_modal_key("runeshell.clipboard", key_ev("Escape")));
    assert!(host.ui_commands().iter().any(|(id, cmd)| {
        id == "runeshell.clipboard"
            && matches!(cmd, UiCommand::CloseModal { reason: Some(r), .. } if r == "escape")
    }));
}

#[test]
fn clipboard_opens_and_searches_200_large_entries_within_luau_budget() {
    let host = PolkitClipboardMockHost::new();
    let big_blob = format!(
        "  alpha line with spaces\n{}\n  trailing whitespace  ",
        "   repeated log line with plenty of whitespace and words   \n".repeat(1100)
    );
    assert!(big_blob.len() > 60_000);

    let mut entries = Vec::with_capacity(200);
    for i in 0..200 {
        let text = if i < 5 {
            format!("blob-{i}: {big_blob}")
        } else if i == 42 {
            "unique_needle_token for clipboard search".to_owned()
        } else {
            format!("clipboard entry #{i} with some sample text and spaces   ")
        };
        entries.push(json!({
            "id": format!("e-{i}"),
            "type": "text",
            "text": text,
            "capturedAt": "just now"
        }));
    }
    host.set_clipboard_entries(entries);

    let mut mgr = load_extension(host, "runeshell.clipboard");
    let ctx = default_modal_ctx();
    let outcome = mgr
        .on_modal_open("runeshell.clipboard", json!({}), &ctx)
        .expect("opening 200 large clipboard entries must stay well inside the 50ms Luau budget");
    assert!(!outcome.cancel);
    assert_eq!(ipc_state(&mut mgr, "runeshell.clipboard")["count"], 200);

    let tree = mgr
        .render_modal("runeshell.clipboard", &ctx)
        .expect("render modal with 200 large entries");
    let mut texts = Vec::new();
    collect_texts(&tree, &mut texts);
    assert!(texts.iter().any(|t| t.contains("200 items")));

    // Typing a query must also filter 200 large entries cleanly within the 50ms budget
    type_string(&mut mgr, "runeshell.clipboard", "unique_needle");
    assert_eq!(ipc_state(&mut mgr, "runeshell.clipboard")["filtered"], 1);
    assert_eq!(
        ipc_state(&mut mgr, "runeshell.clipboard")["selected_id"],
        "e-42"
    );
}
