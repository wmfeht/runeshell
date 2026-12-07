use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use runeshell_luau::{
    Capability, ExtensionKind, ExtensionManager, ExtensionManifest, ExtensionStatus, HostBridge,
    HostError, HostResult, ManifestSource, MonitorCtx, PanelCtx, ProcessRunOutput,
    ProcessRunRequest, ProcessSpawnRequest, TimerSpec, UiCommand, ViewNode, XdgPaths,
};
use serde_json::{Value, json};
use tempfile::TempDir;

const EXT_ID: &str = "runeshell.agents";

// ============================================================================
// Mock HostBridge backed by a real TempDir for offline deterministic testing
// ============================================================================

#[derive(Default)]
struct MockState {
    configs: HashMap<String, Value>,
    ui_commands: Vec<(String, UiCommand)>,
    ipc_registered: Vec<(String, String)>,
    timers_scheduled: Vec<(String, String, TimerSpec)>,
    timers_cancelled: Vec<String>,
    fs_watches: Vec<(String, String, String)>,
    process_runs: Vec<ProcessRunRequest>,
    process_spawns: Vec<ProcessSpawnRequest>,
    next_timer_id: u64,
    next_watch_id: u64,
    simulate_find_missing: bool,
}

struct MockAgentsHost {
    state: Mutex<MockState>,
    state_root: PathBuf,
    home_root: PathBuf,
}

impl MockAgentsHost {
    fn new(temp_dir: &TempDir) -> Arc<Self> {
        let home_root = temp_dir.path().to_path_buf();
        let state_root = home_root.join(".local/state");
        fs::create_dir_all(state_root.join("omarchy/agents/usage"))
            .expect("create usage fixture dir");
        fs::create_dir_all(state_root.join("omarchy/agent-local"))
            .expect("create agent-local fixture dir");
        Arc::new(Self {
            state: Mutex::new(MockState::default()),
            state_root,
            home_root,
        })
    }

    fn usage_dir(&self) -> PathBuf {
        self.state_root.join("omarchy/agents/usage")
    }

    fn order_path(&self) -> PathBuf {
        self.state_root.join("omarchy/agents/order.json")
    }

    fn local_dir(&self) -> PathBuf {
        self.state_root.join("omarchy/agent-local")
    }

    fn write_usage_file(&self, filename: &str, content: &str) {
        let path = self.usage_dir().join(filename);
        fs::write(path, content).expect("write usage fixture");
    }

    fn write_order_file(&self, content: &str) {
        fs::write(self.order_path(), content).expect("write order fixture");
    }

    fn write_local_file(&self, filename: &str, content: &str) {
        let path = self.local_dir().join(filename);
        fs::write(path, content).expect("write agent-local fixture");
    }

    fn set_config(&self, cfg: Value) {
        let mut s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.configs.insert(EXT_ID.to_owned(), cfg);
    }

    fn set_find_missing(&self, missing: bool) {
        let mut s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.simulate_find_missing = missing;
    }

    fn ui_commands(&self) -> Vec<UiCommand> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .ui_commands
            .iter()
            .map(|(_, cmd)| cmd.clone())
            .collect()
    }

    fn clear_ui_commands(&self) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .ui_commands
            .clear();
    }

    fn process_spawns(&self) -> Vec<ProcessSpawnRequest> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .process_spawns
            .clone()
    }

    fn clear_process_spawns(&self) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .process_spawns
            .clear();
    }

    fn timers_scheduled(&self) -> Vec<(String, TimerSpec)> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .timers_scheduled
            .iter()
            .map(|(_, id, spec)| (id.clone(), spec.clone()))
            .collect()
    }

    fn timers_cancelled(&self) -> Vec<String> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .timers_cancelled
            .clone()
    }

    fn fs_watches(&self) -> Vec<(String, String)> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .fs_watches
            .iter()
            .map(|(_, path, topic)| (path.clone(), topic.clone()))
            .collect()
    }

    fn ipc_registered(&self) -> Vec<String> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .ipc_registered
            .iter()
            .map(|(_, target)| target.clone())
            .collect()
    }
}

impl HostBridge for MockAgentsHost {
    fn config_get(&self, ext_id: &str) -> HostResult<Value> {
        let s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(s.configs.get(ext_id).cloned().unwrap_or_else(|| json!({})))
    }

    fn config_update_self(&self, ext_id: &str, patch: Value) -> HostResult<Value> {
        let mut s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = s
            .configs
            .entry(ext_id.to_owned())
            .or_insert_with(|| json!({}));
        if let (Some(dst), Some(src)) = (entry.as_object_mut(), patch.as_object()) {
            for (k, v) in src {
                dst.insert(k.clone(), v.clone());
            }
        }
        Ok(entry.clone())
    }

    fn ui_command(&self, ext_id: &str, command: UiCommand) -> HostResult<Value> {
        let mut s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.ui_commands.push((ext_id.to_owned(), command));
        Ok(json!({ "ok": true }))
    }

    fn ipc_register(&self, ext_id: &str, target: &str) -> HostResult<()> {
        let mut s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.ipc_registered
            .push((ext_id.to_owned(), target.to_owned()));
        Ok(())
    }

    fn timer_schedule(&self, ext_id: &str, spec: TimerSpec) -> HostResult<String> {
        let mut s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.next_timer_id += 1;
        let id = format!("timer-{}", s.next_timer_id);
        s.timers_scheduled
            .push((ext_id.to_owned(), id.clone(), spec));
        Ok(id)
    }

    fn timer_cancel(&self, _ext_id: &str, timer_id: &str) -> HostResult<bool> {
        let mut s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.timers_cancelled.push(timer_id.to_owned());
        Ok(true)
    }

    fn fs_read(&self, _ext_id: &str, path: &str) -> HostResult<String> {
        fs::read_to_string(path).map_err(|e| HostError::OperationFailed(format!("{path}: {e}")))
    }

    fn fs_write_atomic(&self, _ext_id: &str, path: &str, data: &[u8]) -> HostResult<()> {
        let target = Path::new(path);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| HostError::OperationFailed(format!("{path}: {e}")))?;
        }
        let tmp = target.with_extension("tmp");
        fs::write(&tmp, data).map_err(|e| HostError::OperationFailed(format!("{path}: {e}")))?;
        fs::rename(&tmp, target).map_err(|e| HostError::OperationFailed(format!("{path}: {e}")))?;
        Ok(())
    }

    fn fs_exists(&self, _ext_id: &str, path: &str) -> HostResult<bool> {
        Ok(Path::new(path).exists())
    }

    fn fs_watch(&self, ext_id: &str, path: &str, topic: &str) -> HostResult<String> {
        let mut s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.next_watch_id += 1;
        let id = format!("watch-{}", s.next_watch_id);
        s.fs_watches
            .push((ext_id.to_owned(), path.to_owned(), topic.to_owned()));
        Ok(id)
    }

    fn xdg_paths(&self) -> HostResult<XdgPaths> {
        Ok(XdgPaths {
            home: self.home_root.to_string_lossy().into_owned(),
            config_home: self
                .home_root
                .join(".config")
                .to_string_lossy()
                .into_owned(),
            state_home: self.state_root.to_string_lossy().into_owned(),
            cache_home: self.home_root.join(".cache").to_string_lossy().into_owned(),
            data_home: self
                .home_root
                .join(".local/share")
                .to_string_lossy()
                .into_owned(),
            runtime_dir: Some("/run/user/1000".to_owned()),
        })
    }

    fn process_run(
        &self,
        _ext_id: &str,
        request: ProcessRunRequest,
    ) -> HostResult<ProcessRunOutput> {
        let simulate_missing = {
            let mut s = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            s.process_runs.push(request.clone());
            s.simulate_find_missing
        };

        // Emulate `find <dir> -maxdepth 1 -name *.json -printf %f\n` completely offline
        if request.program == "find" {
            if simulate_missing {
                return Ok(ProcessRunOutput {
                    exit_code: 127,
                    stdout: String::new(),
                    stderr: "find unavailable in offline mock".to_owned(),
                    timed_out: false,
                });
            }
            if let Some(dir) = request.args.first() {
                let mut names = Vec::new();
                if let Ok(entries) = fs::read_dir(dir) {
                    for entry in entries.flatten() {
                        let name = entry.file_name().to_string_lossy().into_owned();
                        if name.ends_with(".json") {
                            names.push(name);
                        }
                    }
                }
                names.sort();
                return Ok(ProcessRunOutput {
                    exit_code: 0,
                    stdout: names.join("\n"),
                    stderr: String::new(),
                    timed_out: false,
                });
            }
        }

        Ok(ProcessRunOutput {
            exit_code: 0,
            stdout: String::new(),
            stderr: String::new(),
            timed_out: false,
        })
    }

    fn process_spawn(&self, _ext_id: &str, request: ProcessSpawnRequest) -> HostResult<u32> {
        let mut s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.process_spawns.push(request);
        Ok(4242)
    }
}

// ============================================================================
// Fixture & ViewNode Traversal Helpers
// ============================================================================

fn extension_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../extensions")
        .join(EXT_ID)
}

fn load_agents_extension(host: Arc<MockAgentsHost>) -> ExtensionManager {
    let mut mgr = ExtensionManager::new(host);
    let dir = extension_dir();
    mgr.load_extension_dir(&dir, ManifestSource::Bundled)
        .expect("load runeshell.agents extension");
    let status = mgr
        .extension_status(EXT_ID)
        .expect("runeshell.agents status");
    assert_eq!(
        *status,
        ExtensionStatus::Active,
        "extension failed to load: {status:?}"
    );
    mgr
}

/// Formats `now + offset_secs` as an RFC 3339 UTC timestamp (`YYYY-MM-DDTHH:MM:SS+00:00`)
/// using Howard Hinnant's civil-from-days algorithm so reset countdown tests are deterministic.
fn iso_utc_from_now(offset_secs: i64) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock after epoch")
        .as_secs() as i64;
    let ts = now + offset_secs;
    let days = ts.div_euclid(86_400);
    let secs_of_day = ts.rem_euclid(86_400);
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}+00:00")
}

fn collect_texts(node: &ViewNode, out: &mut Vec<String>) {
    match node {
        ViewNode::Text { text, .. } => out.push(text.clone()),
        ViewNode::Button { label, .. } => out.push(label.clone()),
        ViewNode::PanelHero {
            title,
            subtitle,
            trailing,
            ..
        } => {
            out.push(title.clone());
            if let Some(sub) = subtitle {
                out.push(sub.clone());
            }
            if let Some(tr) = trailing {
                collect_texts(tr, out);
            }
        }
        ViewNode::SectionHeader {
            title, trailing, ..
        } => {
            out.push(title.clone());
            if let Some(tr) = trailing {
                collect_texts(tr, out);
            }
        }
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Box { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. } => {
            for c in children {
                collect_texts(c, out);
            }
        }
        _ => {}
    }
}

fn collect_keys(node: &ViewNode, out: &mut Vec<String>) {
    if let Some(k) = node_key(node) {
        out.push(k.to_owned());
    }
    match node {
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Box { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. } => {
            for c in children {
                collect_keys(c, out);
            }
        }
        ViewNode::PanelHero { trailing, .. } | ViewNode::SectionHeader { trailing, .. } => {
            if let Some(tr) = trailing {
                collect_keys(tr, out);
            }
        }
        _ => {}
    }
}

fn node_key(node: &ViewNode) -> Option<&str> {
    match node {
        ViewNode::Row { props, .. }
        | ViewNode::Col { props, .. }
        | ViewNode::Stack { props, .. }
        | ViewNode::Box { props, .. }
        | ViewNode::Scroll { props, .. }
        | ViewNode::Grid { props, .. }
        | ViewNode::Text { props, .. }
        | ViewNode::Icon { props, .. }
        | ViewNode::Dot { props, .. }
        | ViewNode::Button { props, .. }
        | ViewNode::Progress { props, .. }
        | ViewNode::PanelHero { props, .. }
        | ViewNode::SectionHeader { props, .. } => props.events.key.as_deref(),
        _ => None,
    }
}

fn find_by_key<'a>(node: &'a ViewNode, target: &str) -> Option<&'a ViewNode> {
    if node_key(node) == Some(target) {
        return Some(node);
    }
    match node {
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Box { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. } => {
            for c in children {
                if let Some(found) = find_by_key(c, target) {
                    return Some(found);
                }
            }
        }
        ViewNode::PanelHero { trailing, .. } | ViewNode::SectionHeader { trailing, .. } => {
            if let Some(tr) = trailing {
                return find_by_key(tr, target);
            }
        }
        _ => {}
    }
    None
}

fn claude_fixture(session_pct: f64, weekly_pct: f64, resets_at: &str) -> String {
    json!({
        "schemaVersion": 1,
        "id": "claude",
        "name": "Claude",
        "ready": true,
        "tierLabel": "Pro",
        "accountName": "wmfeht@proton.me",
        "usageStatusText": "",
        "authHelpText": "",
        "limits": [
            { "label": "Session (5-hour)", "percent": session_pct, "resetsAt": resets_at },
            { "label": "Weekly (7-day)", "percent": weekly_pct, "resetsAt": "" }
        ],
        "limitsStale": false,
        "limitsFetchedAt": 1796604557185i64,
        "totalPrompts": 2914,
        "totalSessions": 734,
        "activeDays": 28,
        "accounts": [
            { "id": "acc-1", "email": "wmfeht@proton.me", "plan": "Pro", "active": true, "primary": true },
            { "id": "acc-2", "email": "work@example.com", "plan": "Max", "active": false, "primary": false }
        ]
    })
    .to_string()
}

fn agy_fixture(session_pct: f64, resets_at: &str) -> String {
    json!({
        "schemaVersion": 1,
        "id": "agy",
        "name": "Gemini",
        "ready": true,
        "tierLabel": "",
        "accountName": "wmfeht@gmail.com",
        "usageStatusText": "",
        "authHelpText": "",
        "limits": [
            { "label": "Session (5-hour)", "title": "Session", "percent": session_pct, "resetsAt": resets_at }
        ],
        "limitsStale": false,
        "todayPrompts": 69,
        "todaySessions": 17,
        "totalPrompts": 590,
        "totalSessions": 127,
        "activeDays": 18
    })
    .to_string()
}

fn codex_auth_error_fixture() -> String {
    json!({
        "schemaVersion": 1,
        "id": "codex",
        "name": "Codex",
        "ready": true,
        "tierLabel": "",
        "usageStatusText": "Waiting for auth",
        "authHelpText": "Run `codex login` to authenticate.",
        "limits": [],
        "limitsStale": true,
        "totalPrompts": 22,
        "totalSessions": 15,
        "activeDays": 4
    })
    .to_string()
}

fn deepseek_empty_stub_fixture() -> String {
    json!({
        "schemaVersion": 1,
        "id": "deepseek",
        "name": "DeepSeek",
        "ready": false,
        "tierLabel": "",
        "usageStatusText": "",
        "authHelpText": "",
        "limits": [],
        "todayPrompts": 0,
        "todaySessions": 0,
        "totalPrompts": 0,
        "totalSessions": 0,
        "activeDays": 0
    })
    .to_string()
}

// ============================================================================
// Tests
// ============================================================================

#[test]
fn manifest_validates_and_declares_expected_metadata() {
    let manifest_path = extension_dir().join("manifest.toml");
    let manifest = ExtensionManifest::from_file(&manifest_path).expect("parse manifest.toml");

    assert_eq!(manifest.id, EXT_ID);
    assert!(manifest.has_kind(ExtensionKind::BarWidget));
    assert!(manifest.has_kind(ExtensionKind::Panel));
    for cap in [
        Capability::Fs,
        Capability::Process,
        Capability::Ui,
        Capability::Ipc,
        Capability::Timer,
    ] {
        assert!(
            manifest.has_capability(cap),
            "manifest missing required capability: {cap}"
        );
    }
    assert_eq!(manifest.defaults.get("hero_rotate_secs"), Some(&json!(60)));
    assert!(
        manifest
            .defaults
            .get("providers")
            .and_then(Value::as_object)
            .is_some_and(|p| p.contains_key("claude") && p.contains_key("local")),
        "defaults.providers must mirror omarchy.agents providers map"
    );
}

#[test]
fn provider_loading_filters_disabled_malformed_and_honors_order() {
    let tmp = TempDir::new().expect("tempdir");
    let host = MockAgentsHost::new(&tmp);

    let reset_2h = iso_utc_from_now(2 * 3600 + 14 * 60 + 30);
    host.write_usage_file("claude.json", &claude_fixture(0.21, 0.45, &reset_2h));
    host.write_usage_file("agy.json", &agy_fixture(0.18, &reset_2h));
    host.write_usage_file("codex.json", &codex_auth_error_fixture());
    host.write_usage_file("deepseek.json", &deepseek_empty_stub_fixture());
    host.write_usage_file("corrupt.json", "{not valid json!!!");
    host.write_usage_file(".partial.json", &agy_fixture(0.99, &reset_2h));
    host.write_order_file(r#"["agy","claude","codex"]"#);

    // Disable codex via config (matches shell.json providers.<id>.enabled = false)
    host.set_config(json!({
        "providers": {
            "codex": { "enabled": false }
        }
    }));

    let mut mgr = load_agents_extension(Arc::clone(&host));

    // Watches registered for usage dir, order.json, and agent-local dir
    let watches = host.fs_watches();
    assert!(
        watches
            .iter()
            .any(|(p, t)| p.ends_with("/omarchy/agents/usage") && t == "agents.usage_changed"),
        "expected fs watch on usage dir, got {watches:?}"
    );
    assert!(
        watches
            .iter()
            .any(|(p, t)| p.ends_with("/omarchy/agents/order.json") && t == "agents.order_changed"),
        "expected fs watch on order.json, got {watches:?}"
    );
    assert!(
        watches
            .iter()
            .any(|(p, t)| p.ends_with("/omarchy/agent-local") && t == "agents.local_changed"),
        "expected fs watch on agent-local dir, got {watches:?}"
    );
    assert!(host.ipc_registered().contains(&EXT_ID.to_owned()));

    let panel = mgr
        .render_panel(EXT_ID, &PanelCtx::default())
        .expect("panel ViewNode");
    let mut keys = Vec::new();
    collect_keys(&panel, &mut keys);
    let card_keys: Vec<String> = keys
        .into_iter()
        .filter(|k| k.starts_with("provider_card_"))
        .collect();

    assert_eq!(
        card_keys,
        vec!["provider_card_agy", "provider_card_claude"],
        "expected order.json order with codex disabled, deepseek empty, corrupt/hidden ignored"
    );

    // Also verify offline fallback probing works when `find` is unavailable
    host.set_find_missing(true);
    mgr.on_event("agents.usage_changed", json!({}));
    let status = mgr.on_ipc(EXT_ID, "status", vec![]).expect("ipc status");
    assert_eq!(status["providers"], json!(["agy", "claude"]));
}

#[test]
fn reorder_provider_updates_panel_and_persists_order_json() {
    let tmp = TempDir::new().expect("tempdir");
    let host = MockAgentsHost::new(&tmp);

    let reset = iso_utc_from_now(3600);
    host.write_usage_file("agy.json", &agy_fixture(0.18, &reset));
    host.write_usage_file("claude.json", &claude_fixture(0.25, 0.40, &reset));
    host.write_usage_file("codex.json", &codex_auth_error_fixture());
    host.write_order_file(r#"["agy","claude","codex"]"#);

    let mut mgr = load_agents_extension(Arc::clone(&host));

    // Move claude up (-1) -> ["claude", "agy", "codex"]
    mgr.on_action(
        EXT_ID,
        "move_provider",
        json!({ "id": "claude", "delta": -1 }),
    )
    .expect("move_provider up");

    let persisted = fs::read_to_string(host.order_path()).expect("read persisted order.json");
    let parsed: Value = serde_json::from_str(&persisted).expect("valid order.json");
    assert_eq!(parsed, json!(["claude", "agy", "codex"]));

    // Move claude down (+1) twice -> ["agy", "codex", "claude"]
    mgr.on_action(
        EXT_ID,
        "move_provider",
        json!({ "id": "claude", "delta": 1 }),
    )
    .expect("move_provider down 1");
    mgr.on_action(
        EXT_ID,
        "move_provider",
        json!({ "id": "claude", "delta": 1 }),
    )
    .expect("move_provider down 2");

    let persisted = fs::read_to_string(host.order_path()).expect("read persisted order.json");
    let parsed: Value = serde_json::from_str(&persisted).expect("valid order.json");
    assert_eq!(parsed, json!(["agy", "codex", "claude"]));

    let status = mgr.on_ipc(EXT_ID, "status", vec![]).expect("ipc status");
    assert_eq!(status["providers"], json!(["agy", "codex", "claude"]));
}

#[test]
fn bar_widget_renders_empty_normal_warning_critical_and_error_states() {
    let tmp = TempDir::new().expect("tempdir");
    let host = MockAgentsHost::new(&tmp);
    let mut mgr = load_agents_extension(Arc::clone(&host));

    // 1. Empty state returns None
    let empty_bar = mgr.render_bar(EXT_ID, &MonitorCtx::default());
    assert!(
        empty_bar.is_none(),
        "bar widget should hide cleanly when no providers or local models exist"
    );

    // 2. Normal state (21% utilization, resets in 2h 14m)
    let reset_2h14m = iso_utc_from_now(2 * 3600 + 14 * 60 + 30);
    host.write_usage_file("claude.json", &claude_fixture(0.21, 0.15, &reset_2h14m));
    mgr.on_event("agents.usage_changed", json!({}));

    let bar = mgr
        .render_bar(EXT_ID, &MonitorCtx::default())
        .expect("bar ViewNode");
    let dot = find_by_key(&bar, "agents_bar_dot").expect("bar status dot");
    match dot {
        ViewNode::Dot { fill, .. } => assert_eq!(fill.as_deref(), Some("success")),
        other => panic!("expected Dot, got {other:?}"),
    }
    let pct_node = find_by_key(&bar, "agents_bar_pct").expect("bar pct text");
    match pct_node {
        ViewNode::Text { text, .. } => assert_eq!(text, "21%"),
        other => panic!("expected Text, got {other:?}"),
    }
    if let ViewNode::Row { props, .. } = &bar {
        let tooltip = props.events.tooltip.as_deref().unwrap_or("");
        assert!(
            tooltip.contains("Claude"),
            "tooltip missing provider: {tooltip}"
        );
        assert!(
            tooltip.contains("21%"),
            "tooltip missing percentage: {tooltip}"
        );
        assert!(
            tooltip.contains("2h 14m"),
            "tooltip missing reset countdown: {tooltip}"
        );
    } else {
        panic!("expected Row root in horizontal bar");
    }

    // 3. Warning state (>= 75%)
    host.write_usage_file("claude.json", &claude_fixture(0.78, 0.40, &reset_2h14m));
    mgr.on_event("agents.usage_changed", json!({}));
    let bar = mgr
        .render_bar(EXT_ID, &MonitorCtx::default())
        .expect("bar ViewNode");
    match find_by_key(&bar, "agents_bar_dot").expect("warning dot") {
        ViewNode::Dot { fill, .. } => assert_eq!(fill.as_deref(), Some("warning")),
        other => panic!("expected Dot, got {other:?}"),
    }

    // 4. Critical state (>= 90%)
    host.write_usage_file("claude.json", &claude_fixture(0.94, 0.40, &reset_2h14m));
    mgr.on_event("agents.usage_changed", json!({}));
    let bar = mgr
        .render_bar(EXT_ID, &MonitorCtx::default())
        .expect("bar ViewNode");
    match find_by_key(&bar, "agents_bar_dot").expect("critical dot") {
        ViewNode::Dot { fill, .. } => assert_eq!(fill.as_deref(), Some("urgent")),
        other => panic!("expected Dot, got {other:?}"),
    }

    // 5. Auth error state
    fs::remove_file(host.usage_dir().join("claude.json")).expect("remove claude");
    host.write_usage_file("codex.json", &codex_auth_error_fixture());
    mgr.on_event("agents.usage_changed", json!({}));
    let bar = mgr
        .render_bar(EXT_ID, &MonitorCtx::default())
        .expect("bar ViewNode");
    match find_by_key(&bar, "agents_bar_dot").expect("error dot") {
        ViewNode::Dot { fill, .. } => assert_eq!(fill.as_deref(), Some("error")),
        other => panic!("expected Dot, got {other:?}"),
    }

    // 6. Middle-click / refresh invokes omarchy-agent-usage-update detached
    host.clear_process_spawns();
    mgr.on_action(EXT_ID, "refresh", json!({}))
        .expect("refresh action");
    let spawns = host.process_spawns();
    assert!(
        spawns
            .iter()
            .any(|p| p.program == "omarchy-agent-usage-update" && p.detached),
        "expected detached omarchy-agent-usage-update spawn, got {spawns:?}"
    );
}

#[test]
fn panel_renders_limits_countdowns_auth_callout_and_account_actions() {
    let tmp = TempDir::new().expect("tempdir");
    let host = MockAgentsHost::new(&tmp);

    let reset_2h14m = iso_utc_from_now(2 * 3600 + 14 * 60 + 30);
    host.write_usage_file("claude.json", &claude_fixture(0.35, 0.82, &reset_2h14m));
    host.write_usage_file("codex.json", &codex_auth_error_fixture());
    host.write_order_file(r#"["claude","codex"]"#);

    let mut mgr = load_agents_extension(Arc::clone(&host));

    let panel = mgr
        .render_panel(EXT_ID, &PanelCtx::default())
        .expect("panel ViewNode");

    let mut texts = Vec::new();
    collect_texts(&panel, &mut texts);
    assert!(
        texts.iter().any(|t| t == "AI Agents"),
        "missing header title"
    );
    assert!(texts.iter().any(|t| t == "Claude"), "missing Claude card");
    assert!(
        texts.iter().any(|t| t == "wmfeht@proton.me"),
        "missing active account badge"
    );
    assert!(
        texts.iter().any(|t| t.contains("2h 14m")),
        "missing reset countdown in panel: {texts:?}"
    );
    assert!(
        texts.iter().any(|t| t == "Waiting for auth"),
        "missing auth error callout"
    );

    // Check progress bar fraction and warning color for 82% weekly window
    match find_by_key(&panel, "limit_bar_claude_2").expect("weekly progress bar") {
        ViewNode::Progress {
            fraction, color, ..
        } => {
            assert!(
                (fraction - 0.82).abs() < 0.01,
                "unexpected fraction {fraction}"
            );
            assert_eq!(color.as_deref(), Some("warning"));
        }
        other => panic!("expected Progress node, got {other:?}"),
    }

    // Expand Claude card and verify account switcher + action buttons appear
    mgr.on_action(EXT_ID, "toggle_expand", json!({ "id": "claude" }))
        .expect("toggle_expand");
    let expanded_panel = mgr
        .render_panel(EXT_ID, &PanelCtx::default())
        .expect("panel ViewNode");
    assert!(
        find_by_key(&expanded_panel, "provider_actions_claude").is_some(),
        "expanded provider actions missing"
    );
    assert!(
        find_by_key(&expanded_panel, "switch_acc_claude_acc-2").is_some(),
        "inactive account switch button missing"
    );

    // Invoke explicit-argv account & launch actions (zero shell interpolation)
    host.clear_process_spawns();
    mgr.on_action(
        EXT_ID,
        "account_use",
        json!({ "id": "claude", "account_id": "acc-2" }),
    )
    .expect("account_use");
    mgr.on_action(EXT_ID, "account_add", json!({ "id": "claude" }))
        .expect("account_add");
    mgr.on_action(
        EXT_ID,
        "account_remove",
        json!({ "id": "claude", "account_id": "acc-2" }),
    )
    .expect("account_remove");
    mgr.on_action(EXT_ID, "account_reauth", json!({ "id": "codex" }))
        .expect("account_reauth");
    mgr.on_action(EXT_ID, "launch_agent", json!({ "id": "claude" }))
        .expect("launch_agent");

    let spawns = host.process_spawns();
    assert_eq!(
        spawns.len(),
        5,
        "expected 5 explicit spawns, got {spawns:?}"
    );
    for sp in &spawns {
        assert_ne!(sp.program, "bash", "must not shell out to bash");
        assert_ne!(sp.program, "sh", "must not shell out to sh");
    }
    assert_eq!(spawns[0].program, "omarchy-agent-account-use");
    assert_eq!(spawns[0].args, vec!["claude", "acc-2"]);
    assert_eq!(spawns[1].program, "omarchy-agent-account-add");
    assert_eq!(spawns[1].args, vec!["claude"]);
    assert_eq!(spawns[2].program, "omarchy-agent-account-remove");
    assert_eq!(spawns[2].args, vec!["--yes", "--agent", "claude", "acc-2"]);
    assert_eq!(spawns[3].program, "omarchy-agent-account-add");
    assert_eq!(spawns[3].args, vec!["--reauth", ":primary", "codex"]);
    assert_eq!(spawns[4].program, "omarchy-agent");
    assert_eq!(spawns[4].args, vec!["--agent", "claude"]);
}

#[test]
fn local_models_render_and_serialize_start_stop_use_actions() {
    let tmp = TempDir::new().expect("tempdir");
    let host = MockAgentsHost::new(&tmp);

    host.write_local_file(
        "status.json",
        &json!({
            "models": {
                "inkling-2-mini-llamacpp-cuda": {
                    "recipe": "inkling-2-mini-llamacpp-cuda",
                    "kind": "text",
                    "name": "Inkling 2 Mini",
                    "vendor": "thinkingmachines",
                    "unit": "inactive",
                    "sub_state": "dead",
                    "error": "",
                    "fits": true,
                    "shared": false,
                    "port": 11435,
                    "endpoint": "http://127.0.0.1:11435/v1"
                }
            },
            "last": "inkling-2-mini-llamacpp-cuda",
            "ram_total_gib": 62.4,
            "vram_total_gib": 31.8,
            "vram_free_gib": 26.1
        })
        .to_string(),
    );
    host.write_local_file(
        "list.json",
        &json!([
            {
                "id": "qwen3-coder-llamacpp-cuda",
                "kind": "text",
                "name": "Qwen3 Coder",
                "vendor": "qwen",
                "installed": false,
                "available": true,
                "best": true,
                "active": false,
                "memory_gib": 18
            },
            {
                "id": "glm-4-llamacpp-cuda",
                "kind": "text",
                "name": "GLM-4 Local",
                "vendor": "zai",
                "installed": false,
                "available": true,
                "best": false,
                "active": false,
                "memory_gib": 12
            }
        ])
        .to_string(),
    );
    host.write_local_file(
        "network.json",
        &json!({
            "schema": 1,
            "tailnet": false,
            "can_share": false,
            "self": "",
            "hosts": {},
            "models": {}
        })
        .to_string(),
    );

    let mut mgr = load_agents_extension(Arc::clone(&host));

    // Panel shows Local Models section with Inkling 2 Mini stopped + catalog recipes
    let panel = mgr
        .render_panel(EXT_ID, &PanelCtx::default())
        .expect("panel ViewNode");
    assert!(
        find_by_key(&panel, "local_models_section").is_some(),
        "Local Models section missing"
    );
    let mut texts = Vec::new();
    collect_texts(&panel, &mut texts);
    assert!(texts.iter().any(|t| t == "Local Models"));
    assert!(texts.iter().any(|t| t == "Inkling 2 Mini"));
    assert!(texts.iter().any(|t| t == "Stopped"));

    // Duplicate `local_start` clicks are serialized (only 1 spawn until status.json settles)
    host.clear_process_spawns();
    mgr.on_action(
        EXT_ID,
        "local_start",
        json!({ "recipe": "inkling-2-mini-llamacpp-cuda" }),
    )
    .expect("local_start 1");
    mgr.on_action(
        EXT_ID,
        "local_start",
        json!({ "recipe": "inkling-2-mini-llamacpp-cuda" }),
    )
    .expect("local_start 2");
    let spawns = host.process_spawns();
    assert_eq!(
        spawns.len(),
        1,
        "duplicate local_start must not spawn twice"
    );
    assert_eq!(spawns[0].program, "omarchy-models");
    assert_eq!(
        spawns[0].args,
        vec!["start", "inkling-2-mini-llamacpp-cuda"]
    );

    // Serialized `local_use` queue: duplicate click ignored, second recipe queued
    host.clear_process_spawns();
    mgr.on_action(
        EXT_ID,
        "local_use",
        json!({ "recipe": "qwen3-coder-llamacpp-cuda" }),
    )
    .expect("local_use qwen 1");
    mgr.on_action(
        EXT_ID,
        "local_use",
        json!({ "recipe": "qwen3-coder-llamacpp-cuda" }),
    )
    .expect("local_use qwen duplicate");
    mgr.on_action(
        EXT_ID,
        "local_use",
        json!({ "recipe": "glm-4-llamacpp-cuda" }),
    )
    .expect("local_use glm queued");

    let spawns = host.process_spawns();
    assert_eq!(
        spawns.len(),
        1,
        "only first setup should spawn while in flight; got {spawns:?}"
    );
    assert_eq!(spawns[0].program, "omarchy-models");
    assert_eq!(
        spawns[0].args,
        vec!["use", "--detach", "qwen3-coder-llamacpp-cuda"]
    );

    // Simulate status.json updating once qwen3-coder appears active
    host.clear_process_spawns();
    host.write_local_file(
        "status.json",
        &json!({
            "models": {
                "inkling-2-mini-llamacpp-cuda": {
                    "recipe": "inkling-2-mini-llamacpp-cuda",
                    "kind": "text",
                    "name": "Inkling 2 Mini",
                    "vendor": "thinkingmachines",
                    "unit": "active",
                    "sub_state": "running",
                    "error": "",
                    "fits": true,
                    "shared": false
                },
                "qwen3-coder-llamacpp-cuda": {
                    "recipe": "qwen3-coder-llamacpp-cuda",
                    "kind": "text",
                    "name": "Qwen3 Coder",
                    "vendor": "qwen",
                    "unit": "active",
                    "sub_state": "running",
                    "error": "",
                    "fits": true,
                    "shared": false
                }
            },
            "last": "qwen3-coder-llamacpp-cuda"
        })
        .to_string(),
    );
    mgr.on_event("agents.local_changed", json!({}));

    let spawns = host.process_spawns();
    assert!(
        spawns
            .iter()
            .any(|p| p.program == "omarchy-models-launchers"),
        "expected omarchy-models-launchers when launchable models changed: {spawns:?}"
    );
    assert!(
        spawns.iter().any(|p| p.program == "omarchy-models"
            && p.args == vec!["use", "--detach", "glm-4-llamacpp-cuda"]),
        "expected queued glm-4 setup to dispatch after first setup landed: {spawns:?}"
    );

    // Stop action is also serialized
    host.clear_process_spawns();
    mgr.on_action(
        EXT_ID,
        "local_stop",
        json!({ "recipe": "inkling-2-mini-llamacpp-cuda" }),
    )
    .expect("local_stop 1");
    mgr.on_action(
        EXT_ID,
        "local_stop",
        json!({ "recipe": "inkling-2-mini-llamacpp-cuda" }),
    )
    .expect("local_stop 2");
    let spawns = host.process_spawns();
    assert_eq!(spawns.len(), 1);
    assert_eq!(spawns[0].program, "omarchy-models");
    assert_eq!(spawns[0].args, vec!["stop", "inkling-2-mini-llamacpp-cuda"]);
}

#[test]
fn ipc_open_close_toggle_refresh_and_show_agent() {
    let tmp = TempDir::new().expect("tempdir");
    let host = MockAgentsHost::new(&tmp);

    let reset = iso_utc_from_now(3600);
    host.write_usage_file("claude.json", &claude_fixture(0.30, 0.50, &reset));
    host.write_usage_file("agy.json", &agy_fixture(0.15, &reset));
    host.set_config(json!({
        "providers": {
            "claude": { "enabled": false }
        }
    }));

    let mut mgr = load_agents_extension(Arc::clone(&host));

    // Initially claude is disabled
    let st = mgr.on_ipc(EXT_ID, "status", vec![]).expect("status");
    assert_eq!(st["providers"], json!(["agy"]));

    // IPC open -> OpenPanel + countdown timer started
    host.clear_ui_commands();
    let res = mgr.on_ipc(EXT_ID, "open", vec![]).expect("ipc open");
    assert_eq!(res["open"], json!(true));
    assert!(host.ui_commands().iter().any(|c| matches!(
        c,
        UiCommand::OpenPanel { panel_id: Some(id), .. } if id == EXT_ID
    )));

    // IPC close -> ClosePanel + countdown timer cancelled
    host.clear_ui_commands();
    let res = mgr.on_ipc(EXT_ID, "close", vec![]).expect("ipc close");
    assert_eq!(res["open"], json!(false));
    assert!(host.ui_commands().iter().any(|c| matches!(
        c,
        UiCommand::ClosePanel { panel_id: Some(id) } if id == EXT_ID
    )));
    assert!(
        !host.timers_cancelled().is_empty(),
        "closing panel must cancel countdown timer"
    );

    // IPC toggle -> TogglePanel
    host.clear_ui_commands();
    let res = mgr.on_ipc(EXT_ID, "toggle", vec![]).expect("ipc toggle");
    assert_eq!(res["open"], json!(true));
    assert!(host.ui_commands().iter().any(|c| matches!(
        c,
        UiCommand::TogglePanel { panel_id: Some(id), .. } if id == EXT_ID
    )));

    // IPC refresh -> detached omarchy-agent-usage-update with --except claude
    host.clear_process_spawns();
    let res = mgr.on_ipc(EXT_ID, "refresh", vec![]).expect("ipc refresh");
    assert_eq!(res["refreshing"], json!(true));
    let spawns = host.process_spawns();
    assert!(
        spawns
            .iter()
            .any(|p| p.program == "omarchy-agent-usage-update"
                && p.args.contains(&"--force".to_owned())
                && p.args.contains(&"--except".to_owned())
                && p.args.contains(&"claude".to_owned()))
    );

    // IPC showAgent "claude" -> re-enables claude, expands & focuses it, opens panel
    host.clear_ui_commands();
    let res = mgr
        .on_ipc(EXT_ID, "showAgent", vec![json!("claude")])
        .expect("ipc showAgent");
    assert_eq!(res["ok"], json!(true));
    assert_eq!(res["provider"], json!("claude"));
    assert_eq!(res["focused"], json!("claude"));
    assert_eq!(res["expanded"], json!("claude"));
    assert!(host.ui_commands().iter().any(|c| matches!(
        c,
        UiCommand::OpenPanel { panel_id: Some(id), .. } if id == EXT_ID
    )));

    let panel = mgr
        .render_panel(EXT_ID, &PanelCtx::default())
        .expect("panel ViewNode");
    assert!(
        find_by_key(&panel, "provider_actions_claude").is_some(),
        "showAgent must expand target provider card"
    );

    // IPC showAgent "claude" "false" -> hides claude again
    let res = mgr
        .on_ipc(EXT_ID, "showAgent", vec![json!("claude"), json!("false")])
        .expect("ipc showAgent false");
    assert_eq!(res["shown"], json!(false));
    let st = mgr.on_ipc(EXT_ID, "status", vec![]).expect("status");
    assert_eq!(st["providers"], json!(["agy"]));
}

#[test]
fn zero_idle_polling_and_destroy_cancels_all_timers() {
    let tmp = TempDir::new().expect("tempdir");
    let host = MockAgentsHost::new(&tmp);

    let reset = iso_utc_from_now(3600);
    host.write_usage_file("claude.json", &claude_fixture(0.20, 0.30, &reset));

    let mut mgr = load_agents_extension(Arc::clone(&host));

    // With 1 provider and panel closed -> ZERO timers scheduled (zero idle CPU!)
    assert!(
        host.timers_scheduled().is_empty(),
        "single provider with closed panel must schedule zero timers, got {:?}",
        host.timers_scheduled()
    );

    // Add a 2nd provider -> ONLY 60s hero rotation timer is scheduled
    host.write_usage_file("agy.json", &agy_fixture(0.50, &reset));
    mgr.on_event("agents.usage_changed", json!({}));

    let timers = host.timers_scheduled();
    assert_eq!(timers.len(), 1, "expected only hero rotation timer");
    assert_eq!(
        timers[0].1,
        TimerSpec::EveryMs {
            interval_ms: 60_000,
            topic: "agents.hero_rotate".to_owned(),
        }
    );

    // Open panel -> 30s countdown tick timer starts
    mgr.on_ipc(EXT_ID, "open", vec![]).expect("open");
    let timers = host.timers_scheduled();
    assert_eq!(timers.len(), 2, "expected hero + countdown timers");
    assert_eq!(
        timers[1].1,
        TimerSpec::EveryMs {
            interval_ms: 30_000,
            topic: "agents.countdown_tick".to_owned(),
        }
    );

    let scheduled_ids: Vec<String> = timers.iter().map(|(id, _)| id.clone()).collect();

    // Reload triggers destroy() on the active instance -> EVERY active timer is cancelled cleanly
    mgr.reload_extension(EXT_ID)
        .expect("reload triggers destroy");
    let cancelled = host.timers_cancelled();
    for id in &scheduled_ids {
        assert!(
            cancelled.contains(id),
            "destroy() failed to cancel timer {id}; cancelled={cancelled:?}"
        );
    }
}

#[test]
fn hero_rotation_vertical_bar_and_config_changed_lifecycle() {
    let tmp = TempDir::new().expect("tempdir");
    let host = MockAgentsHost::new(&tmp);

    let reset_a = iso_utc_from_now(3 * 3600 + 25 * 60);
    let reset_b = iso_utc_from_now(45 * 60);
    host.write_usage_file("agy.json", &agy_fixture(0.1804, &reset_a));
    host.write_usage_file(
        "claude.json",
        &json!({
            "schemaVersion": 1,
            "id": "claude",
            "name": "Claude",
            "ready": true,
            "tierLabel": "Pro",
            "accountName": "wmfeht@proton.me",
            "usageStatusText": "Limits paused",
            "authHelpText": "Token lapsed \u{2014} showing last known limits.",
            "limits": [
                { "label": "Session (5-hour)", "percent": 0.0, "resetsAt": "" },
                { "label": "Weekly (7-day)", "percent": 0.21, "resetsAt": reset_b }
            ],
            "limitsStale": true,
            "totalPrompts": 100
        })
        .to_string(),
    );
    host.write_order_file(r#"["agy","claude"]"#);

    let mut mgr = load_agents_extension(Arc::clone(&host));

    // Default hero selects highest-severity provider (claude has auth/stale error)
    let st = mgr.on_ipc(EXT_ID, "status", vec![]).expect("status");
    assert_eq!(st["hero_id"], json!("claude"));

    // Hero rotation event cycles through visible providers
    mgr.on_event("agents.hero_rotate", json!({}));
    let st_rot1 = mgr.on_ipc(EXT_ID, "status", vec![]).expect("status rot1");
    mgr.on_event("agents.hero_rotate", json!({}));
    let st_rot2 = mgr.on_ipc(EXT_ID, "status", vec![]).expect("status rot2");
    assert_ne!(
        st_rot1["hero_id"], st_rot2["hero_id"],
        "hero rotation must cycle between providers"
    );

    // Vertical bar renders a compact Col with icon + dot
    let v_ctx = MonitorCtx {
        vertical: true,
        ..MonitorCtx::default()
    };
    let v_bar = mgr
        .render_bar(EXT_ID, &v_ctx)
        .expect("vertical bar ViewNode");
    assert!(matches!(v_bar, ViewNode::Col { .. }));
    assert!(find_by_key(&v_bar, "agents_bar_icon").is_some());
    assert!(find_by_key(&v_bar, "agents_bar_dot").is_some());

    // on_config_changed disabling hero rotation cancels hero timer & filters disabled provider
    mgr.on_config_changed(
        EXT_ID,
        json!({
            "hero_rotate_secs": 0,
            "providers": {
                "claude": { "enabled": false }
            }
        }),
    )
    .expect("on_config_changed");

    let st_after = mgr.on_ipc(EXT_ID, "status", vec![]).expect("status after");
    assert_eq!(st_after["providers"], json!(["agy"]));
    assert!(
        !host.timers_cancelled().is_empty(),
        "disabling hero rotation must cancel hero timer"
    );
}

#[test]
fn limit_scales_negative_skipping_and_expired_reset_window_zeroing() {
    let tmp = TempDir::new().expect("tempdir");
    let host = MockAgentsHost::new(&tmp);

    let future_reset = iso_utc_from_now(3600);
    let past_reset = iso_utc_from_now(-120);

    // Provider mixing fractional percent/fraction, 0..100 utilization (including small 0.5 / 1.0),
    // missing/negative limits (must be skipped), and an expired 95% window (must zero out).
    host.write_usage_file(
        "claude.json",
        &json!({
            "schemaVersion": 1,
            "id": "claude",
            "name": "Claude",
            "ready": true,
            "tierLabel": "Pro",
            "limits": [
                { "label": "Expired 5h", "percent": 0.95, "resetsAt": past_reset },
                { "label": "Missing", "resetsAt": future_reset },
                { "label": "Negative pct", "percent": -0.25, "resetsAt": future_reset },
                { "label": "Negative util", "utilization": -10, "resetsAt": future_reset },
                { "label": "Small util", "utilization": 1.0, "resetsAt": future_reset },
                { "label": "Fraction win", "fraction": 0.42, "resetsAt": future_reset }
            ],
            "totalPrompts": 10
        })
        .to_string(),
    );

    let mut mgr = load_agents_extension(Arc::clone(&host));

    // Expired 95% window zeroes out, missing/negative skipped, utilization=1.0 stays 1% (not 100%),
    // so max effective percent is 42% (normal/success, NOT critical/urgent!)
    let bar = mgr
        .render_bar(EXT_ID, &MonitorCtx::default())
        .expect("bar ViewNode");
    match find_by_key(&bar, "agents_bar_dot").expect("bar dot") {
        ViewNode::Dot { fill, .. } => assert_eq!(
            fill.as_deref(),
            Some("success"),
            "expired 95% limit must zero out and utilization=1.0 must stay 1%"
        ),
        other => panic!("expected Dot, got {other:?}"),
    }
    match find_by_key(&bar, "agents_bar_pct").expect("bar pct") {
        ViewNode::Text { text, .. } => assert_eq!(text, "42%"),
        other => panic!("expected Text, got {other:?}"),
    }

    let panel = mgr
        .render_panel(EXT_ID, &PanelCtx::default())
        .expect("panel ViewNode");

    // Only 3 valid limits remain: Expired 5h (1), Small util (2), Fraction win (3)
    assert!(find_by_key(&panel, "limit_bar_claude_1").is_some());
    assert!(find_by_key(&panel, "limit_bar_claude_2").is_some());
    assert!(find_by_key(&panel, "limit_bar_claude_3").is_some());
    assert!(
        find_by_key(&panel, "limit_bar_claude_4").is_none(),
        "nil and negative limits must be skipped instead of fabricating 0%"
    );

    // Limit 1 (expired 95%) must render with fraction 0.0
    match find_by_key(&panel, "limit_bar_claude_1").expect("expired bar") {
        ViewNode::Progress { fraction, .. } => {
            assert!(
                fraction.abs() < 0.001,
                "expired window should zero out to 0.0, got {fraction}"
            );
        }
        other => panic!("expected Progress, got {other:?}"),
    }
    // Limit 2 (utilization: 1.0 on 0..100 scale) must render with fraction 0.01 (NOT 1.0)
    match find_by_key(&panel, "limit_bar_claude_2").expect("small util bar") {
        ViewNode::Progress { fraction, .. } => {
            assert!(
                (fraction - 0.01).abs() < 0.001,
                "utilization=1.0 must map to 0.01 fraction, got {fraction}"
            );
        }
        other => panic!("expected Progress, got {other:?}"),
    }
}

#[test]
fn json_lone_surrogates_emit_replacement_char_safely() {
    let tmp = TempDir::new().expect("tempdir");
    let host = MockAgentsHost::new(&tmp);

    // Raw JSON with lone high surrogate (\uD800), lone low surrogate (\uDFFF),
    // and valid supplementary surrogate pair (\uD83D\uDE80 -> rocket emoji).
    host.write_usage_file(
        "claude.json",
        r#"{"id":"claude","name":"Hi \uD800 mid \uDFFF ok \uD83D\uDE80","ready":true,"tierLabel":"Pro","limits":[{"label":"Session","percent":0.10,"resetsAt":""}]}"#,
    );

    let mut mgr = load_agents_extension(Arc::clone(&host));
    let panel = mgr
        .render_panel(EXT_ID, &PanelCtx::default())
        .expect("panel ViewNode");
    let mut texts = Vec::new();
    collect_texts(&panel, &mut texts);

    let expected = "Hi \u{FFFD} mid \u{FFFD} ok \u{1F680}";
    assert!(
        texts.iter().any(|t| t == expected),
        "expected lone surrogates replaced with U+FFFD and valid pair decoded; texts={texts:?}"
    );
}

#[test]
fn argument_injection_and_path_traversal_rejected_everywhere() {
    let tmp = TempDir::new().expect("tempdir");
    let host = MockAgentsHost::new(&tmp);

    let reset = iso_utc_from_now(3600);
    host.write_usage_file("claude.json", &claude_fixture(0.20, 0.30, &reset));
    host.write_order_file(r#"["--evil","../escape","claude","bad;id"]"#);
    host.set_config(json!({
        "providers": {
            "--inject": { "enabled": false },
            "../passwd": { "enabled": false },
            "codex": { "enabled": false }
        }
    }));

    let mut mgr = load_agents_extension(Arc::clone(&host));
    host.clear_process_spawns();

    // IPC showAgent rejects leading `-`, traversal `..`, spaces, uppercase, shell metachars
    for bad in ["-evil", "--force", "../etc", "a/b", "claude;id", "BAD", ""] {
        let res = mgr
            .on_ipc(EXT_ID, "showAgent", vec![json!(bad)])
            .expect("ipc returns error object");
        assert_eq!(res["ok"], json!(false), "showAgent must reject {bad:?}");
    }

    // Action ingress rejects unsafe provider/account/recipe IDs before process_spawn
    mgr.on_action(EXT_ID, "launch_agent", json!({ "id": "--exec=sh" }))
        .expect("launch_agent rejected");
    mgr.on_action(EXT_ID, "account_add", json!({ "id": "../claude" }))
        .expect("account_add rejected");
    mgr.on_action(EXT_ID, "account_reauth", json!({ "id": "-flag" }))
        .expect("account_reauth rejected");
    mgr.on_action(
        EXT_ID,
        "account_use",
        json!({ "id": "claude", "account_id": "--evil" }),
    )
    .expect("account_use rejected");
    mgr.on_action(
        EXT_ID,
        "account_remove",
        json!({ "id": "claude", "account_id": "../root" }),
    )
    .expect("account_remove rejected");
    mgr.on_action(EXT_ID, "local_use", json!({ "recipe": "--detach=bad" }))
        .expect("local_use rejected");
    mgr.on_action(EXT_ID, "local_start", json!({ "recipe": "../model" }))
        .expect("local_start rejected");
    mgr.on_action(EXT_ID, "local_stop", json!({ "recipe": "foo;rm" }))
        .expect("local_stop rejected");
    mgr.on_action(EXT_ID, "local_open", json!({ "recipe": "host/--bad" }))
        .expect("local_open bad recipe segment rejected");
    mgr.on_action(EXT_ID, "local_open", json!({ "recipe": "a/b/c" }))
        .expect("local_open multi-slash rejected");

    assert!(
        host.process_spawns().is_empty(),
        "no subprocess may be spawned for rejected identifiers: {:?}",
        host.process_spawns()
    );

    // Refresh only passes allowlisted disabled provider IDs to --except
    mgr.on_action(EXT_ID, "refresh", json!({}))
        .expect("refresh");
    let spawns = host.process_spawns();
    assert_eq!(spawns.len(), 1);
    assert_eq!(spawns[0].program, "omarchy-agent-usage-update");
    assert_eq!(spawns[0].args, vec!["--force", "--except", "codex"]);
}

#[test]
fn omarchy_cli_parity_cursor_opencode_providers_remove_and_signin() {
    let tmp = TempDir::new().expect("tempdir");
    let host = MockAgentsHost::new(&tmp);

    let reset = iso_utc_from_now(3600);
    host.write_usage_file("claude.json", &claude_fixture(0.20, 0.30, &reset));
    host.write_usage_file(
        "cursor.json",
        &json!({
            "id": "cursor",
            "name": "Cursor",
            "ready": true,
            "tierLabel": "Pro",
            "limits": [{ "label": "Monthly", "percent": 0.30, "resetsAt": reset }]
        })
        .to_string(),
    );
    host.write_usage_file(
        "fireworks.json",
        &json!({
            "id": "fireworks",
            "name": "Fireworks",
            "ready": true,
            "spend": { "amount": 4.2, "cap": 20.0, "currency": "USD" }
        })
        .to_string(),
    );
    host.write_usage_file(
        "copilot.json",
        &json!({
            "id": "copilot",
            "name": "Copilot",
            "ready": true,
            "usageStatusText": "Waiting for auth",
            "authHelpText": "Run `gh auth login`."
        })
        .to_string(),
    );
    host.write_usage_file("agy.json", &agy_fixture(0.10, &reset));

    let mut mgr = load_agents_extension(Arc::clone(&host));

    // Copilot has limitsElsewhere=true: auth callout appears, but NO "Sign in" button
    let panel = mgr
        .render_panel(EXT_ID, &PanelCtx::default())
        .expect("panel ViewNode");
    assert!(find_by_key(&panel, "auth_callout_copilot").is_some());
    assert!(
        find_by_key(&panel, "reauth_copilot").is_none(),
        "copilot must not show Sign in button"
    );

    host.clear_process_spawns();

    // Unsupported provider reauth/add is ignored
    mgr.on_action(EXT_ID, "account_reauth", json!({ "id": "copilot" }))
        .expect("copilot reauth ignored");
    mgr.on_action(EXT_ID, "account_add", json!({ "id": "copilot" }))
        .expect("copilot add ignored");
    assert!(host.process_spawns().is_empty());

    // Launch parity: cursor -> --agent cursor-agent; fireworks -> --provider fireworks
    mgr.on_action(EXT_ID, "launch_agent", json!({ "id": "cursor" }))
        .expect("launch cursor");
    mgr.on_action(EXT_ID, "launch_agent", json!({ "id": "fireworks" }))
        .expect("launch fireworks");
    // Card-level remove (no account_id): claude -> primary, agy -> no 2nd arg
    mgr.on_action(EXT_ID, "account_remove", json!({ "id": "claude" }))
        .expect("remove claude card");
    mgr.on_action(EXT_ID, "account_remove", json!({ "id": "agy" }))
        .expect("remove agy card");

    let spawns = host.process_spawns();
    assert_eq!(spawns.len(), 4);
    assert_eq!(spawns[0].program, "omarchy-agent");
    assert_eq!(spawns[0].args, vec!["--agent", "cursor-agent"]);
    assert_eq!(spawns[1].program, "omarchy-agent");
    assert_eq!(spawns[1].args, vec!["--provider", "fireworks"]);
    assert_eq!(spawns[2].program, "omarchy-agent-account-remove");
    assert_eq!(
        spawns[2].args,
        vec!["--yes", "--agent", "claude", "primary"]
    );
    assert_eq!(spawns[3].program, "omarchy-agent-account-remove");
    assert_eq!(spawns[3].args, vec!["--yes", "--agent", "agy"]);
}

#[test]
fn local_models_schema_filters_text_substate_and_network_validation() {
    let tmp = TempDir::new().expect("tempdir");
    let host = MockAgentsHost::new(&tmp);

    // status.json with:
    // - text model in "activating" (NOT running!)
    // - music model in "active"+"running" (must be filtered out of coding panel!)
    host.write_local_file(
        "status.json",
        &json!({
            "models": {
                "qwen3-coder": {
                    "recipe": "qwen3-coder",
                    "kind": "text",
                    "name": "Qwen3 Coder",
                    "unit": "activating",
                    "sub_state": "start-pre",
                    "fits": true
                },
                "ace-step-music": {
                    "recipe": "ace-step-music",
                    "kind": "music",
                    "name": "ACE-Step",
                    "unit": "active",
                    "sub_state": "running",
                    "fits": true
                }
            }
        })
        .to_string(),
    );

    // network.json with one valid paired/online/text/active entry and several filtered entries
    host.write_local_file(
        "network.json",
        &json!({
            "schema": 1,
            "can_share": true,
            "models": {
                "workstation/qwen3-coder": {
                    "id": "workstation/qwen3-coder",
                    "host": "workstation",
                    "recipe": "qwen3-coder",
                    "name": "Qwen3 Remote",
                    "kind": "text",
                    "unit": "active",
                    "sub_state": "running",
                    "paired": true,
                    "offline": ""
                },
                "workstation/unpaired-model": {
                    "id": "workstation/unpaired-model",
                    "host": "workstation",
                    "recipe": "unpaired-model",
                    "name": "Unpaired",
                    "kind": "text",
                    "unit": "active",
                    "paired": false,
                    "offline": ""
                },
                "workstation/offline-model": {
                    "id": "workstation/offline-model",
                    "host": "workstation",
                    "recipe": "offline-model",
                    "name": "Offline",
                    "kind": "text",
                    "unit": "active",
                    "paired": true,
                    "offline": "unreachable"
                },
                "workstation/stopped-model": {
                    "id": "workstation/stopped-model",
                    "host": "workstation",
                    "recipe": "stopped-model",
                    "name": "Stopped Remote",
                    "kind": "text",
                    "unit": "inactive",
                    "paired": true,
                    "offline": ""
                },
                "workstation/music-model": {
                    "id": "workstation/music-model",
                    "host": "workstation",
                    "recipe": "music-model",
                    "name": "Remote Music",
                    "kind": "music",
                    "unit": "active",
                    "paired": true,
                    "offline": ""
                }
            }
        })
        .to_string(),
    );

    let mut mgr = load_agents_extension(Arc::clone(&host));

    // Activating text model is NOT counted as running, and music model is filtered out
    let st = mgr.on_ipc(EXT_ID, "status", vec![]).expect("status");
    assert_eq!(st["local_running"], json!(0));
    assert_eq!(st["local_active"], Value::Null);

    let panel = mgr
        .render_panel(EXT_ID, &PanelCtx::default())
        .expect("panel ViewNode");
    assert!(find_by_key(&panel, "local_model_qwen3-coder").is_some());
    assert!(
        find_by_key(&panel, "local_model_ace-step-music").is_none(),
        "non-text local models must be filtered out"
    );
    assert!(find_by_key(&panel, "network_model_workstation/qwen3-coder").is_some());
    assert!(find_by_key(&panel, "network_model_workstation/unpaired-model").is_none());
    assert!(find_by_key(&panel, "network_model_workstation/offline-model").is_none());
    assert!(find_by_key(&panel, "network_model_workstation/stopped-model").is_none());
    assert!(find_by_key(&panel, "network_model_workstation/music-model").is_none());

    // Corrupt status.json with mismatched entry.recipe ~= id is rejected (keeps previous good state)
    host.write_local_file(
        "status.json",
        &json!({
            "models": {
                "other-key": {
                    "recipe": "mismatched-recipe",
                    "kind": "text",
                    "name": "Bad",
                    "unit": "active",
                    "sub_state": "running"
                }
            }
        })
        .to_string(),
    );
    let notified = mgr.on_event("agents.local_changed", json!({}));
    assert!(
        notified.is_empty(),
        "corrupt status.json must be rejected without dirtying UI"
    );
}

#[test]
fn on_event_returns_false_on_noops_and_multimonitor_panel_open_is_stable() {
    let tmp = TempDir::new().expect("tempdir");
    let host = MockAgentsHost::new(&tmp);

    let reset = iso_utc_from_now(3600);
    host.write_usage_file(
        "claude.json",
        &json!({
            "id": "claude",
            "name": "Claude",
            "ready": true,
            "tierLabel": "Pro",
            "updatedAt": "2026-12-07T01:00:00+00:00",
            "limits": [{ "label": "Session", "percent": 0.25, "resetsAt": reset }]
        })
        .to_string(),
    );
    host.write_local_file(
        "network.json",
        &json!({
            "schema": 1,
            "updated_ms": 1000,
            "can_share": false,
            "models": {}
        })
        .to_string(),
    );

    let mut mgr = load_agents_extension(Arc::clone(&host));
    host.clear_ui_commands();

    // Volatile updatedAt-only rewrite must be a no-op (on_event returns false -> empty notified)
    host.write_usage_file(
        "claude.json",
        &json!({
            "id": "claude",
            "name": "Claude",
            "ready": true,
            "tierLabel": "Pro",
            "updatedAt": "2026-12-07T02:00:00+00:00",
            "limits": [{ "label": "Session", "percent": 0.25, "resetsAt": reset }]
        })
        .to_string(),
    );
    assert!(
        mgr.on_event("agents.usage_changed", json!({})).is_empty(),
        "updatedAt-only change must return false from on_event"
    );

    // Volatile updated_ms-only rewrite in network.json must also be a no-op
    host.write_local_file(
        "network.json",
        &json!({
            "schema": 1,
            "updated_ms": 2000,
            "can_share": false,
            "models": {}
        })
        .to_string(),
    );
    assert!(
        mgr.on_event("agents.local_changed", json!({})).is_empty(),
        "volatile network.json timestamp update must return false from on_event"
    );

    // No-op timer events when panel closed / single provider return false
    assert!(mgr.on_event("agents.countdown_tick", json!({})).is_empty());
    assert!(mgr.on_event("agents.hero_rotate", json!({})).is_empty());

    // Actual utilization change returns notified (true) without redundant shell.ui.request_redraw
    host.write_usage_file(
        "claude.json",
        &json!({
            "id": "claude",
            "name": "Claude",
            "ready": true,
            "tierLabel": "Pro",
            "updatedAt": "2026-12-07T03:00:00+00:00",
            "limits": [{ "label": "Session", "percent": 0.50, "resetsAt": reset }]
        })
        .to_string(),
    );
    assert_eq!(
        mgr.on_event("agents.usage_changed", json!({})),
        vec![EXT_ID.to_owned()]
    );
    assert!(
        !host
            .ui_commands()
            .iter()
            .any(|c| matches!(c, UiCommand::RequestRedraw)),
        "on_event should rely on return value rather than redundant RequestRedraw"
    );

    // Multi-monitor panel_open stability: DP-1 open, DP-2 closed -> no timer thrashing
    let dp1_closed = MonitorCtx {
        monitor_name: "DP-1".to_owned(),
        panel_open: false,
        ..MonitorCtx::default()
    };
    let dp2_closed = MonitorCtx {
        monitor_name: "DP-2".to_owned(),
        panel_open: false,
        ..MonitorCtx::default()
    };
    let dp1_open = MonitorCtx {
        monitor_name: "DP-1".to_owned(),
        panel_open: true,
        ..MonitorCtx::default()
    };

    let _ = mgr.render_bar(EXT_ID, &dp1_closed);
    let _ = mgr.render_bar(EXT_ID, &dp2_closed);
    assert!(host.timers_scheduled().is_empty());

    // DP-1 opens -> 1 countdown timer scheduled
    let _ = mgr.render_bar(EXT_ID, &dp1_open);
    assert_eq!(host.timers_scheduled().len(), 1);
    assert!(host.timers_cancelled().is_empty());

    // Alternating renders across DP-2 (closed) and DP-1 (open) must NOT cancel or recreate timer
    for _ in 0..4 {
        let _ = mgr.render_bar(EXT_ID, &dp2_closed);
        let _ = mgr.render_bar(EXT_ID, &dp1_open);
    }
    assert_eq!(
        host.timers_scheduled().len(),
        1,
        "multi-monitor renders must not thrash countdown_timer_id"
    );
    assert!(
        host.timers_cancelled().is_empty(),
        "countdown timer must stay alive while DP-1 has panel open"
    );

    // DP-1 closes -> countdown timer cancels cleanly
    let _ = mgr.render_bar(EXT_ID, &dp1_closed);
    assert_eq!(host.timers_cancelled().len(), 1);
}
