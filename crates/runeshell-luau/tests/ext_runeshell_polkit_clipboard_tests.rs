use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use runeshell_luau::{
    Capability, ExtensionKind, ExtensionManager, ExtensionStatus, HostBridge, HostResult, ImageFit,
    ManifestSource, ModalChrome, ModalCtx, ModalKeyPolicy, ModalPlacement, ProcessSpawnRequest,
    UiCommand, ViewNode,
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

#[derive(Default)]
struct MockHostState {
    polkit_active: Option<Value>,
    polkit_calls: Vec<(String, Value)>,
    polkit_submit_response: Option<Value>,
    polkit_unlock_response: Option<Value>,
    clipboard_entries: Vec<Value>,
    clipboard_calls: Vec<(String, Value)>,
    ui_commands: Vec<(String, UiCommand)>,
    spawned: Vec<(String, ProcessSpawnRequest)>,
    registered_ipc: Vec<(String, String)>,
    next_pid: u32,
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
        self.lock().polkit_active = active;
    }

    fn set_polkit_submit_response(&self, resp: Value) {
        self.lock().polkit_submit_response = Some(resp);
    }

    fn set_polkit_unlock_response(&self, resp: Value) {
        self.lock().polkit_unlock_response = Some(resp);
    }

    fn set_clipboard_entries(&self, entries: Vec<Value>) {
        self.lock().clipboard_entries = entries;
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

    fn clear_records(&self) {
        let mut s = self.lock();
        s.polkit_calls.clear();
        s.clipboard_calls.clear();
        s.ui_commands.clear();
        s.spawned.clear();
    }
}

impl HostBridge for PolkitClipboardMockHost {
    fn ui_command(&self, ext_id: &str, command: UiCommand) -> HostResult<Value> {
        self.lock().ui_commands.push((ext_id.to_owned(), command));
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
        s.spawned.push((ext_id.to_owned(), request));
        Ok(pid)
    }

    fn polkit_call(&self, _ext_id: &str, method: &str, params: Value) -> HostResult<Value> {
        let mut s = self.lock();
        s.polkit_calls.push((method.to_owned(), params.clone()));
        match method {
            "active" => Ok(s.polkit_active.clone().unwrap_or(Value::Null)),
            "select_identity" => {
                if let Some(arr) = params.as_array()
                    && let Some(user) = arr.get(1).and_then(Value::as_str)
                    && let Some(active) = s.polkit_active.as_mut()
                {
                    active["selected_identity"] = Value::String(user.to_owned());
                }
                Ok(Value::Bool(true))
            }
            "submit" => {
                let resp = s
                    .polkit_submit_response
                    .clone()
                    .unwrap_or_else(|| json!({ "ok": true, "outcome": "succeeded" }));
                if resp["ok"] == Value::Bool(true) {
                    s.polkit_active = None;
                }
                Ok(resp)
            }
            "cancel" => {
                s.polkit_active = None;
                Ok(Value::Bool(true))
            }
            "unlock_drive" => {
                let resp = s
                    .polkit_unlock_response
                    .clone()
                    .unwrap_or_else(|| json!({ "ok": true, "outcome": "succeeded" }));
                Ok(resp)
            }
            _ => Ok(Value::Null),
        }
    }

    fn clipboard_call(&self, _ext_id: &str, method: &str, params: Value) -> HostResult<Value> {
        let mut s = self.lock();
        s.clipboard_calls.push((method.to_owned(), params.clone()));
        match method {
            "list" => Ok(Value::Array(s.clipboard_entries.clone())),
            "copy" => Ok(Value::Bool(true)),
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

    // Idle `polkit.changed` while closed returns false (zero redundant redraws)
    let idle_notified = mgr.on_event(
        "polkit.changed",
        json!({ "registered": true, "active": null, "queue": [] }),
    );
    assert!(idle_notified.is_empty());

    let ctx = default_modal_ctx();
    mgr.on_modal_open("runeshell.polkit", json!({}), &ctx);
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
fn polkit_drive_unlock_mode_submits_device_passphrase_error_and_success() {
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

    // Wrong passphrase -> unlock_drive(device, passphrase) returns error, clears password, stays open
    host.set_polkit_unlock_response(json!({
        "ok": false,
        "error": "Incorrect passphrase"
    }));
    host.clear_records();
    assert!(mgr.on_modal_key("runeshell.polkit", key_ev("Enter")));

    let calls = host.polkit_calls();
    assert!(
        calls
            .iter()
            .any(|(m, p)| m == "unlock_drive" && p == &json!(["/dev/nvme0n1p3", "bad-pass"])),
        "expected unlock_drive(device, passphrase), got: {calls:?}"
    );
    let st = ipc_state(&mut mgr, "runeshell.polkit");
    assert_eq!(st["opened"], true);
    assert_eq!(st["password_len"], 0);
    assert_eq!(st["error_text"], "Incorrect passphrase");
    assert!(host.ui_commands().is_empty());

    // Correct passphrase -> succeeds and closes modal
    host.set_polkit_unlock_response(json!({ "ok": true, "outcome": "succeeded" }));
    type_string(&mut mgr, "runeshell.polkit", "correct-passphrase");
    host.clear_records();
    assert!(mgr.on_modal_key("runeshell.polkit", key_ev("Enter")));

    assert!(host.polkit_calls().iter().any(|(m, p)| {
        m == "unlock_drive" && p == &json!(["/dev/nvme0n1p3", "correct-passphrase"])
    }));
    assert_eq!(ipc_state(&mut mgr, "runeshell.polkit")["password_len"], 0);
    assert!(host.ui_commands().iter().any(|(id, cmd)| {
        id == "runeshell.polkit"
            && matches!(cmd, UiCommand::CloseModal { reason: Some(r), .. } if r == "apply")
    }));
}

#[test]
fn polkit_drive_unlock_with_queued_cookie_uses_submit_and_cancel() {
    let host = PolkitClipboardMockHost::new();
    let cookie = "drive-unlock:/dev/sda2";
    host.set_polkit_active(Some(json!({
        "cookie": cookie,
        "kind": { "kind": "drive-unlock", "device": "/dev/sda2", "label": "Archive HDD" },
        "action_id": "org.omarchy.drive-unlock",
        "message": "Unlock Archive HDD",
        "icon_name": "drive-harddisk-encrypted",
        "identities": [],
        "selected_identity": "",
        "status": { "state": "awaiting-input" },
        "prompt_text": "Passphrase",
        "echo_on": false
    })));

    let mut mgr = load_extension(host.clone(), "runeshell.polkit");
    let ctx = default_modal_ctx();
    mgr.on_modal_open(
        "runeshell.polkit",
        json!({
            "mode": "drive_unlock",
            "cookie": cookie,
            "device": "/dev/sda2",
            "label": "Archive HDD"
        }),
        &ctx,
    );

    type_string(&mut mgr, "runeshell.polkit", "luks-key");
    host.clear_records();
    assert!(mgr.on_modal_key("runeshell.polkit", key_ev("Enter")));
    assert!(
        host.polkit_calls()
            .iter()
            .any(|(m, p)| m == "submit" && p == &json!([cookie, "", "luks-key"]))
    );
    assert_eq!(ipc_state(&mut mgr, "runeshell.polkit")["password_len"], 0);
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
            "text": "café latte recipe",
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
        assert_eq!(img.decode_width, Some(320.0));
        assert_eq!(img.decode_height, Some(320.0));
    }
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

    // Ctrl+U clears query, then UTF-8 typing + Backspace ("café" -> Backspace -> "caf")
    assert!(mgr.on_modal_key("runeshell.clipboard", key_ev_mods("u", false, true)));
    assert_eq!(ipc_state(&mut mgr, "runeshell.clipboard")["filtered"], 3);
    type_string(&mut mgr, "runeshell.clipboard", "café");
    assert_eq!(ipc_state(&mut mgr, "runeshell.clipboard")["filtered"], 1);
    assert_eq!(
        ipc_state(&mut mgr, "runeshell.clipboard")["selected_id"],
        "entry-3"
    );
    assert!(mgr.on_modal_key("runeshell.clipboard", key_ev("Backspace")));
    assert_eq!(ipc_state(&mut mgr, "runeshell.clipboard")["query"], "caf");
    assert_eq!(ipc_state(&mut mgr, "runeshell.clipboard")["filtered"], 1);

    // Enter selects entry-3 -> copy_entry("entry-3") + hyprctl o.universal_paste + close
    host.clear_records();
    assert!(mgr.on_modal_key("runeshell.clipboard", key_ev("Enter")));

    assert!(
        host.clipboard_calls()
            .iter()
            .any(|(m, p)| m == "copy" && p == &json!("entry-3"))
    );
    let spawned = host.spawned();
    assert_eq!(spawned.len(), 1);
    assert_eq!(spawned[0].1.program, "hyprctl");
    assert_eq!(spawned[0].1.args, vec!["dispatch", "o.universal_paste"]);
    assert!(spawned[0].1.detached);
    assert!(host.ui_commands().iter().any(|(id, cmd)| {
        id == "runeshell.clipboard"
            && matches!(cmd, UiCommand::CloseModal { reason: Some(r), .. } if r == "apply")
    }));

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
