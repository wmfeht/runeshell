use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use runeshell_luau::{
    Capability, ExtensionKind, ExtensionManager, ExtensionStatus, HostBridge, HostError,
    HostResult, ManifestSource, ModalChrome, ModalCtx, ModalKeyPolicy, ModalPlacement, OverlayCtx,
    OverlayInputMode, ProcessRunOutput, ProcessRunRequest, ProcessSpawnRequest, TimerSpec,
    UiCommand, ViewNode, XdgPaths,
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

fn default_overlay_ctx() -> OverlayCtx {
    OverlayCtx {
        monitor_name: "DP-1".to_owned(),
        width: 1920,
        height: 1080,
        scale: 1.0,
        font_scale: 1.0,
        reduce_motion: false,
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

fn find_progress(node: &ViewNode) -> Option<(f32, Option<String>)> {
    match node {
        ViewNode::Progress {
            fraction, color, ..
        } => Some((*fraction, color.clone())),
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Box { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. } => children.iter().find_map(find_progress),
        _ => None,
    }
}

#[derive(Default)]
struct MockHostState {
    files: BTreeMap<String, Vec<u8>>,
    fail_writes: HashSet<String>,
    ui_commands: Vec<(String, UiCommand)>,
    spawned: Vec<(String, ProcessSpawnRequest)>,
    run_requests: Vec<(String, ProcessRunRequest)>,
    run_responses: BTreeMap<String, ProcessRunOutput>,
    scheduled_timers: Vec<(String, String, TimerSpec)>,
    cancelled_timers: Vec<(String, String)>,
    registered_ipc: Vec<(String, String)>,
    next_timer_id: u64,
    next_pid: u32,
}

struct MockModalHost {
    state: Mutex<MockHostState>,
}

impl MockModalHost {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(MockHostState {
                next_timer_id: 1,
                next_pid: 4000,
                ..MockHostState::default()
            }),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, MockHostState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn seed_file(&self, path: &str, content: &str) {
        self.lock()
            .files
            .insert(path.to_owned(), content.as_bytes().to_vec());
    }

    fn fail_write_for(&self, path: &str) {
        self.lock().fail_writes.insert(path.to_owned());
    }

    fn read_file_str(&self, path: &str) -> Option<String> {
        self.lock()
            .files
            .get(path)
            .and_then(|b| String::from_utf8(b.clone()).ok())
    }

    fn file_exists(&self, path: &str) -> bool {
        self.lock().files.contains_key(path)
    }

    fn set_run_response(&self, program: &str, output: ProcessRunOutput) {
        self.lock().run_responses.insert(program.to_owned(), output);
    }

    fn ui_commands(&self) -> Vec<(String, UiCommand)> {
        self.lock().ui_commands.clone()
    }

    fn spawned(&self) -> Vec<(String, ProcessSpawnRequest)> {
        self.lock().spawned.clone()
    }

    fn run_requests(&self) -> Vec<(String, ProcessRunRequest)> {
        self.lock().run_requests.clone()
    }

    fn scheduled_timers(&self) -> Vec<(String, String, TimerSpec)> {
        self.lock().scheduled_timers.clone()
    }

    fn cancelled_timers(&self) -> Vec<(String, String)> {
        self.lock().cancelled_timers.clone()
    }

    fn registered_ipc(&self) -> Vec<(String, String)> {
        self.lock().registered_ipc.clone()
    }

    fn clear_records(&self) {
        let mut s = self.lock();
        s.ui_commands.clear();
        s.spawned.clear();
        s.run_requests.clear();
        s.scheduled_timers.clear();
        s.cancelled_timers.clear();
    }
}

impl HostBridge for MockModalHost {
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

    fn timer_schedule(&self, ext_id: &str, spec: TimerSpec) -> HostResult<String> {
        let mut s = self.lock();
        let id = format!("timer-{}", s.next_timer_id);
        s.next_timer_id += 1;
        s.scheduled_timers
            .push((ext_id.to_owned(), id.clone(), spec));
        Ok(id)
    }

    fn timer_cancel(&self, ext_id: &str, timer_id: &str) -> HostResult<bool> {
        self.lock()
            .cancelled_timers
            .push((ext_id.to_owned(), timer_id.to_owned()));
        Ok(true)
    }

    fn fs_read(&self, _ext_id: &str, path: &str) -> HostResult<String> {
        let s = self.lock();
        let Some(bytes) = s.files.get(path) else {
            return Err(HostError::NotFound(format!("missing mock file: {path}")));
        };
        String::from_utf8(bytes.clone()).map_err(|e| HostError::OperationFailed(e.to_string()))
    }

    fn fs_write_atomic(&self, _ext_id: &str, path: &str, data: &[u8]) -> HostResult<()> {
        let mut s = self.lock();
        if s.fail_writes.contains(path) {
            return Err(HostError::OperationFailed(format!(
                "simulated write error for {path}"
            )));
        }
        s.files.insert(path.to_owned(), data.to_vec());
        Ok(())
    }

    fn fs_exists(&self, _ext_id: &str, path: &str) -> HostResult<bool> {
        Ok(self.lock().files.contains_key(path))
    }

    fn xdg_paths(&self) -> HostResult<XdgPaths> {
        Ok(XdgPaths {
            home: "/mock/home".to_owned(),
            config_home: "/mock/config".to_owned(),
            state_home: "/mock/state".to_owned(),
            cache_home: "/mock/cache".to_owned(),
            data_home: "/mock/data".to_owned(),
            runtime_dir: Some("/mock/runtime".to_owned()),
        })
    }

    fn process_run(
        &self,
        ext_id: &str,
        request: ProcessRunRequest,
    ) -> HostResult<ProcessRunOutput> {
        let mut s = self.lock();
        let program = request.program.clone();
        s.run_requests.push((ext_id.to_owned(), request));
        if let Some(resp) = s.run_responses.get(&program).cloned() {
            Ok(resp)
        } else {
            Ok(ProcessRunOutput {
                exit_code: 0,
                stdout: String::new(),
                stderr: String::new(),
                timed_out: false,
            })
        }
    }

    fn process_spawn(&self, ext_id: &str, request: ProcessSpawnRequest) -> HostResult<u32> {
        let mut s = self.lock();
        let pid = s.next_pid;
        s.next_pid += 1;
        s.spawned.push((ext_id.to_owned(), request));
        Ok(pid)
    }
}

fn load_extension(host: Arc<MockModalHost>, name: &str) -> ExtensionManager {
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

// ============================================================================
// 1. runeshell.emojis
// ============================================================================

#[test]
fn emojis_manifest_and_search_navigate_copy_recents_escape() {
    let host = MockModalHost::new();
    // Mix Omarchy surrogate-pair schema and richer object schema
    host.seed_file(
        "/mock/emojis.json",
        r#"[
            {"e":"\ud83d\ude00","k":"grinning face smile happy"},
            {"e":"\ud83d\ude80","k":"rocket space launch fast","category":"Travel"},
            {"e":"\ud83c\udf55","k":"pizza food cheese slice","category":"Food"},
            {"e":"\ud83d\udd25","k":"fire flame hot lit","category":"Nature"}
        ]"#,
    );

    let mut mgr = load_extension(host.clone(), "runeshell.emojis");
    let manifest = mgr
        .extension_manifest("runeshell.emojis")
        .expect("emojis manifest");
    assert!(manifest.has_kind(ExtensionKind::Modal));
    assert!(manifest.has_capability(Capability::Fs));
    assert!(manifest.has_capability(Capability::Process));
    assert!(manifest.has_capability(Capability::Ui));
    assert!(manifest.has_capability(Capability::Ipc));
    assert!(manifest.has_capability(Capability::Clipboard));

    let spec = mgr
        .modal_spec("runeshell.emojis")
        .expect("emojis modal spec");
    assert_eq!(spec.placement, ModalPlacement::Center);
    assert_eq!(spec.chrome, ModalChrome::Card);
    assert_eq!(spec.keys, ModalKeyPolicy::Exclusive);
    assert_eq!(
        mgr.resolve_modal_id("emojis").as_deref(),
        Some("runeshell.emojis")
    );
    assert_eq!(
        mgr.resolve_modal_id("emoji-picker").as_deref(),
        Some("runeshell.emojis")
    );

    let ctx = default_modal_ctx();
    let outcome = mgr
        .on_modal_open(
            "runeshell.emojis",
            json!({ "emojis_path": "/mock/emojis.json" }),
            &ctx,
        )
        .expect("emojis on_modal_open");
    assert!(!outcome.cancel);

    // Surrogate pair decoded to UTF-8 grinning face
    let state = ipc_state(&mut mgr, "runeshell.emojis");
    assert_eq!(state["count"], 4);
    assert_eq!(state["filtered"], 4);
    assert_eq!(state["selected_glyph"], "😀");

    // Navigate right -> rocket, left -> grinning face
    assert!(mgr.on_modal_key("runeshell.emojis", key_ev("Right")));
    assert_eq!(
        ipc_state(&mut mgr, "runeshell.emojis")["selected_glyph"],
        "🚀"
    );
    assert!(mgr.on_modal_key("runeshell.emojis", key_ev("Left")));
    assert_eq!(
        ipc_state(&mut mgr, "runeshell.emojis")["selected_glyph"],
        "😀"
    );

    // Filter by keyword "pizza"
    type_string(&mut mgr, "runeshell.emojis", "pizza");
    let filtered_state = ipc_state(&mut mgr, "runeshell.emojis");
    assert_eq!(filtered_state["filtered"], 1);
    assert_eq!(filtered_state["selected_glyph"], "🍕");

    let tree = mgr
        .render_modal("runeshell.emojis", &ctx)
        .expect("emojis modal tree");
    let mut texts = Vec::new();
    collect_texts(&tree, &mut texts);
    assert!(texts.iter().any(|t| t == "🍕"));
    assert!(texts.iter().any(|t| t == "pizza"));

    // Select via Enter -> clipboard copy, writes recents, closes modal, and schedules 150ms auto-paste by default
    host.clear_records();
    assert!(mgr.on_modal_key("runeshell.emojis", key_ev("Enter")));

    let cmds = host.ui_commands();
    assert!(cmds.iter().any(|(id, cmd)| {
        id == "runeshell.emojis" && matches!(cmd, UiCommand::ClipboardCopy { text } if text == "🍕")
    }));
    assert!(cmds.iter().any(|(id, cmd)| {
        id == "runeshell.emojis"
            && matches!(cmd, UiCommand::CloseModal { reason: Some(r), .. } if r == "apply")
    }));
    let timers = host.scheduled_timers();
    assert_eq!(timers.len(), 1);
    assert_eq!(
        timers[0].2,
        TimerSpec::AfterMs {
            delay_ms: 150,
            topic: "emojis.auto_paste".to_owned(),
        }
    );
    assert!(host.spawned().is_empty());
    mgr.on_event("emojis.auto_paste", json!({ "timer_id": timers[0].1 }));
    let spawned = host.spawned();
    assert_eq!(spawned.len(), 1);
    assert_eq!(spawned[0].1.program, "hyprctl");
    assert_eq!(spawned[0].1.args, vec!["dispatch", "o.universal_paste"]);

    let recents_raw = host
        .read_file_str("/mock/state/omarchy/emoji-recents.json")
        .expect("recents persisted");
    assert_eq!(recents_raw, r#"["🍕"]"#);

    // Reopen with auto_paste=false: recents loaded, Tab cycles to Recent category, and Enter skips auto-paste
    host.clear_records();
    mgr.on_modal_open(
        "runeshell.emojis",
        json!({ "emojis_path": "/mock/emojis.json", "auto_paste": false }),
        &ctx,
    );
    assert!(mgr.on_modal_key("runeshell.emojis", key_ev("Tab")));
    let recent_state = ipc_state(&mut mgr, "runeshell.emojis");
    assert_eq!(recent_state["category"], "Recent");
    assert_eq!(recent_state["filtered"], 1);
    assert_eq!(recent_state["selected_glyph"], "🍕");

    assert!(mgr.on_modal_key("runeshell.emojis", key_ev("Enter")));
    assert!(
        host.scheduled_timers().is_empty(),
        "auto_paste=false should not schedule auto-paste timer"
    );
    assert!(
        host.spawned().is_empty(),
        "auto_paste=false should not spawn hyprctl"
    );

    // Escape clears active query first, then closes on second Escape
    host.clear_records();
    mgr.on_modal_open(
        "runeshell.emojis",
        json!({ "emojis_path": "/mock/emojis.json" }),
        &ctx,
    );
    type_string(&mut mgr, "runeshell.emojis", "fire");
    assert!(mgr.on_modal_key("runeshell.emojis", key_ev("Escape")));
    assert_eq!(ipc_state(&mut mgr, "runeshell.emojis")["query"], "");
    assert!(host.ui_commands().is_empty());

    assert!(mgr.on_modal_key("runeshell.emojis", key_ev("Escape")));
    assert!(host.ui_commands().iter().any(|(id, cmd)| {
        id == "runeshell.emojis"
            && matches!(cmd, UiCommand::CloseModal { reason: Some(r), .. } if r == "escape")
    }));
}

#[test]
fn emojis_recents_fallback_path_when_primary_write_fails() {
    let host = MockModalHost::new();
    host.seed_file("/mock/emojis.json", r#"[{"e":"🔥","k":"fire"}]"#);
    host.fail_write_for("/mock/state/omarchy/emoji-recents.json");

    let mut mgr = load_extension(host.clone(), "runeshell.emojis");
    let ctx = default_modal_ctx();
    mgr.on_modal_open(
        "runeshell.emojis",
        json!({ "emojis_path": "/mock/emojis.json" }),
        &ctx,
    );
    assert!(mgr.on_modal_key("runeshell.emojis", key_ev("Enter")));

    let fallback_raw = host
        .read_file_str("/mock/state/runeshell/emoji-recents.json")
        .expect("fallback recents file written");
    assert_eq!(fallback_raw, r#"["🔥"]"#);
}

#[test]
fn emojis_grid_vertical_navigation_and_backspace() {
    let host = MockModalHost::new();
    let mut entries = Vec::new();
    for i in 0..12 {
        entries.push(json!({
            "glyph": format!("E{i}"),
            "name": format!("emoji_{i}"),
            "keywords": format!("item{i} group"),
            "category": "Test"
        }));
    }
    host.seed_file(
        "/mock/grid_emojis.json",
        &serde_json::to_string(&entries).expect("serialize grid emojis"),
    );

    let mut mgr = load_extension(host, "runeshell.emojis");
    let ctx = default_modal_ctx();
    mgr.on_modal_open(
        "runeshell.emojis",
        json!({ "emojis_path": "/mock/grid_emojis.json" }),
        &ctx,
    );

    // Default 8 columns: index 1 -> Down -> index 9 ("E8"), Up -> index 1 ("E0")
    assert_eq!(
        ipc_state(&mut mgr, "runeshell.emojis")["selected_glyph"],
        "E0"
    );
    assert!(mgr.on_modal_key("runeshell.emojis", key_ev("Down")));
    assert_eq!(
        ipc_state(&mut mgr, "runeshell.emojis")["selected_glyph"],
        "E8"
    );
    assert!(mgr.on_modal_key("runeshell.emojis", key_ev("Up")));
    assert_eq!(
        ipc_state(&mut mgr, "runeshell.emojis")["selected_glyph"],
        "E0"
    );

    // Type query then Backspace narrows and restores
    type_string(&mut mgr, "runeshell.emojis", "item11");
    assert_eq!(ipc_state(&mut mgr, "runeshell.emojis")["filtered"], 1);
    assert!(mgr.on_modal_key("runeshell.emojis", key_ev("Backspace")));
    // "item1" matches item1, item10, item11
    assert_eq!(ipc_state(&mut mgr, "runeshell.emojis")["filtered"], 3);
}

#[test]
fn emojis_json_strict_unicode_escapes_and_lone_surrogates() {
    let host = MockModalHost::new();
    // Unpaired high surrogate (\ud83d followed by \u0041) and lone low surrogate (\udc00)
    host.seed_file(
        "/mock/surrogates.json",
        r#"[{"e":"\ud83d\u0041","k":"lone high"},{"e":"\udc00","k":"lone low"}]"#,
    );
    // Truncated/invalid \u escape must fail decoding cleanly (0 items, no crash)
    host.seed_file("/mock/bad_escape.json", r#"[{"e":"\u12zz","k":"bad"}]"#);

    let mut mgr = load_extension(host, "runeshell.emojis");
    let ctx = default_modal_ctx();
    mgr.on_modal_open(
        "runeshell.emojis",
        json!({ "emojis_path": "/mock/surrogates.json" }),
        &ctx,
    );
    let st = ipc_state(&mut mgr, "runeshell.emojis");
    assert_eq!(st["count"], 2);
    assert_eq!(st["selected_glyph"], "\u{FFFD}A");
    assert!(mgr.on_modal_key("runeshell.emojis", key_ev("Right")));
    assert_eq!(
        ipc_state(&mut mgr, "runeshell.emojis")["selected_glyph"],
        "\u{FFFD}"
    );

    mgr.on_modal_open(
        "runeshell.emojis",
        json!({ "emojis_path": "/mock/bad_escape.json" }),
        &ctx,
    );
    assert_eq!(ipc_state(&mut mgr, "runeshell.emojis")["count"], 0);
}

// ============================================================================
// 2. runeshell.reminders
// ============================================================================

#[test]
fn reminders_two_step_preset_custom_explicit_argv_and_step_back() {
    let host = MockModalHost::new();
    let mut mgr = load_extension(host.clone(), "runeshell.reminders");

    let spec = mgr
        .modal_spec("runeshell.reminders")
        .expect("reminders modal spec");
    assert_eq!(spec.placement, ModalPlacement::Center);
    assert_eq!(spec.chrome, ModalChrome::Card);
    assert_eq!(spec.keys, ModalKeyPolicy::Exclusive);
    assert_eq!(
        mgr.resolve_modal_id("reminders").as_deref(),
        Some("runeshell.reminders")
    );
    assert_eq!(
        mgr.resolve_modal_id("reminder").as_deref(),
        Some("runeshell.reminders")
    );

    let ctx = default_modal_ctx();
    mgr.on_modal_open("runeshell.reminders", json!({}), &ctx);

    // Step 1: move from default 5m -> 10m via Right arrow, then Enter to Step 2
    assert!(mgr.on_modal_key("runeshell.reminders", key_ev("Right")));
    assert!(mgr.on_modal_key("runeshell.reminders", key_ev("Enter")));
    let st = ipc_state(&mut mgr, "runeshell.reminders");
    assert_eq!(st["step"], "message");
    assert_eq!(st["when"], "10m");
    assert_eq!(st["minutes"], 10);

    // Step 2: Escape backs out to Step 1
    assert!(mgr.on_modal_key("runeshell.reminders", key_ev("Escape")));
    assert_eq!(ipc_state(&mut mgr, "runeshell.reminders")["step"], "when");

    // Invalid / zero durations stay on Step 1 with error_text
    type_string(&mut mgr, "runeshell.reminders", "0m");
    assert!(mgr.on_modal_key("runeshell.reminders", key_ev("Enter")));
    let err_st = ipc_state(&mut mgr, "runeshell.reminders");
    assert_eq!(err_st["step"], "when");
    assert!(
        !err_st["error_text"].as_str().unwrap_or("").is_empty(),
        "zero duration must report validation error"
    );

    // Clear with Backspace x2, type invalid "abc"
    assert!(mgr.on_modal_key("runeshell.reminders", key_ev("Backspace")));
    assert!(mgr.on_modal_key("runeshell.reminders", key_ev("Backspace")));
    type_string(&mut mgr, "runeshell.reminders", "abc");
    assert!(mgr.on_modal_key("runeshell.reminders", key_ev("Enter")));
    assert_eq!(ipc_state(&mut mgr, "runeshell.reminders")["step"], "when");

    // Clear and type custom duration "45m" -> normalized to 45 minutes
    assert!(mgr.on_modal_key("runeshell.reminders", key_ev("Backspace")));
    assert!(mgr.on_modal_key("runeshell.reminders", key_ev("Backspace")));
    assert!(mgr.on_modal_key("runeshell.reminders", key_ev("Backspace")));
    type_string(&mut mgr, "runeshell.reminders", "45m");
    assert!(mgr.on_modal_key("runeshell.reminders", key_ev("Enter")));
    let st45 = ipc_state(&mut mgr, "runeshell.reminders");
    assert_eq!(st45["step"], "message");
    assert_eq!(st45["minutes"], 45);

    // Left arrow when message is empty also backs out to Step 1
    assert!(mgr.on_modal_key("runeshell.reminders", key_ev("Left")));
    assert_eq!(ipc_state(&mut mgr, "runeshell.reminders")["step"], "when");

    // Advance again and enter message containing shell metacharacters (verifies explicit argv)
    assert!(mgr.on_modal_key("runeshell.reminders", key_ev("Enter")));
    type_string(&mut mgr, "runeshell.reminders", "Check oven; $(rm -rf /)");

    let tree = mgr
        .render_modal("runeshell.reminders", &ctx)
        .expect("reminders modal tree");
    let mut texts = Vec::new();
    collect_texts(&tree, &mut texts);
    assert!(texts.iter().any(|t| t == "45m"));
    assert!(texts.iter().any(|t| t == "Check oven; $(rm -rf /)"));

    host.clear_records();
    assert!(mgr.on_modal_key("runeshell.reminders", key_ev("Enter")));

    let spawned = host.spawned();
    assert_eq!(spawned.len(), 1);
    assert_eq!(spawned[0].1.program, "omarchy-reminder");
    // Exact /usr/bin/omarchy-reminder CLI: `<minutes> [message]` (NO `set` subcommand!)
    assert_eq!(spawned[0].1.args, vec!["45", "Check oven; $(rm -rf /)"]);
    assert!(spawned[0].1.detached);
    assert!(host.ui_commands().iter().any(|(id, cmd)| {
        id == "runeshell.reminders"
            && matches!(cmd, UiCommand::CloseModal { reason: Some(r), .. } if r == "apply")
    }));

    // Duration normalization: 1h30m -> "90", plain "15" -> "15", preset 2h -> "120"
    host.clear_records();
    mgr.on_modal_open(
        "runeshell.reminders",
        json!({
            "when": "1h30m",
            "message": "Team sync",
            "step": "message",
            "state_file": "/mock/state/reminder.json"
        }),
        &ctx,
    );
    assert!(mgr.on_modal_key("runeshell.reminders", key_ev("Enter")));
    let spawned_90 = host.spawned();
    assert_eq!(spawned_90.len(), 1);
    assert_eq!(spawned_90[0].1.program, "omarchy-reminder");
    assert_eq!(spawned_90[0].1.args, vec!["90", "Team sync"]);

    let state_json = host
        .read_file_str("/mock/state/reminder.json")
        .expect("reminder state file written");
    let parsed: Value = serde_json::from_str(&state_json).expect("valid JSON");
    assert_eq!(parsed["minutes"], 90);
    assert_eq!(parsed["when"], "1h30m");
    assert_eq!(parsed["message"], "Team sync");

    // Plain integer minutes with empty message -> single arg ["15"]
    host.clear_records();
    mgr.on_modal_open(
        "runeshell.reminders",
        json!({ "when": "15", "step": "message" }),
        &ctx,
    );
    assert!(mgr.on_modal_key("runeshell.reminders", key_ev("Enter")));
    assert_eq!(host.spawned()[0].1.args, vec!["15"]);

    // Step 1 Escape closes cleanly without spawning
    host.clear_records();
    mgr.on_modal_open("runeshell.reminders", json!({}), &ctx);
    assert!(mgr.on_modal_key("runeshell.reminders", key_ev("Escape")));
    assert!(host.spawned().is_empty());
    assert!(host.ui_commands().iter().any(|(id, cmd)| {
        id == "runeshell.reminders"
            && matches!(cmd, UiCommand::CloseModal { reason: Some(r), .. } if r == "escape")
    }));
}

// ============================================================================
// 3. runeshell.menu-dialog
// ============================================================================

#[test]
fn menu_dialog_select_single_tab_parsing_onchange_and_cancel_donefile() {
    let host = MockModalHost::new();
    let mut mgr = load_extension(host.clone(), "runeshell.menu-dialog");

    let spec = mgr
        .modal_spec("runeshell.menu-dialog")
        .expect("menu-dialog modal spec");
    assert_eq!(spec.placement, ModalPlacement::Center);
    assert_eq!(spec.chrome, ModalChrome::Card);
    assert_eq!(spec.keys, ModalKeyPolicy::Exclusive);
    assert_eq!(
        mgr.resolve_modal_id("menu.select").as_deref(),
        Some("runeshell.menu-dialog")
    );
    assert_eq!(
        mgr.resolve_modal_id("menu.input").as_deref(),
        Some("runeshell.menu-dialog")
    );
    assert_eq!(
        mgr.resolve_modal_id("menu.keybindings").as_deref(),
        Some("runeshell.menu-dialog")
    );

    let ctx = default_modal_ctx();
    mgr.on_modal_open(
        "runeshell.menu-dialog",
        json!({
            "mode": "select",
            "prompt": "Choose Output",
            "options": [
                "󰓃\tSpeakers\talsa_output.pci",
                "󰋋\tHeadphones\tbluez_output.wh1000",
                "Plain Option"
            ],
            "onChange": ["preview-sink", "--id"],
            "selectionFile": "/tmp/sel1",
            "doneFile": "/tmp/done1"
        }),
        &ctx,
    );

    // Verify glyph, label, subtext render properly
    let tree = mgr
        .render_modal("runeshell.menu-dialog", &ctx)
        .expect("select modal tree");
    let mut texts = Vec::new();
    collect_texts(&tree, &mut texts);
    assert!(texts.iter().any(|t| t == "󰓃"));
    assert!(texts.iter().any(|t| t == "Speakers"));
    assert!(texts.iter().any(|t| t == "alsa_output.pci"));

    // Down arrow moves highlight to Headphones — single-select NEVER invokes onChange
    host.clear_records();
    assert!(mgr.on_modal_key("runeshell.menu-dialog", key_ev("Down")));
    assert!(host.spawned().is_empty());
    assert!(host.run_requests().is_empty());

    // Enter writes "<label>\t<subtext>" (never the glyph!) to selectionFile + doneFile
    assert!(mgr.on_modal_key("runeshell.menu-dialog", key_ev("Enter")));
    assert_eq!(
        host.read_file_str("/tmp/sel1").as_deref(),
        Some("Headphones\tbluez_output.wh1000\n")
    );
    assert!(host.file_exists("/tmp/done1"));

    // Subsequent on_modal_close must NOT clobber already-settled selectionFile
    mgr.on_modal_close("runeshell.menu-dialog", "apply");
    assert_eq!(
        host.read_file_str("/tmp/sel1").as_deref(),
        Some("Headphones\tbluez_output.wh1000\n")
    );

    // Cancel via Escape ALWAYS writes empty selectionFile + creates doneFile
    mgr.on_modal_open(
        "runeshell.menu-dialog",
        json!({
            "mode": "select",
            "prompt": "Cancel Test",
            "options": ["Alpha", "Beta"],
            "selectionFile": "/tmp/sel_esc",
            "doneFile": "/tmp/done_esc"
        }),
        &ctx,
    );
    assert!(mgr.on_modal_key("runeshell.menu-dialog", key_ev("Escape")));
    assert_eq!(host.read_file_str("/tmp/sel_esc").as_deref(), Some(""));
    assert!(host.file_exists("/tmp/done_esc"));

    // Cancel via outside-click (on_modal_close) ALWAYS writes empty selectionFile + creates doneFile
    mgr.on_modal_open(
        "runeshell.menu-dialog",
        json!({
            "mode": "select",
            "prompt": "Outside Click Test",
            "options": ["One", "Two"],
            "selectionFile": "/tmp/sel_click",
            "doneFile": "/tmp/done_click"
        }),
        &ctx,
    );
    mgr.on_modal_close("runeshell.menu-dialog", "outside-click");
    assert_eq!(host.read_file_str("/tmp/sel_click").as_deref(), Some(""));
    assert!(host.file_exists("/tmp/done_click"));
}

#[test]
fn menu_dialog_select_multiple_json_array_empty_apply_and_onchange() {
    let host = MockModalHost::new();
    let mut mgr = load_extension(host.clone(), "runeshell.menu-dialog");
    let ctx = default_modal_ctx();

    // Multiple without onChange: Apply button present, duplicate options deduplicated, JSON array output
    mgr.on_modal_open(
        "runeshell.menu-dialog",
        json!({
            "mode": "select",
            "prompt": "Select Packages",
            "multiple": true,
            "options": [
                "󰏗\tAlpha Tool",
                "󰏗\tBeta Runner",
                "󰏗\tGamma Suite",
                "󰏗\tAlpha Tool"
            ],
            "selected": ["Beta Runner"],
            "selectionFile": "/tmp/sel_multi",
            "doneFile": "/tmp/done_multi"
        }),
        &ctx,
    );

    let multi_tree = mgr
        .render_modal("runeshell.menu-dialog", &ctx)
        .expect("multi select tree");
    let mut multi_texts = Vec::new();
    collect_texts(&multi_tree, &mut multi_texts);
    assert!(multi_texts.iter().any(|t| t == "Apply"));

    // Row 1 (Alpha Tool) toggled on via Space
    assert!(mgr.on_modal_key("runeshell.menu-dialog", key_ev("Space")));
    // Move to row 3 (Gamma Suite) and toggle on via Tab
    assert!(mgr.on_modal_key("runeshell.menu-dialog", key_ev("Down")));
    assert!(mgr.on_modal_key("runeshell.menu-dialog", key_ev("Down")));
    assert!(mgr.on_modal_key("runeshell.menu-dialog", key_ev("Tab")));
    // Move back to row 2 (Beta Runner) and untoggle via Space
    assert!(mgr.on_modal_key("runeshell.menu-dialog", key_ev("Up")));
    assert!(mgr.on_modal_key("runeshell.menu-dialog", key_ev("Space")));

    // Commit with Enter -> deduplicated JSON string array
    assert!(mgr.on_modal_key("runeshell.menu-dialog", key_ev("Enter")));
    assert_eq!(
        host.read_file_str("/tmp/sel_multi").as_deref(),
        Some("[\"Alpha Tool\",\"Gamma Suite\"]\n")
    );
    assert!(host.file_exists("/tmp/done_multi"));

    // Multiple Apply with 0 items checked writes "[]\n" (non-empty -> exit 0 in omarchy-menu-select)
    mgr.on_modal_open(
        "runeshell.menu-dialog",
        json!({
            "mode": "select",
            "multiple": true,
            "options": ["Alpha Tool", "Beta Runner"],
            "selected": [],
            "selectionFile": "/tmp/sel_empty_multi",
            "doneFile": "/tmp/done_empty_multi"
        }),
        &ctx,
    );
    assert!(mgr.on_modal_key("runeshell.menu-dialog", key_ev("Enter")));
    assert_eq!(
        host.read_file_str("/tmp/sel_empty_multi").as_deref(),
        Some("[]\n")
    );
    assert!(host.file_exists("/tmp/done_empty_multi"));

    // Multiple WITH onChange:
    // - No Apply button rendered
    // - Arrow keys NEVER invoke onChange
    // - Enter/Space toggles and runs explicit argv (preserving empty arg "") + JSON array of selected values
    // - Exit 0 with JSON array stdout syncs checkmarks; non-zero exit reverts to last confirmed selection
    host.clear_records();
    host.set_run_response(
        "apply-toggle",
        ProcessRunOutput {
            exit_code: 0,
            stdout: r#"["Alpha Tool","Gamma Suite"]"#.to_owned(),
            stderr: String::new(),
            timed_out: false,
        },
    );
    mgr.on_modal_open(
        "runeshell.menu-dialog",
        json!({
            "mode": "select",
            "multiple": true,
            "options": ["Alpha Tool", "Beta Runner", "Gamma Suite"],
            "selected": ["Beta Runner"],
            "onChange": ["apply-toggle", "", "--apply"],
            "selectionFile": "/tmp/sel_oc",
            "doneFile": "/tmp/done_oc"
        }),
        &ctx,
    );

    let oc_tree = mgr
        .render_modal("runeshell.menu-dialog", &ctx)
        .expect("onChange select tree");
    let mut oc_texts = Vec::new();
    collect_texts(&oc_tree, &mut oc_texts);
    assert!(
        !oc_texts.iter().any(|t| t == "Apply"),
        "Apply button must be omitted when onChange is active"
    );

    // Arrow navigation must NOT invoke onChange
    assert!(mgr.on_modal_key("runeshell.menu-dialog", key_ev("Down")));
    assert!(mgr.on_modal_key("runeshell.menu-dialog", key_ev("Up")));
    assert!(host.run_requests().is_empty());

    // Enter toggles Alpha Tool, runs apply-toggle with ["", "--apply", "[\"Alpha Tool\",\"Beta Runner\"]"],
    // stays open, and syncs checkmarks to stdout ["Alpha Tool", "Gamma Suite"]
    assert!(mgr.on_modal_key("runeshell.menu-dialog", key_ev("Enter")));
    let reqs = host.run_requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].1.program, "apply-toggle");
    assert_eq!(
        reqs[0].1.args,
        vec!["", "--apply", r#"["Alpha Tool","Beta Runner"]"#]
    );
    let st_synced = ipc_state(&mut mgr, "runeshell.menu-dialog");
    assert_eq!(st_synced["opened"], true);
    assert_eq!(st_synced["checked"], json!(["Alpha Tool", "Gamma Suite"]));

    // Next toggle fails (exit code 1) -> checkmarks revert to last confirmed ["Alpha Tool", "Gamma Suite"]
    host.set_run_response(
        "apply-toggle",
        ProcessRunOutput {
            exit_code: 1,
            stdout: String::new(),
            stderr: "denied".to_owned(),
            timed_out: false,
        },
    );
    assert!(mgr.on_modal_key("runeshell.menu-dialog", key_ev("Space")));
    let st_reverted = ipc_state(&mut mgr, "runeshell.menu-dialog");
    assert_eq!(st_reverted["checked"], json!(["Alpha Tool", "Gamma Suite"]));

    // Escape closes and writes doneFile
    assert!(mgr.on_modal_key("runeshell.menu-dialog", key_ev("Escape")));
    assert!(host.file_exists("/tmp/done_oc"));

    // Fuzzy subsequence filter test: "gms" matches "Gamma Suite"
    mgr.on_modal_open(
        "runeshell.menu-dialog",
        json!({
            "mode": "select",
            "options": ["Alpha Tool", "Beta Runner", "Gamma Suite"],
            "selectionFile": "/tmp/sel_fuzzy",
            "doneFile": "/tmp/done_fuzzy"
        }),
        &ctx,
    );
    type_string(&mut mgr, "runeshell.menu-dialog", "gms");
    assert_eq!(
        ipc_state(&mut mgr, "runeshell.menu-dialog")["filtered_count"],
        1
    );
    assert!(mgr.on_modal_key("runeshell.menu-dialog", key_ev("Enter")));
    assert_eq!(
        host.read_file_str("/tmp/sel_fuzzy").as_deref(),
        Some("Gamma Suite\n")
    );
    assert!(host.file_exists("/tmp/done_fuzzy"));
}

#[test]
fn menu_dialog_input_password_submit_and_cancel_donefile() {
    let host = MockModalHost::new();
    let mut mgr = load_extension(host.clone(), "runeshell.menu-dialog");
    let ctx = default_modal_ctx();

    mgr.on_modal_open(
        "runeshell.menu-dialog",
        json!({
            "mode": "input",
            "prompt": "Wi-Fi Password",
            "initial": "sec",
            "placeholder": "Enter passphrase",
            "password": true,
            "selectionFile": "/tmp/in_sel",
            "doneFile": "/tmp/in_done"
        }),
        &ctx,
    );

    type_string(&mut mgr, "runeshell.menu-dialog", "ret!");
    // Rendered UI masks password and never leaks plaintext
    let tree = mgr
        .render_modal("runeshell.menu-dialog", &ctx)
        .expect("input modal tree");
    let mut texts = Vec::new();
    collect_texts(&tree, &mut texts);
    assert!(texts.iter().any(|t| t == "•••••••"));
    assert!(!texts.iter().any(|t| t.contains("secret")));

    assert!(mgr.on_modal_key("runeshell.menu-dialog", key_ev("Enter")));
    assert_eq!(
        host.read_file_str("/tmp/in_sel").as_deref(),
        Some("secret!\n")
    );
    assert!(host.file_exists("/tmp/in_done"));

    // Cancel input writes empty selectionFile + doneFile
    mgr.on_modal_open(
        "runeshell.menu-dialog",
        json!({
            "mode": "input",
            "prompt": "Name",
            "selectionFile": "/tmp/in_cancel_sel",
            "doneFile": "/tmp/in_cancel_done"
        }),
        &ctx,
    );
    type_string(&mut mgr, "runeshell.menu-dialog", "abc");
    assert!(mgr.on_modal_key("runeshell.menu-dialog", key_ev("Escape")));
    assert_eq!(
        host.read_file_str("/tmp/in_cancel_sel").as_deref(),
        Some("")
    );
    assert!(host.file_exists("/tmp/in_cancel_done"));
}

#[test]
fn menu_dialog_keybindings_search_and_close() {
    let host = MockModalHost::new();
    host.set_run_response(
        "omarchy-menu-keybindings",
        ProcessRunOutput {
            exit_code: 0,
            stdout: "SUPER + RETURN                      → Terminal\texec\talacritty\nSUPER + W                           → Close window\tkillactive\t\nSUPER + K                           → Keybindings\texec\tomarchy-menu-keybindings\n".to_owned(),
            stderr: String::new(),
            timed_out: false,
        },
    );
    let mut mgr = load_extension(host.clone(), "runeshell.menu-dialog");
    let ctx = default_modal_ctx();

    // Load via omarchy-menu-keybindings --records fallback
    mgr.on_modal_open(
        "runeshell.menu-dialog",
        json!({ "mode": "keybindings" }),
        &ctx,
    );
    assert_eq!(
        ipc_state(&mut mgr, "runeshell.menu-dialog")["filtered_count"],
        3
    );

    // Search narrows to "Close window"
    type_string(&mut mgr, "runeshell.menu-dialog", "close");
    assert_eq!(
        ipc_state(&mut mgr, "runeshell.menu-dialog")["filtered_count"],
        1
    );

    let tree = mgr
        .render_modal("runeshell.menu-dialog", &ctx)
        .expect("keybindings modal tree");
    let mut texts = Vec::new();
    collect_texts(&tree, &mut texts);
    assert!(texts.iter().any(|t| t == "SUPER + W"));
    assert!(texts.iter().any(|t| t == "Close window"));
    assert!(texts.iter().any(|t| t == "Windows"));

    host.clear_records();
    assert!(mgr.on_modal_key("runeshell.menu-dialog", key_ev("Escape")));
    assert!(host.ui_commands().iter().any(|(id, cmd)| {
        id == "runeshell.menu-dialog"
            && matches!(cmd, UiCommand::CloseModal { reason: Some(r), .. } if r == "escape")
    }));

    // Structured keybindings payload + reopening settles any prior unsettled doneFile
    mgr.on_modal_open(
        "runeshell.menu-dialog",
        json!({
            "mode": "input",
            "prompt": "First",
            "selectionFile": "/tmp/first_sel",
            "doneFile": "/tmp/first_done"
        }),
        &ctx,
    );
    mgr.on_modal_open(
        "runeshell.menu-dialog",
        json!({
            "mode": "keybindings",
            "keybindings": [
                { "keys": "SUPER + Space", "description": "App Launcher", "category": "Apps" },
                { "keys": "SUPER + L", "description": "Lock Screen", "category": "System" }
            ]
        }),
        &ctx,
    );
    assert!(
        host.file_exists("/tmp/first_done"),
        "reopening menu-dialog must settle prior unsettled doneFile"
    );
    assert_eq!(host.read_file_str("/tmp/first_sel").as_deref(), Some(""));

    type_string(&mut mgr, "runeshell.menu-dialog", "system");
    assert_eq!(
        ipc_state(&mut mgr, "runeshell.menu-dialog")["filtered_count"],
        1
    );
}

// ============================================================================
// 4. runeshell.osd
// ============================================================================

#[test]
fn osd_idle_nil_show_rapid_update_timer_expiry_and_ipc() {
    let host = MockModalHost::new();
    let mut mgr = load_extension(host.clone(), "runeshell.osd");

    let manifest = mgr
        .extension_manifest("runeshell.osd")
        .expect("osd manifest");
    assert!(manifest.has_kind(ExtensionKind::Overlay));
    assert!(manifest.has_capability(Capability::Ui));
    assert!(manifest.has_capability(Capability::Ipc));
    assert!(manifest.has_capability(Capability::Timer));
    assert!(
        host.registered_ipc()
            .iter()
            .any(|(id, target)| id == "runeshell.osd" && target == "osd")
    );
    assert!(host.ui_commands().iter().any(|(id, cmd)| {
        id == "runeshell.osd"
            && matches!(
                cmd,
                UiCommand::SetInputMode {
                    mode: OverlayInputMode::None
                }
            )
    }));

    // Idle returns None (zero HUD overhead)
    let octx = default_overlay_ctx();
    assert!(mgr.render_overlay("runeshell.osd", &octx).is_none());
    assert_eq!(
        mgr.on_ipc("osd", "ping", vec![]).expect("osd ping"),
        json!("ok")
    );
    assert_eq!(ipc_state(&mut mgr, "osd")["visible"], json!(false));

    // osd.show renders icon + label + progress bar and schedules 1500ms timer
    host.clear_records();
    let notified = mgr.on_event(
        "osd.show",
        json!({
            "icon": "volume",
            "label": "Volume",
            "percent": 75
        }),
    );
    assert!(notified.contains(&"runeshell.osd".to_owned()));

    let tree = mgr
        .render_overlay("runeshell.osd", &octx)
        .expect("OSD should render when active");
    let mut texts = Vec::new();
    collect_texts(&tree, &mut texts);
    assert!(texts.iter().any(|t| t == ""));
    assert!(texts.iter().any(|t| t == "Volume"));
    assert!(texts.iter().any(|t| t == "75%"));

    let (fraction, bar_color) = find_progress(&tree).expect("progress bar rendered");
    assert!((fraction - 0.75).abs() < 0.01);
    assert_eq!(bar_color.as_deref(), Some("accent"));

    let timers = host.scheduled_timers();
    assert_eq!(timers.len(), 1);
    let first_timer_id = timers[0].1.clone();
    assert_eq!(
        timers[0].2,
        TimerSpec::AfterMs {
            delay_ms: 1500,
            topic: "osd.hide".to_owned(),
        }
    );
    assert!(
        host.ui_commands()
            .iter()
            .any(|(_, cmd)| matches!(cmd, UiCommand::SetOverlay { visible: true, .. }))
    );

    // Rapid update cancels prior timer and schedules fresh timer without hiding overlay
    host.clear_records();
    mgr.on_event(
        "osd.show",
        json!({
            "icon": "volume-muted",
            "label": "Muted",
            "percent": 0,
            "timeout_ms": 1200
        }),
    );
    assert_eq!(
        host.cancelled_timers(),
        vec![("runeshell.osd".to_owned(), first_timer_id.clone())]
    );
    let timers2 = host.scheduled_timers();
    assert_eq!(timers2.len(), 1);
    let second_timer_id = timers2[0].1.clone();
    assert_eq!(
        timers2[0].2,
        TimerSpec::AfterMs {
            delay_ms: 1200,
            topic: "osd.hide".to_owned(),
        }
    );
    assert!(
        !host
            .ui_commands()
            .iter()
            .any(|(_, cmd)| matches!(cmd, UiCommand::SetOverlay { visible: false, .. }))
    );

    let muted_tree = mgr
        .render_overlay("runeshell.osd", &octx)
        .expect("muted osd overlay");
    let (_, muted_color) = find_progress(&muted_tree).expect("progress bar rendered");
    assert_eq!(muted_color.as_deref(), Some("muted"));

    // Stale osd.hide from first_timer_id MUST be ignored (returns false -> empty notified list,
    // stays visible, does NOT cancel second_timer_id!)
    host.clear_records();
    let stale_notified = mgr.on_event("osd.hide", json!({ "timer_id": first_timer_id }));
    assert!(stale_notified.is_empty());
    assert!(mgr.render_overlay("runeshell.osd", &octx).is_some());
    assert!(host.cancelled_timers().is_empty());

    // Matching osd.hide for second_timer_id clears overlay back to None
    host.clear_records();
    let hide_notified = mgr.on_event("osd.hide", json!({ "timer_id": second_timer_id }));
    assert!(hide_notified.contains(&"runeshell.osd".to_owned()));
    assert!(mgr.render_overlay("runeshell.osd", &octx).is_none());
    assert!(
        host.ui_commands()
            .iter()
            .any(|(_, cmd)| matches!(cmd, UiCommand::SetOverlay { visible: false, .. }))
    );

    // IPC show with JSON string (omarchy-osd wire format including progressText) + osd.close
    host.clear_records();
    let show_res = mgr
        .on_ipc(
            "osd",
            "show",
            vec![json!(
                r#"{"icon":"brightness","value":"50","max":"100","progressText":"50% (boost)","duration":"2000"}"#
            )],
        )
        .expect("osd ipc show");
    assert_eq!(show_res, json!("ok"));

    let st = ipc_state(&mut mgr, "osd");
    assert_eq!(st["visible"], true);
    assert_eq!(st["glyph"], "󰃠");
    assert_eq!(st["percent"], 50);
    assert_eq!(st["progress_text"], "50% (boost)");

    let boost_tree = mgr
        .render_overlay("runeshell.osd", &octx)
        .expect("osd progressText tree");
    let mut boost_texts = Vec::new();
    collect_texts(&boost_tree, &mut boost_texts);
    assert!(boost_texts.iter().any(|t| t == "50% (boost)"));

    let active_timer = host.scheduled_timers()[0].1.clone();
    assert_ne!(active_timer, second_timer_id);

    // osd.hide without timer_id cancels active timer and clears immediately
    host.clear_records();
    mgr.on_event("osd.hide", json!({}));
    assert!(mgr.render_overlay("runeshell.osd", &octx).is_none());
    assert_eq!(
        host.cancelled_timers(),
        vec![("runeshell.osd".to_owned(), active_timer)]
    );

    // osd.close clears immediately and cancels active timer
    host.clear_records();
    mgr.on_event("osd.show", json!({ "icon": "volume", "percent": 40 }));
    let close_timer = host.scheduled_timers()[0].1.clone();
    host.clear_records();
    mgr.on_event("osd.close", json!({}));
    assert!(mgr.render_overlay("runeshell.osd", &octx).is_none());
    assert_eq!(
        host.cancelled_timers(),
        vec![("runeshell.osd".to_owned(), close_timer)]
    );

    // Verify remaining Nerd Font icon mappings (including OsdModel.js aliases) and custom glyph
    for (icon, expected_glyph) in [
        ("mic", "󰍬"),
        ("mic-muted", "󰍭"),
        ("keyboard-brightness", "󰌌"),
        ("touchpad", "󰟸"),
        ("audio-output", "󰓃"),
        ("download", "󰇚"),
        ("sign-out", "󰍃"),
        ("leave", "󰍃"),
        ("media-source", "󰝚"),
        ("player-source", "󰝚"),
    ] {
        mgr.on_ipc("osd", "show", vec![json!({ "icon": icon })])
            .expect("osd show icon");
        let s = ipc_state(&mut mgr, "osd");
        assert_eq!(s["glyph"], expected_glyph, "icon mapping for {icon}");
    }

    // Strict JSON unicode escape & lone surrogate handling in OSD string payloads
    mgr.on_ipc(
        "osd",
        "show",
        vec![json!(r#"{"icon":"volume","label":"\ud83d\ude00 \udc00"}"#)],
    )
    .expect("osd show surrogate json");
    assert_eq!(ipc_state(&mut mgr, "osd")["label"], "😀 \u{FFFD}");

    mgr.on_ipc(
        "osd",
        "show",
        vec![json!({ "glyph": "★", "title": "Custom" })],
    )
    .expect("osd show custom glyph");
    let custom_st = ipc_state(&mut mgr, "osd");
    assert_eq!(custom_st["glyph"], "★");
    assert_eq!(custom_st["label"], "Custom");
    mgr.on_ipc("osd", "close", vec![]).expect("osd ipc close");
    assert!(mgr.render_overlay("runeshell.osd", &octx).is_none());
}
