use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use runeshell_luau::{
    BarSlotKind, ButtonVariant, Capability, EdgeInsets, ExtensionKind, ExtensionManager,
    ExtensionManifest, ExtensionStatus, HostBridge, HostError, HostResult, ManifestSource,
    MonitorCtx, NodeProps, PanelCtx, SettingFieldKind, TimerSpec, UiCommand, ViewNode,
};
use serde_json::{Value, json};
use tempfile::TempDir;

const NOTIF_EXT_ID: &str = "runeshell.notifications";
const IND_EXT_ID: &str = "omarchy.indicators";

fn ext_dir(id: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../extensions")
        .join(id)
}

// ============================================================================
// ViewNode tree inspection helpers
// ============================================================================

fn node_props(node: &ViewNode) -> &NodeProps {
    match node {
        ViewNode::Row { props, .. }
        | ViewNode::Col { props, .. }
        | ViewNode::Stack { props, .. }
        | ViewNode::Box { props, .. }
        | ViewNode::Scroll { props, .. }
        | ViewNode::Grid { props, .. }
        | ViewNode::Spacer { props, .. }
        | ViewNode::BarIconButton { props, .. }
        | ViewNode::Text { props, .. }
        | ViewNode::Icon { props, .. }
        | ViewNode::Marquee { props, .. }
        | ViewNode::Image { props, .. }
        | ViewNode::Dot { props, .. }
        | ViewNode::Button { props, .. }
        | ViewNode::Toggle { props, .. }
        | ViewNode::Slider { props, .. }
        | ViewNode::Dropdown { props, .. }
        | ViewNode::Segmented { props, .. }
        | ViewNode::TextField { props, .. }
        | ViewNode::NumberField { props, .. }
        | ViewNode::Progress { props, .. }
        | ViewNode::PanelHero { props, .. }
        | ViewNode::SectionHeader { props, .. }
        | ViewNode::Separator { props, .. }
        | ViewNode::MenuRow { props, .. }
        | ViewNode::Canvas { props, .. } => props,
    }
}

fn walk_nodes<'a>(node: &'a ViewNode, out: &mut Vec<&'a ViewNode>) {
    out.push(node);
    match node {
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Box { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. } => {
            for child in children {
                walk_nodes(child, out);
            }
        }
        ViewNode::PanelHero { trailing, .. } | ViewNode::SectionHeader { trailing, .. } => {
            if let Some(t) = trailing {
                walk_nodes(t, out);
            }
        }
        _ => {}
    }
}

fn find_by_key<'a>(root: &'a ViewNode, key: &str) -> Option<&'a ViewNode> {
    let mut all = Vec::new();
    walk_nodes(root, &mut all);
    all.into_iter()
        .find(|n| node_props(n).events.key.as_deref() == Some(key))
}

fn collect_keys_with_prefix(root: &ViewNode, prefix: &str) -> Vec<String> {
    let mut all = Vec::new();
    walk_nodes(root, &mut all);
    all.into_iter()
        .filter_map(|n| node_props(n).events.key.clone())
        .filter(|k| k.starts_with(prefix))
        .collect()
}

fn collect_all_texts(root: &ViewNode) -> Vec<String> {
    let mut all = Vec::new();
    walk_nodes(root, &mut all);
    let mut texts = Vec::new();
    for n in all {
        match n {
            ViewNode::Text { text, .. } => texts.push(text.clone()),
            ViewNode::Button { label, .. } if !label.is_empty() => texts.push(label.clone()),
            ViewNode::SectionHeader { title, .. } => texts.push(title.clone()),
            ViewNode::Toggle { label, .. } if !label.is_empty() => texts.push(label.clone()),
            ViewNode::PanelHero {
                title, subtitle, ..
            } => {
                texts.push(title.clone());
                if let Some(sub) = subtitle {
                    texts.push(sub.clone());
                }
            }
            _ => {}
        }
    }
    texts
}

// ============================================================================
// Mock Notifications HostBridge
// ============================================================================

#[derive(Clone)]
struct MockNotifItem {
    id: u32,
    app_name: String,
    source_origin: Option<String>,
    summary: String,
    body_plain: String,
    urgency: String,
    actions: Vec<(String, String)>,
    created_at_ms: i64,
    read: bool,
    silenced: bool,
    is_active: bool,
}

impl MockNotifItem {
    fn to_json(&self) -> Value {
        let actions: Vec<Value> = self
            .actions
            .iter()
            .map(|(k, l)| json!({ "key": k, "label": l }))
            .collect();
        json!({
            "id": self.id,
            "app_name": self.app_name,
            "source_origin": self.source_origin,
            "summary": self.summary,
            "body_plain": self.body_plain,
            "urgency": self.urgency,
            "actions": actions,
            "created_at_ms": self.created_at_ms,
            "read": self.read,
            "silenced": self.silenced,
            "is_active": self.is_active,
        })
    }
}

struct MockNotifState {
    configs: HashMap<String, Value>,
    ui_commands: Vec<(String, UiCommand)>,
    ipc_registered: Vec<(String, String)>,
    timers_scheduled: Vec<(String, TimerSpec)>,
    owned_dbus: bool,
    owner_name: Option<String>,
    dnd: bool,
    history: Vec<MockNotifItem>,
    muted_apps: HashSet<String>,
    next_id: u32,
    calls: Vec<(String, Value)>,
}

impl Default for MockNotifState {
    fn default() -> Self {
        Self {
            configs: HashMap::new(),
            ui_commands: Vec::new(),
            ipc_registered: Vec::new(),
            timers_scheduled: Vec::new(),
            owned_dbus: true,
            owner_name: None,
            dnd: false,
            history: Vec::new(),
            muted_apps: HashSet::new(),
            next_id: 100,
            calls: Vec::new(),
        }
    }
}

struct MockNotificationsHost {
    state: Mutex<MockNotifState>,
}

impl MockNotificationsHost {
    fn new_empty() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(MockNotifState::default()),
        })
    }

    fn new_populated() -> Arc<Self> {
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(1_700_000_000_000);
        let history = vec![
            MockNotifItem {
                id: 3,
                app_name: "Discord".to_owned(),
                source_origin: None,
                summary: "Alice mentioned you".to_owned(),
                body_plain: "Can you review the PR before standup?".to_owned(),
                urgency: "normal".to_owned(),
                actions: vec![
                    ("default".to_owned(), "Open".to_owned()),
                    ("reply".to_owned(), "Reply".to_owned()),
                    ("mark_read".to_owned(), "Mark read".to_owned()),
                ],
                created_at_ms: now_ms - 120_000,
                read: false,
                silenced: false,
                is_active: true,
            },
            MockNotifItem {
                id: 2,
                app_name: "Chromium".to_owned(),
                source_origin: Some("github.com".to_owned()),
                summary: "CI workflow failed".to_owned(),
                body_plain: "Build #412 failed on linux-x86_64.".to_owned(),
                urgency: "critical".to_owned(),
                actions: vec![("view".to_owned(), "View logs".to_owned())],
                created_at_ms: now_ms - 600_000,
                read: false,
                silenced: false,
                is_active: true,
            },
            MockNotifItem {
                id: 1,
                app_name: "Discord".to_owned(),
                source_origin: None,
                summary: "Bob reacted to your message".to_owned(),
                body_plain: "Looks great!".to_owned(),
                urgency: "low".to_owned(),
                actions: Vec::new(),
                created_at_ms: now_ms - 3_600_000,
                read: true,
                silenced: false,
                is_active: false,
            },
        ];
        Arc::new(Self {
            state: Mutex::new(MockNotifState {
                history,
                ..MockNotifState::default()
            }),
        })
    }

    fn with_state<R>(&self, f: impl FnOnce(&mut MockNotifState) -> R) -> R {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f(&mut guard)
    }

    fn snapshot_payload(&self) -> Value {
        self.with_state(|s| {
            let active: Vec<Value> = s
                .history
                .iter()
                .filter(|n| n.is_active)
                .map(MockNotifItem::to_json)
                .collect();
            let history: Vec<Value> = s.history.iter().map(MockNotifItem::to_json).collect();
            let unread = s.history.iter().filter(|n| !n.read).count();
            let mut muted: Vec<String> = s.muted_apps.iter().cloned().collect();
            muted.sort();
            json!({
                "owned_dbus": s.owned_dbus,
                "owner_name": s.owner_name,
                "dnd": s.dnd,
                "active_count": active.len(),
                "history_count": history.len(),
                "unread_count": unread,
                "muted_apps": muted,
                "active": active,
                "history": history,
            })
        })
    }

    fn calls(&self) -> Vec<(String, Value)> {
        self.with_state(|s| s.calls.clone())
    }

    fn clear_calls(&self) {
        self.with_state(|s| s.calls.clear());
    }

    fn ui_commands(&self) -> Vec<UiCommand> {
        self.with_state(|s| s.ui_commands.iter().map(|(_, c)| c.clone()).collect())
    }

    fn clear_ui_commands(&self) {
        self.with_state(|s| s.ui_commands.clear());
    }
}

impl HostBridge for MockNotificationsHost {
    fn config_get(&self, ext_id: &str) -> HostResult<Value> {
        Ok(self.with_state(|s| s.configs.get(ext_id).cloned().unwrap_or_else(|| json!({}))))
    }

    fn ui_command(&self, ext_id: &str, command: UiCommand) -> HostResult<Value> {
        self.with_state(|s| s.ui_commands.push((ext_id.to_owned(), command)));
        Ok(json!({ "ok": true }))
    }

    fn ipc_register(&self, ext_id: &str, target: &str) -> HostResult<()> {
        self.with_state(|s| {
            s.ipc_registered
                .push((ext_id.to_owned(), target.to_owned()));
        });
        Ok(())
    }

    fn timer_schedule(&self, ext_id: &str, spec: TimerSpec) -> HostResult<String> {
        let id = self.with_state(|s| {
            s.timers_scheduled.push((ext_id.to_owned(), spec));
            format!("timer-{}", s.timers_scheduled.len())
        });
        Ok(id)
    }

    fn timer_cancel(&self, _ext_id: &str, _timer_id: &str) -> HostResult<bool> {
        Ok(true)
    }

    fn notifications_status(&self, _ext_id: &str) -> HostResult<Value> {
        Ok(self.with_state(|s| {
            s.calls.push(("status".to_owned(), Value::Null));
            let active_count = s.history.iter().filter(|n| n.is_active).count();
            let unread_count = s.history.iter().filter(|n| !n.read).count();
            let mut muted: Vec<String> = s.muted_apps.iter().cloned().collect();
            muted.sort();
            json!({
                "owned_dbus": s.owned_dbus,
                "owner_name": s.owner_name,
                "dnd": s.dnd,
                "active_count": active_count,
                "history_count": s.history.len(),
                "unread_count": unread_count,
                "muted_apps": muted,
            })
        }))
    }

    fn notifications_list_active(&self, _ext_id: &str) -> HostResult<Value> {
        Ok(self.with_state(|s| {
            s.calls.push(("list_active".to_owned(), Value::Null));
            Value::Array(
                s.history
                    .iter()
                    .filter(|n| n.is_active)
                    .map(MockNotifItem::to_json)
                    .collect(),
            )
        }))
    }

    fn notifications_list_history(&self, _ext_id: &str, limit: Option<usize>) -> HostResult<Value> {
        Ok(self.with_state(|s| {
            s.calls.push(("list_history".to_owned(), json!(limit)));
            let items: Vec<Value> = match limit {
                Some(n) => s
                    .history
                    .iter()
                    .take(n)
                    .map(MockNotifItem::to_json)
                    .collect(),
                None => s.history.iter().map(MockNotifItem::to_json).collect(),
            };
            Value::Array(items)
        }))
    }

    fn notifications_is_dnd(&self, _ext_id: &str) -> HostResult<bool> {
        Ok(self.with_state(|s| {
            s.calls.push(("is_dnd".to_owned(), Value::Null));
            s.dnd
        }))
    }

    fn notifications_set_dnd(&self, _ext_id: &str, enabled: bool) -> HostResult<bool> {
        Ok(self.with_state(|s| {
            s.calls.push(("set_dnd".to_owned(), json!(enabled)));
            s.dnd = enabled;
            s.dnd
        }))
    }

    fn notifications_toggle_dnd(&self, _ext_id: &str) -> HostResult<bool> {
        Ok(self.with_state(|s| {
            s.calls.push(("toggle_dnd".to_owned(), Value::Null));
            s.dnd = !s.dnd;
            s.dnd
        }))
    }

    fn notifications_dismiss(&self, _ext_id: &str, id: Option<u32>) -> HostResult<bool> {
        Ok(self.with_state(|s| {
            s.calls.push(("dismiss".to_owned(), json!(id)));
            let target = match id {
                Some(target_id) => s
                    .history
                    .iter_mut()
                    .find(|n| n.id == target_id && n.is_active),
                None => s.history.iter_mut().find(|n| n.is_active),
            };
            if let Some(item) = target {
                item.is_active = false;
                true
            } else {
                false
            }
        }))
    }

    fn notifications_dismiss_all(&self, _ext_id: &str) -> HostResult<usize> {
        Ok(self.with_state(|s| {
            s.calls.push(("dismiss_all".to_owned(), Value::Null));
            let mut count = 0;
            for item in &mut s.history {
                if item.is_active {
                    item.is_active = false;
                    count += 1;
                }
            }
            count
        }))
    }

    fn notifications_invoke(&self, _ext_id: &str, id: Option<u32>) -> HostResult<bool> {
        Ok(self.with_state(|s| {
            s.calls.push(("invoke".to_owned(), json!(id)));
            match id {
                Some(target_id) => s.history.iter().any(|n| n.id == target_id),
                None => !s.history.is_empty(),
            }
        }))
    }

    fn notifications_invoke_action(&self, _ext_id: &str, id: u32, key: &str) -> HostResult<bool> {
        Ok(self.with_state(|s| {
            s.calls
                .push(("invoke_action".to_owned(), json!({ "id": id, "key": key })));
            s.history
                .iter()
                .any(|n| n.id == id && n.actions.iter().any(|(k, _)| k == key))
        }))
    }

    fn notifications_mark_all_read(&self, _ext_id: &str) -> HostResult<()> {
        self.with_state(|s| {
            s.calls.push(("mark_all_read".to_owned(), Value::Null));
            for item in &mut s.history {
                item.read = true;
            }
        });
        Ok(())
    }

    fn notifications_remove_history(&self, _ext_id: &str, id: u32) -> HostResult<bool> {
        Ok(self.with_state(|s| {
            s.calls.push(("remove_history".to_owned(), json!(id)));
            let before = s.history.len();
            s.history.retain(|n| n.id != id);
            s.history.len() < before
        }))
    }

    fn notifications_clear_history(&self, _ext_id: &str) -> HostResult<()> {
        self.with_state(|s| {
            s.calls.push(("clear_history".to_owned(), Value::Null));
            s.history.clear();
        });
        Ok(())
    }

    fn notifications_set_app_muted(
        &self,
        _ext_id: &str,
        app_name: &str,
        muted: bool,
    ) -> HostResult<()> {
        self.with_state(|s| {
            s.calls.push((
                "set_app_muted".to_owned(),
                json!({ "app_name": app_name, "muted": muted }),
            ));
            let key = app_name.to_ascii_lowercase();
            if muted {
                s.muted_apps.insert(key);
            } else {
                s.muted_apps.remove(&key);
            }
        });
        Ok(())
    }

    fn notifications_send_test(&self, _ext_id: &str) -> HostResult<u32> {
        Ok(self.with_state(|s| {
            s.calls.push(("send_test".to_owned(), Value::Null));
            let id = s.next_id;
            s.next_id += 1;
            let now_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as i64)
                .unwrap_or(1_700_000_000_000);
            s.history.insert(
                0,
                MockNotifItem {
                    id,
                    app_name: "RuneShell".to_owned(),
                    source_origin: None,
                    summary: "Test notification".to_owned(),
                    body_plain: "Native notifications are active.".to_owned(),
                    urgency: "normal".to_owned(),
                    actions: Vec::new(),
                    created_at_ms: now_ms,
                    read: false,
                    silenced: false,
                    is_active: true,
                },
            );
            id
        }))
    }

    fn service_call(
        &self,
        _ext_id: &str,
        _domain: runeshell_luau::ServiceDomain,
        _method: &str,
        _params: Value,
    ) -> HostResult<Value> {
        Err(HostError::Unsupported("mock_service_call".to_owned()))
    }
}

fn load_extension(host: Arc<MockNotificationsHost>, id: &str) -> ExtensionManager {
    let mut mgr = ExtensionManager::new(host);
    mgr.load_extension_dir(&ext_dir(id), ManifestSource::Bundled)
        .unwrap_or_else(|e| panic!("failed to load {id}: {e}"));
    assert_eq!(mgr.extension_status(id), Some(&ExtensionStatus::Active));
    mgr
}

// ============================================================================
// 1. Capability & Luau API Binding Tests
// ============================================================================

#[test]
fn capability_notifications_gating_and_all_api_methods() {
    let tmp = TempDir::new().expect("tmpdir");

    // Extension WITHOUT `notifications` capability must be denied every method & topic.
    let denied_dir = tmp.path().join("denied");
    std::fs::create_dir_all(&denied_dir).expect("mkdir");
    std::fs::write(
        denied_dir.join("manifest.toml"),
        r#"
id = "test.notif_denied"
name = "Denied"
version = "0.1.0"
kinds = ["bar-widget"]
capabilities = []
"#,
    )
    .expect("write manifest");
    std::fs::write(
        denied_dir.join("init.luau"),
        r#"
local M = {}
function M.init()
    local calls = {
        function() return shell.notifications.on_change() end,
        function() return shell.notifications.call("status") end,
        function() return shell.notifications.call(123) end,
        function() return shell.on("notifications.changed") end,
        function() return shell.on("notifications.foo") end,
        function() return shell.notifications.status() end,
        function() return shell.notifications.list_active() end,
        function() return shell.notifications.list_history(10) end,
        function() return shell.notifications.list_history("bad") end,
        function() return shell.notifications.is_dnd() end,
        function() return shell.notifications.set_dnd(true) end,
        function() return shell.notifications.set_dnd("bad") end,
        function() return shell.notifications.toggle_dnd() end,
        function() return shell.notifications.dismiss(1) end,
        function() return shell.notifications.dismiss("bad") end,
        function() return shell.notifications.dismiss_all() end,
        function() return shell.notifications.invoke(1) end,
        function() return shell.notifications.invoke("bad") end,
        function() return shell.notifications.invoke_action(1, "reply") end,
        function() return shell.notifications.invoke_action("bad", 123) end,
        function() return shell.notifications.mark_all_read() end,
        function() return shell.notifications.remove_history(1) end,
        function() return shell.notifications.remove_history("bad") end,
        function() return shell.notifications.clear_history() end,
        function() return shell.notifications.set_app_muted("Discord", true) end,
        function() return shell.notifications.set_app_muted(123, "bad") end,
        function() return shell.notifications.send_test() end,
        function() return shell.ui.open_settings("notifications") end,
    }
    for i, fn_call in ipairs(calls) do
        local ok, err = pcall(fn_call)
        assert(not ok, "call #" .. tostring(i) .. " must be denied without capability")
        assert(string.find(tostring(err), "capability denied", 1, true) ~= nil, "unexpected err: " .. tostring(err))
    end
    return {}
end
return M
"#,
    )
    .expect("write init");

    let host = MockNotificationsHost::new_populated();
    let mut mgr = ExtensionManager::new(host.clone());
    mgr.load_extension_dir(&denied_dir, ManifestSource::User)
        .expect("denied extension should assert all denials cleanly");
    assert!(host.calls().is_empty());

    // Extension WITH `notifications` + `ui` capabilities exercises all 15 methods + open_settings.
    let allowed_dir = tmp.path().join("allowed");
    std::fs::create_dir_all(&allowed_dir).expect("mkdir");
    std::fs::write(
        allowed_dir.join("manifest.toml"),
        r#"
id = "test.notif_allowed"
name = "Allowed"
version = "0.1.0"
kinds = ["bar-widget"]
capabilities = ["notifications", "ui"]
"#,
    )
    .expect("write manifest");
    std::fs::write(
        allowed_dir.join("init.luau"),
        r#"
local M = {}
function M.init()
    shell.notifications.on_change()
    local st = shell.notifications.status()
    assert(st.owned_dbus == true)
    assert(st.unread_count == 2)
    local active = shell.notifications.list_active()
    assert(#active == 2)
    local hist = shell.notifications.list_history(2)
    assert(#hist == 2)
    assert(shell.notifications.is_dnd() == false)
    assert(shell.notifications.set_dnd(true) == true)
    assert(shell.notifications.toggle_dnd() == false)
    assert(shell.notifications.invoke(3) == true)
    assert(shell.notifications.invoke_action(3, "reply") == true)
    assert(shell.notifications.dismiss(3) == true)
    assert(shell.notifications.dismiss_all() == 1)
    shell.notifications.mark_all_read()
    assert(shell.notifications.remove_history(1) == true)
    shell.notifications.set_app_muted("Discord", true)
    local test_id = shell.notifications.send_test()
    assert(test_id == 100)
    shell.notifications.clear_history()
    shell.ui.open_settings("notifications")
    return {}
end
return M
"#,
    )
    .expect("write init");

    mgr.load_extension_dir(&allowed_dir, ManifestSource::User)
        .expect("allowed extension should succeed on every notifications API call");

    assert_eq!(Capability::Notifications.as_str(), "notifications");
    let ui_cmds = host.ui_commands();
    assert!(ui_cmds.iter().any(|cmd| matches!(
        cmd,
        UiCommand::Custom { name, payload }
            if name == "open_settings" && payload.get("page") == Some(&json!("notifications"))
    )));
}

#[test]
fn notifications_api_strict_validation_optional_args_and_limit_clamping() {
    let tmp = TempDir::new().expect("tmpdir");
    let ext = tmp.path().join("validation");
    std::fs::create_dir_all(&ext).expect("mkdir");
    std::fs::write(
        ext.join("manifest.toml"),
        r#"
id = "test.notif_validation"
name = "Validation"
version = "0.1.0"
kinds = ["bar-widget"]
capabilities = ["notifications"]
"#,
    )
    .expect("write manifest");
    std::fs::write(
        ext.join("init.luau"),
        r#"
local M = {}
function M.init()
    -- Omitted and explicit nil optional args succeed cleanly
    assert(#shell.notifications.list_history() == 3)
    assert(#shell.notifications.list_history(nil) == 3)
    assert(shell.notifications.invoke() == true)
    assert(shell.notifications.invoke(nil) == true)
    assert(shell.notifications.dismiss() == true)
    assert(shell.notifications.dismiss(nil) == true)

    -- Limit upper bound is clamped to 500
    assert(#shell.notifications.list_history(9999) == 3)

    local nan = 0 / 0
    local inf = math.huge
    local invalid_ids = { 0, -1, 1.5, nan, inf, -inf, 4294967296, "abc", true, {} }
    for _, bad in ipairs(invalid_ids) do
        local ok1 = pcall(shell.notifications.dismiss, bad)
        assert(not ok1, "dismiss must reject invalid id: " .. tostring(bad))
        local ok2 = pcall(shell.notifications.invoke, bad)
        assert(not ok2, "invoke must reject invalid id: " .. tostring(bad))
        local ok3 = pcall(shell.notifications.remove_history, bad)
        assert(not ok3, "remove_history must reject invalid id: " .. tostring(bad))
        local ok4 = pcall(shell.notifications.invoke_action, bad, "reply")
        assert(not ok4, "invoke_action must reject invalid id: " .. tostring(bad))
    end

    -- Invalid limits rejected
    local invalid_limits = { 0, -5, 2.5, nan, inf, -inf, "10", false }
    for _, bad in ipairs(invalid_limits) do
        local ok = pcall(shell.notifications.list_history, bad)
        assert(not ok, "list_history must reject invalid limit: " .. tostring(bad))
    end

    -- Empty / whitespace-only key and app_name rejected
    local blank_strings = { "", "   ", "\t\n ", 123, nil }
    for _, bad in ipairs(blank_strings) do
        local ok_key = pcall(shell.notifications.invoke_action, 3, bad)
        assert(not ok_key, "invoke_action must reject blank/non-string key: " .. tostring(bad))
        local ok_app = pcall(shell.notifications.set_app_muted, bad, true)
        assert(not ok_app, "set_app_muted must reject blank/non-string app_name: " .. tostring(bad))
    end

    -- Non-boolean muted / dnd rejected
    assert(not pcall(shell.notifications.set_app_muted, "Discord", "yes"))
    assert(not pcall(shell.notifications.set_dnd, 1))
    assert(not pcall(shell.notifications.call, "   "))

    return {}
end
return M
"#,
    )
    .expect("write init");

    let host = MockNotificationsHost::new_populated();
    let mut mgr = ExtensionManager::new(host.clone());
    mgr.load_extension_dir(&ext, ManifestSource::User)
        .expect("validation script should pass all assertions");

    // Verify clamped limit = 500 was passed to HostBridge::notifications_list_history
    let list_history_limits: Vec<Value> = host
        .calls()
        .into_iter()
        .filter(|(m, _)| m == "list_history")
        .map(|(_, v)| v)
        .collect();
    assert_eq!(
        list_history_limits,
        vec![Value::Null, Value::Null, json!(500)]
    );

    // Verify optional omitted/nil dismiss & invoke forwarded None
    let dismiss_args: Vec<Value> = host
        .calls()
        .into_iter()
        .filter(|(m, _)| m == "dismiss")
        .map(|(_, v)| v)
        .collect();
    assert_eq!(dismiss_args, vec![Value::Null, Value::Null]);

    let invoke_args: Vec<Value> = host
        .calls()
        .into_iter()
        .filter(|(m, _)| m == "invoke")
        .map(|(_, v)| v)
        .collect();
    assert_eq!(invoke_args, vec![Value::Null, Value::Null]);
}

// ============================================================================
// 2. Manifest Validation & Zero Idle Polling
// ============================================================================

#[test]
fn notifications_manifest_and_zero_idle_timers() {
    let manifest = ExtensionManifest::from_file(&ext_dir(NOTIF_EXT_ID).join("manifest.toml"))
        .expect("manifest valid");
    assert_eq!(manifest.id, NOTIF_EXT_ID);
    assert_eq!(manifest.name, "Notifications");
    assert_eq!(manifest.version, "1.0.0");
    assert!(manifest.has_kind(ExtensionKind::BarWidget));
    assert!(manifest.has_kind(ExtensionKind::Panel));
    assert!(manifest.has_capability(Capability::Notifications));
    assert!(manifest.has_capability(Capability::Ui));
    assert!(manifest.has_capability(Capability::Ipc));
    assert!(
        !manifest.has_capability(Capability::Timer),
        "runeshell.notifications must NOT request timer capability (zero idle polling)"
    );
    assert_eq!(
        manifest.defaults.get("showUnreadCount"),
        Some(&json!(false))
    );
    assert_eq!(manifest.defaults.get("groupByApp"), Some(&json!(true)));
    let schema_keys: Vec<&str> = manifest
        .settings_schema
        .iter()
        .map(|f| f.key.as_str())
        .collect();
    assert_eq!(schema_keys, vec!["showUnreadCount", "groupByApp"]);
    for f in &manifest.settings_schema {
        assert_eq!(f.kind, SettingFieldKind::Bool);
    }

    let host = MockNotificationsHost::new_populated();
    let _mgr = load_extension(host.clone(), NOTIF_EXT_ID);
    host.with_state(|s| {
        assert!(
            s.timers_scheduled.is_empty(),
            "runeshell.notifications must schedule zero idle timers"
        );
    });
}

// ============================================================================
// 3. Bar Widget States & Click Interactions
// ============================================================================

#[test]
fn bar_widget_renders_empty_unread_count_dnd_and_clicks() {
    let host = MockNotificationsHost::new_empty();
    let mut mgr = load_extension(host.clone(), NOTIF_EXT_ID);
    let ctx = MonitorCtx {
        monitor_name: "DP-1".to_owned(),
        ..MonitorCtx::default()
    };

    // Empty / caught-up state
    let bar_empty = mgr.render_bar(NOTIF_EXT_ID, &ctx).expect("bar node");
    match find_by_key(&bar_empty, "notif_bar_btn") {
        Some(ViewNode::BarIconButton {
            glyph,
            label,
            slot,
            active,
            color,
            props,
            ..
        }) => {
            assert_eq!(glyph.as_deref(), Some("󰂚"));
            assert_eq!(*label, None);
            assert_eq!(*slot, BarSlotKind::Status);
            assert!(!*active);
            assert_eq!(*color, None);
            assert_eq!(
                props.events.tooltip.as_deref(),
                Some("Notifications · All caught up")
            );
            assert_eq!(
                props.events.on_press.as_ref().map(|a| a.handler.as_str()),
                Some("toggle_panel")
            );
            assert_eq!(
                props
                    .events
                    .on_secondary_press
                    .as_ref()
                    .map(|a| a.handler.as_str()),
                Some("toggle_dnd")
            );
            assert_eq!(
                props
                    .events
                    .on_middle_press
                    .as_ref()
                    .map(|a| a.handler.as_str()),
                Some("toggle_dnd")
            );
        }
        other => panic!("expected notif_bar_btn, got {other:?}"),
    }

    // Populated unread state (default showUnreadCount = false -> subtle dot "•")
    let host = MockNotificationsHost::new_populated();
    let mut mgr = load_extension(host.clone(), NOTIF_EXT_ID);
    let bar_unread = mgr.render_bar(NOTIF_EXT_ID, &ctx).expect("bar unread");
    match find_by_key(&bar_unread, "notif_bar_btn") {
        Some(ViewNode::BarIconButton {
            glyph,
            label,
            color,
            props,
            ..
        }) => {
            assert_eq!(glyph.as_deref(), Some("󰂚"));
            assert_eq!(label.as_deref(), Some("•"));
            assert_eq!(color.as_deref(), Some("accent"));
            assert_eq!(
                props.events.tooltip.as_deref(),
                Some("Notifications · 2 unread")
            );
        }
        other => panic!("expected unread notif_bar_btn, got {other:?}"),
    }

    // Enable showUnreadCount -> shows numeric count "2"
    mgr.on_config_changed(NOTIF_EXT_ID, json!({ "showUnreadCount": true }))
        .expect("config changed");
    let bar_count = mgr.render_bar(NOTIF_EXT_ID, &ctx).expect("bar count");
    match find_by_key(&bar_count, "notif_bar_btn") {
        Some(ViewNode::BarIconButton { label, .. }) => {
            assert_eq!(label.as_deref(), Some("2"));
        }
        other => panic!("expected count notif_bar_btn, got {other:?}"),
    }

    // Right-click / middle-click action (`toggle_dnd`) enables DND immediately
    mgr.on_action(NOTIF_EXT_ID, "toggle_dnd", Value::Null)
        .expect("toggle_dnd");
    let bar_dnd = mgr.render_bar(NOTIF_EXT_ID, &ctx).expect("bar dnd");
    match find_by_key(&bar_dnd, "notif_bar_btn") {
        Some(ViewNode::BarIconButton {
            glyph,
            active,
            color,
            props,
            ..
        }) => {
            assert_eq!(glyph.as_deref(), Some("󰂛"));
            assert!(*active);
            assert_eq!(color.as_deref(), Some("urgent"));
            assert_eq!(
                props.events.tooltip.as_deref(),
                Some("Do Not Disturb: On (2 unread)")
            );
        }
        other => panic!("expected DND notif_bar_btn, got {other:?}"),
    }

    // Left-click (`toggle_panel`) toggles panel AND marks all read
    host.clear_calls();
    host.clear_ui_commands();
    mgr.on_action(NOTIF_EXT_ID, "toggle_panel", json!({ "monitor": "DP-1" }))
        .expect("toggle_panel");
    assert!(host.ui_commands().iter().any(|cmd| matches!(
        cmd,
        UiCommand::TogglePanel { panel_id, monitor }
            if panel_id.as_deref() == Some(NOTIF_EXT_ID) && monitor.as_deref() == Some("DP-1")
    )));
    assert!(
        host.calls().iter().any(|(m, _)| m == "mark_all_read"),
        "opening panel must call shell.notifications.mark_all_read()"
    );
    let bar_after_open = mgr.render_bar(NOTIF_EXT_ID, &ctx).expect("bar after open");
    match find_by_key(&bar_after_open, "notif_bar_btn") {
        Some(ViewNode::BarIconButton { label, props, .. }) => {
            assert_eq!(*label, None);
            assert_eq!(props.events.tooltip.as_deref(), Some("Do Not Disturb: On"));
        }
        other => panic!("expected cleared badge after mark_all_read, got {other:?}"),
    }
}

// ============================================================================
// 4. Notification Center Panel Layout, Modes, Grouping & Empty/Standby States
// ============================================================================

#[test]
fn panel_layout_hygiene_grouping_filters_and_standby_banner() {
    let host = MockNotificationsHost::new_populated();
    let mut mgr = load_extension(host.clone(), NOTIF_EXT_ID);
    let pctx = PanelCtx {
        monitor_name: "DP-1".to_owned(),
        panel_id: Some(NOTIF_EXT_ID.to_owned()),
        width: 352.0,
        max_height: 560.0,
        font_scale: 1.0,
        reduce_motion: false,
    };

    let tree = mgr.render_panel(NOTIF_EXT_ID, &pctx).expect("panel tree");

    // Root layout hygiene: NO outer padding, exact inner_width
    let root = find_by_key(&tree, "notif_panel_root").expect("panel root");
    assert_eq!(node_props(root).style.padding, None);
    assert_eq!(node_props(root).style.width, Some(352.0));

    // Scroll container geometry: inner_width, max_height = 560 - 164 = 396 (when owned_dbus = true),
    // clip = true, padding right=16 bottom=4
    let scroll = find_by_key(&tree, "notif_panel_scroll").expect("panel scroll");
    let sp = &node_props(scroll).style;
    assert_eq!(sp.width, Some(352.0));
    assert_eq!(sp.max_height, Some(396.0));
    assert!(sp.clip);
    let pad = sp.padding.expect("scroll padding");
    assert_eq!(pad.right, 16.0);
    assert_eq!(pad.bottom, 4.0);

    // Every flex-1 col inside the panel must set min_width = Some(0.0)
    let mut all_nodes = Vec::new();
    walk_nodes(&tree, &mut all_nodes);
    for node in &all_nodes {
        if let ViewNode::Col { props, .. } = node
            && props.style.flex == Some(1.0)
        {
            assert_eq!(
                props.style.min_width,
                Some(0.0),
                "flex-1 column {:?} must set min_width = 0",
                props.events.key
            );
        }
    }

    // Hero controls: title, subtitle ("3 recent"), Clear button, compact DND toggle (width=44, gap=0, label="")
    assert!(find_by_key(&tree, "notif_clear_btn").is_some());
    match find_by_key(&tree, "notif_dnd_toggle") {
        Some(ViewNode::Toggle {
            label,
            checked,
            props,
            ..
        }) => {
            assert_eq!(label, "");
            assert!(!*checked);
            assert_eq!(props.style.width, Some(44.0));
            assert_eq!(props.style.gap, Some(0.0));
            assert_eq!(
                props.events.tooltip.as_deref(),
                Some("Toggle Do Not Disturb")
            );
        }
        other => panic!("expected compact DND toggle, got {other:?}"),
    }

    // Default mode is "grouped" (groupByApp = true): 2 app groups ("discord", "github.com")
    match find_by_key(&tree, "notif_view_filter") {
        Some(ViewNode::Segmented { selected, .. }) => {
            assert_eq!(selected.as_deref(), Some("grouped"));
        }
        other => panic!("expected segmented filter, got {other:?}"),
    }
    assert!(find_by_key(&tree, "notif_group_header:discord").is_some());
    assert!(find_by_key(&tree, "notif_group_header:github.com").is_some());
    assert_eq!(collect_keys_with_prefix(&tree, "notif_card:").len(), 3);

    // Card width == inner_width - 16 == 336; inner_card_w == 336 - 22 == 314
    let card3 = find_by_key(&tree, "notif_card:3").expect("card 3");
    assert_eq!(node_props(card3).style.width, Some(336.0));
    let meta3 = find_by_key(&tree, "notif_card_meta:3").expect("card meta 3");
    assert_eq!(node_props(meta3).style.width, Some(314.0));

    // Compact dismiss buttons use icon "󰅖" with zero padding/gap so they never clip at 24×24
    for btn_key in ["notif_remove:3", "notif_group_dismiss:discord"] {
        match find_by_key(&tree, btn_key) {
            Some(ViewNode::Button {
                label, icon, props, ..
            }) => {
                assert_eq!(label, "", "{btn_key} should use icon-only dismiss");
                assert_eq!(icon.as_deref(), Some("󰅖"));
                assert_eq!(props.style.width, Some(24.0));
                assert_eq!(props.style.height, Some(24.0));
                assert_eq!(props.style.padding, Some(EdgeInsets::all(0.0)));
                assert_eq!(props.style.gap, Some(0.0));
            }
            other => panic!("expected icon-only dismiss button {btn_key}, got {other:?}"),
        }
    }

    // Live action buttons present (excluding "default"), clipped & bounded inside inner_card_w (314)
    let actions_row = find_by_key(&tree, "notif_actions:3").expect("actions row 3");
    assert_eq!(node_props(actions_row).style.width, Some(314.0));
    assert!(node_props(actions_row).style.clip);
    for act_key in ["notif_action:3:reply", "notif_action:3:mark_read"] {
        let btn = find_by_key(&tree, act_key).expect(act_key);
        let style = &node_props(btn).style;
        assert_eq!(style.flex, Some(1.0));
        assert_eq!(style.min_width, Some(0.0));
        assert_eq!(style.max_width, Some(154.0));
        assert!(style.ellipsize);
    }
    assert!(find_by_key(&tree, "notif_action:3:default").is_none());

    // Collapsing "discord" group hides its 2 cards while keeping "github.com" card visible
    mgr.on_action(NOTIF_EXT_ID, "toggle_group", json!({ "group": "discord" }))
        .expect("collapse discord");
    let collapsed_tree = mgr.render_panel(NOTIF_EXT_ID, &pctx).expect("collapsed");
    assert!(find_by_key(&collapsed_tree, "notif_card:3").is_none());
    assert!(find_by_key(&collapsed_tree, "notif_card:1").is_none());
    assert!(find_by_key(&collapsed_tree, "notif_card:2").is_some());

    // Re-expand "discord" group
    mgr.on_action(NOTIF_EXT_ID, "toggle_group", json!({ "group": "discord" }))
        .expect("expand discord");
    let expanded_tree = mgr.render_panel(NOTIF_EXT_ID, &pctx).expect("expanded");
    assert_eq!(
        collect_keys_with_prefix(&expanded_tree, "notif_card:").len(),
        3
    );

    // Switch to "all" view -> chronological flat list, no group headers
    mgr.on_action(NOTIF_EXT_ID, "set_view_mode", json!({ "value": "all" }))
        .expect("set all");
    let all_tree = mgr.render_panel(NOTIF_EXT_ID, &pctx).expect("all view");
    assert!(collect_keys_with_prefix(&all_tree, "notif_group_header:").is_empty());
    assert_eq!(
        collect_keys_with_prefix(&all_tree, "notif_card:"),
        vec!["notif_card:3", "notif_card:2", "notif_card:1"]
    );

    // Switch to "unread" view -> only unread cards (3 and 2)
    mgr.on_action(NOTIF_EXT_ID, "set_view_mode", json!({ "value": "unread" }))
        .expect("set unread");
    let unread_tree = mgr.render_panel(NOTIF_EXT_ID, &pctx).expect("unread view");
    assert_eq!(
        collect_keys_with_prefix(&unread_tree, "notif_card:"),
        vec!["notif_card:3", "notif_card:2"]
    );

    // Standby banner hidden when owned_dbus == true, visible when owned_dbus == false
    assert!(find_by_key(&unread_tree, "notif_standby_banner").is_none());
    host.with_state(|s| {
        s.owned_dbus = false;
        s.owner_name = Some("mako".to_owned());
    });
    let dirty = mgr.on_event("notifications.changed", host.snapshot_payload());
    assert!(dirty.iter().any(|id| id == NOTIF_EXT_ID));
    let standby_tree = mgr.render_panel(NOTIF_EXT_ID, &pctx).expect("standby tree");
    // Standby banner reserves extra chrome height: 560 - 216 = 344
    let standby_scroll = find_by_key(&standby_tree, "notif_panel_scroll").expect("standby scroll");
    assert_eq!(node_props(standby_scroll).style.max_height, Some(344.0));
    let banner = find_by_key(&standby_tree, "notif_standby_banner").expect("standby banner");
    let banner_texts = collect_all_texts(banner);
    assert!(
        banner_texts
            .iter()
            .any(|t| t.contains("mako") && t.contains("org.freedesktop.Notifications")),
        "expected standby banner mentioning owner 'mako', got: {banner_texts:?}"
    );
}

#[test]
fn panel_linear_trim_handles_large_whitespace_within_interrupt_budget() {
    let host = MockNotificationsHost::new_empty();
    let spaces = " ".repeat(16 * 1024);
    host.with_state(|s| {
        s.history.push(MockNotifItem {
            id: 77,
            app_name: format!("{spaces}ChatApp{spaces}"),
            source_origin: None,
            summary: format!("{spaces}Hello world{spaces}"),
            body_plain: format!("{spaces}Body line with lots of padding{spaces}"),
            urgency: "normal".to_owned(),
            actions: Vec::new(),
            created_at_ms: 1_700_000_000_000,
            read: false,
            silenced: false,
            is_active: true,
        });
    });
    let mut mgr = load_extension(host, NOTIF_EXT_ID);
    let tree = mgr
        .render_panel(NOTIF_EXT_ID, &PanelCtx::default())
        .expect("whitespace-heavy panel must render within 50ms Luau interrupt budget");
    let texts = collect_all_texts(&tree);
    assert!(texts.iter().any(|t| t == "Hello world"));
    assert!(texts.iter().any(|t| t == "Body line with lots of padding"));
}

#[test]
fn panel_defaults_to_all_when_group_by_app_is_false() {
    let host = MockNotificationsHost::new_populated();
    host.with_state(|s| {
        s.configs
            .insert(NOTIF_EXT_ID.to_owned(), json!({ "groupByApp": false }));
    });
    let mut mgr = load_extension(host, NOTIF_EXT_ID);
    let tree = mgr
        .render_panel(NOTIF_EXT_ID, &PanelCtx::default())
        .expect("panel");
    match find_by_key(&tree, "notif_view_filter") {
        Some(ViewNode::Segmented { selected, .. }) => {
            assert_eq!(selected.as_deref(), Some("all"));
        }
        other => panic!("expected segmented filter in 'all' mode, got {other:?}"),
    }
    assert!(collect_keys_with_prefix(&tree, "notif_group_header:").is_empty());
}

// ============================================================================
// 5. Panel Actions, Empty State, IPC & No-Op Event Suppression
// ============================================================================

#[test]
fn panel_actions_empty_state_and_settings_shortcut() {
    let host = MockNotificationsHost::new_populated();
    let mut mgr = load_extension(host.clone(), NOTIF_EXT_ID);
    let pctx = PanelCtx::default();

    // Invoke notification card
    host.clear_calls();
    mgr.on_action(NOTIF_EXT_ID, "invoke_notification", json!({ "id": 3 }))
        .expect("invoke");
    assert!(
        host.calls()
            .iter()
            .any(|(m, p)| m == "invoke" && *p == json!(3))
    );

    // Invoke specific action button
    host.clear_calls();
    mgr.on_action(
        NOTIF_EXT_ID,
        "invoke_action",
        json!({ "id": 3, "key": "reply" }),
    )
    .expect("invoke_action");
    assert!(
        host.calls()
            .iter()
            .any(|(m, p)| m == "invoke_action" && *p == json!({ "id": 3, "key": "reply" }))
    );

    // Mute app
    host.clear_calls();
    mgr.on_action(
        NOTIF_EXT_ID,
        "toggle_app_muted",
        json!({ "app_name": "Discord", "muted": true }),
    )
    .expect("mute app");
    assert!(host.calls().iter().any(|(m, p)| {
        m == "set_app_muted" && *p == json!({ "app_name": "Discord", "muted": true })
    }));

    // Dismiss an entire app group
    host.clear_calls();
    mgr.on_action(
        NOTIF_EXT_ID,
        "dismiss_group",
        json!({ "group": "discord", "ids": [3, 1] }),
    )
    .expect("dismiss group");
    let removed_ids: Vec<Value> = host
        .calls()
        .into_iter()
        .filter(|(m, _)| m == "remove_history")
        .map(|(_, p)| p)
        .collect();
    assert_eq!(removed_ids, vec![json!(3), json!(1)]);

    // Remove remaining single entry -> empty state appears
    mgr.on_action(NOTIF_EXT_ID, "remove_history", json!({ "id": 2 }))
        .expect("remove id 2");
    let empty_tree = mgr.render_panel(NOTIF_EXT_ID, &pctx).expect("empty panel");
    assert!(find_by_key(&empty_tree, "notif_empty_state").is_some());
    assert!(find_by_key(&empty_tree, "notif_clear_btn").is_none());
    assert!(find_by_key(&empty_tree, "notif_view_filter").is_none());
    let texts = collect_all_texts(&empty_tree);
    assert!(texts.iter().any(|t| t == "All caught up"));

    // Send test button creates a notification and exits empty state
    host.clear_calls();
    mgr.on_action(NOTIF_EXT_ID, "send_test", Value::Null)
        .expect("send_test");
    assert!(host.calls().iter().any(|(m, _)| m == "send_test"));
    let after_test = mgr.render_panel(NOTIF_EXT_ID, &pctx).expect("after test");
    assert!(find_by_key(&after_test, "notif_empty_state").is_none());
    assert!(find_by_key(&after_test, "notif_card:100").is_some());

    // Clear history returns to empty state; enable DND -> empty state says "Do Not Disturb is enabled"
    mgr.on_action(NOTIF_EXT_ID, "clear_history", Value::Null)
        .expect("clear");
    mgr.on_action(NOTIF_EXT_ID, "toggle_dnd", json!({ "checked": true }))
        .expect("dnd on");
    let dnd_empty = mgr.render_panel(NOTIF_EXT_ID, &pctx).expect("dnd empty");
    let dnd_texts = collect_all_texts(&dnd_empty);
    assert!(dnd_texts.iter().any(|t| t == "Do Not Disturb is enabled"));

    // Footer "Notification settings" ghost button dispatches open_settings("notifications")
    match find_by_key(&dnd_empty, "notif_settings_btn") {
        Some(ViewNode::Button { label, variant, .. }) => {
            assert_eq!(label, "Notification settings");
            assert_eq!(*variant, ButtonVariant::Ghost);
        }
        other => panic!("expected notif_settings_btn, got {other:?}"),
    }
    host.clear_ui_commands();
    mgr.on_action(NOTIF_EXT_ID, "open_settings", Value::Null)
        .expect("open_settings");
    assert!(host.ui_commands().iter().any(|cmd| matches!(
        cmd,
        UiCommand::Custom { name, payload }
            if name == "open_settings" && payload == &json!({ "page": "notifications" })
    )));

    // Escape key closes panel
    host.clear_ui_commands();
    mgr.on_action(NOTIF_EXT_ID, "panel_key", json!({ "key": "Escape" }))
        .expect("escape");
    assert!(host.ui_commands().iter().any(|cmd| matches!(
        cmd,
        UiCommand::ClosePanel { panel_id } if panel_id.as_deref() == Some(NOTIF_EXT_ID)
    )));
}

#[test]
fn ipc_commands_and_noop_event_suppression() {
    let host = MockNotificationsHost::new_populated();
    let mut mgr = load_extension(host.clone(), NOTIF_EXT_ID);

    // No-op identical snapshot returns empty dirty list (suppresses redundant redraws)
    let snap = host.snapshot_payload();
    assert!(
        mgr.on_event("notifications.changed", snap.clone())
            .is_empty(),
        "identical notifications.changed payload must return false"
    );
    // Unrelated topic returns empty dirty list
    assert!(
        mgr.on_event("unrelated.topic", json!({ "x": 1 }))
            .is_empty()
    );

    // Mutated snapshot returns NOTIF_EXT_ID as dirty
    host.with_state(|s| s.dnd = true);
    let snap_dnd = host.snapshot_payload();
    assert_eq!(
        mgr.on_event("notifications.changed", snap_dnd.clone()),
        vec![NOTIF_EXT_ID.to_owned()],
        "changed notifications.changed payload must return true"
    );
    // Repeating the same mutated snapshot returns empty dirty list again
    assert!(
        mgr.on_event("notifications.changed", snap_dnd).is_empty(),
        "repeat notifications.changed payload must return false"
    );

    // IPC: ping
    assert_eq!(
        mgr.on_ipc(NOTIF_EXT_ID, "ping", vec![]).expect("ping"),
        json!({ "ok": true, "pong": true })
    );

    // IPC: status
    let status = mgr.on_ipc(NOTIF_EXT_ID, "status", vec![]).expect("status");
    assert_eq!(status.get("ok"), Some(&json!(true)));
    assert_eq!(status.get("dnd"), Some(&json!(true)));
    assert_eq!(status.get("history_count"), Some(&json!(3)));
    assert_eq!(status.get("active_count"), Some(&json!(2)));

    // IPC: toggle_dnd
    let toggled = mgr
        .on_ipc(NOTIF_EXT_ID, "toggle_dnd", vec![])
        .expect("toggle_dnd");
    assert_eq!(toggled, json!({ "ok": true, "dnd": false }));

    // IPC: open / close / toggle
    let opened = mgr.on_ipc(NOTIF_EXT_ID, "open", vec![]).expect("open");
    assert_eq!(opened, json!({ "ok": true, "open": true }));
    let closed = mgr.on_ipc(NOTIF_EXT_ID, "close", vec![]).expect("close");
    assert_eq!(closed, json!({ "ok": true, "open": false }));
    let toggled_panel = mgr.on_ipc(NOTIF_EXT_ID, "toggle", vec![]).expect("toggle");
    assert_eq!(toggled_panel, json!({ "ok": true, "open": true }));

    // IPC: dismiss specific ID & dismiss_all
    let dismissed = mgr
        .on_ipc(NOTIF_EXT_ID, "dismiss", vec![json!(3)])
        .expect("dismiss 3");
    assert_eq!(dismissed, json!({ "ok": true, "dismissed": true }));
    let dismissed_all = mgr
        .on_ipc(NOTIF_EXT_ID, "dismiss_all", vec![])
        .expect("dismiss_all");
    assert_eq!(dismissed_all, json!({ "ok": true, "count": 1 }));

    // IPC: clear
    let cleared = mgr.on_ipc(NOTIF_EXT_ID, "clear", vec![]).expect("clear");
    assert_eq!(cleared, json!({ "ok": true, "history_count": 0 }));

    // IPC: unknown action
    let unknown = mgr
        .on_ipc(NOTIF_EXT_ID, "bogus", vec![])
        .expect("unknown ipc");
    assert_eq!(unknown.get("ok"), Some(&json!(false)));
}

// ============================================================================
// 6. omarchy.indicators/dnd.luau Native `shell.notifications` Migration Test
// ============================================================================

#[test]
fn omarchy_indicators_dnd_uses_shell_notifications_natively() {
    let manifest = ExtensionManifest::from_file(&ext_dir(IND_EXT_ID).join("manifest.toml"))
        .expect("indicators manifest");
    assert!(
        manifest.has_capability(Capability::Notifications),
        "omarchy.indicators manifest must declare 'notifications' capability"
    );

    let host = MockNotificationsHost::new_empty();
    host.with_state(|s| {
        s.dnd = true;
        s.configs.insert(
            IND_EXT_ID.to_owned(),
            json!({ "alwaysShow": true, "items": ["dnd"] }),
        );
    });
    let mut mgr = load_extension(host.clone(), IND_EXT_ID);
    let ctx = MonitorCtx::default();

    // Reads initial DND = true via shell.notifications.is_dnd (service_call/hokum returns Unsupported)
    let bar = mgr.render_bar(IND_EXT_ID, &ctx).expect("indicators bar");
    match find_by_key(&bar, "indicator.dnd") {
        Some(ViewNode::BarIconButton {
            glyph,
            active,
            props,
            ..
        }) => {
            assert_eq!(glyph.as_deref(), Some("󰂛"));
            assert!(*active);
            assert_eq!(props.events.tooltip.as_deref(), Some("Do Not Disturb: On"));
        }
        other => panic!("expected active indicator.dnd, got {other:?}"),
    }
    assert!(host.calls().iter().any(|(m, _)| m == "is_dnd"));

    // Clicking indicator.dnd calls shell.notifications.toggle_dnd -> DND becomes false
    host.clear_calls();
    mgr.on_action(IND_EXT_ID, "indicator_click", json!({ "id": "dnd" }))
        .expect("dnd click");
    assert!(host.calls().iter().any(|(m, _)| m == "toggle_dnd"));
    assert!(!host.with_state(|s| s.dnd));
    let bar_off = mgr
        .render_bar(IND_EXT_ID, &ctx)
        .expect("indicators bar off");
    match find_by_key(&bar_off, "indicator.dnd") {
        Some(ViewNode::BarIconButton { active, props, .. }) => {
            assert!(!*active);
            assert_eq!(props.events.tooltip.as_deref(), Some("Do Not Disturb: Off"));
        }
        other => panic!("expected inactive indicator.dnd, got {other:?}"),
    }

    // Subscribes & reacts to "notifications.changed" events
    let _ = mgr.on_event("notifications.changed", json!({ "dnd": true }));
    let bar_ev = mgr
        .render_bar(IND_EXT_ID, &ctx)
        .expect("indicators bar after event");
    match find_by_key(&bar_ev, "indicator.dnd") {
        Some(ViewNode::BarIconButton { active, .. }) => assert!(*active),
        other => panic!("expected active indicator.dnd after event, got {other:?}"),
    }
}
