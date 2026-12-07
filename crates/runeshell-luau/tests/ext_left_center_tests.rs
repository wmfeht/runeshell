use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use runeshell_luau::{
    Align, BarSlotKind, Capability, EdgeInsets, ExtensionKind, ExtensionManager, ExtensionStatus,
    HostBridge, HostError, HostResult, Justify, MonitorCtx, PanelCtx, ProcessRunOutput,
    ProcessRunRequest, ProcessSpawnRequest, ServiceDomain, SettingFieldKind, TimerSpec, UiCommand,
    ViewNode, XdgPaths,
};
use serde_json::{Value, json};

fn extensions_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("extensions")
}

// ============================================================================
// Rich Stateful MockHostBridge for All 5 Left & Center Extensions
// ============================================================================

struct RichState {
    configs: HashMap<String, Value>,
    files: HashMap<String, Vec<u8>>,
    ui_commands: Vec<(String, UiCommand)>,
    ipc_registered: Vec<(String, String)>,
    timers: Vec<(String, String, TimerSpec)>,
    cancelled_timers: Vec<String>,
    watched_paths: Vec<(String, String, String)>,
    process_runs: Vec<ProcessRunRequest>,
    process_spawns: Vec<ProcessSpawnRequest>,
    service_calls: Vec<(String, ServiceDomain, String, Value)>,

    // Live mock service states
    launcher_visible: bool,
    hyprland_workspaces: Vec<Value>,
    hyprland_monitors: Vec<Value>,
    workspace_layouts: HashMap<i32, String>,

    // Indicator states
    sudo_passwordless: bool,
    login_passwordless: bool,
    screen_recording: bool,
    mic_peak_dbfs: f64,
    gliff_running: bool,
    who_stdout: String,
    reminder_json: String,
    night_light_temp: i32,
    notifications_dnd: bool,
    idle_inhibited: bool,

    // System update state
    updates_available: bool,
}

impl Default for RichState {
    fn default() -> Self {
        let mut workspace_layouts = HashMap::new();
        workspace_layouts.insert(1, "dwindle".to_owned());
        workspace_layouts.insert(2, "scrolling".to_owned());
        workspace_layouts.insert(11, "floating".to_owned());

        let mut files = HashMap::new();
        files.insert(
            "/home/tester/.local/state/omarchy/monitors/workspaces".to_owned(),
            b"0\tDP-1\n1\tHDMI-A-1\n".to_vec(),
        );

        Self {
            configs: HashMap::new(),
            files,
            ui_commands: Vec::new(),
            ipc_registered: Vec::new(),
            timers: Vec::new(),
            cancelled_timers: Vec::new(),
            watched_paths: Vec::new(),
            process_runs: Vec::new(),
            process_spawns: Vec::new(),
            service_calls: Vec::new(),
            launcher_visible: false,
            hyprland_workspaces: vec![
                json!({ "id": 1, "name": "1", "windows": 2, "monitor": "DP-1" }),
                json!({ "id": 2, "name": "2", "windows": 1, "monitor": "DP-1" }),
                json!({ "id": 7, "name": "7", "windows": 3, "monitor": "DP-1" }),
                json!({ "id": 15, "name": "15", "windows": 1, "monitor": "DP-1" }),
                json!({ "id": 11, "name": "11", "windows": 2, "monitor": "HDMI-A-1" }),
                json!({ "id": 20, "name": "20", "windows": 1, "monitor": "HDMI-A-1" }),
            ],
            hyprland_monitors: vec![
                json!({
                    "id": 0, "name": "DP-1", "width": 2560, "height": 1440,
                    "scale": 1.0, "active_workspace_id": 1, "focused": true
                }),
                json!({
                    "id": 1, "name": "HDMI-A-1", "width": 1920, "height": 1080,
                    "scale": 1.0, "active_workspace_id": 11, "focused": false
                }),
            ],
            workspace_layouts,
            sudo_passwordless: false,
            login_passwordless: false,
            screen_recording: false,
            mic_peak_dbfs: -30.0,
            gliff_running: false,
            who_stdout: String::new(),
            reminder_json: r#"{"count":0,"tooltip":""}"#.to_owned(),
            night_light_temp: 6500,
            notifications_dnd: false,
            idle_inhibited: true,
            updates_available: false,
        }
    }
}

struct RichMockHost {
    state: Mutex<RichState>,
}

impl RichMockHost {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(RichState::default()),
        })
    }

    fn with_state<R>(&self, f: impl FnOnce(&mut RichState) -> R) -> R {
        let mut guard = self.state.lock().expect("mock host lock poisoned");
        f(&mut guard)
    }
}

impl HostBridge for RichMockHost {
    fn config_get(&self, ext_id: &str) -> HostResult<Value> {
        let s = self
            .state
            .lock()
            .map_err(|e| HostError::OperationFailed(e.to_string()))?;
        Ok(s.configs.get(ext_id).cloned().unwrap_or_else(|| json!({})))
    }

    fn config_update_self(&self, ext_id: &str, patch: Value) -> HostResult<Value> {
        let mut s = self
            .state
            .lock()
            .map_err(|e| HostError::OperationFailed(e.to_string()))?;
        let entry = s
            .configs
            .entry(ext_id.to_owned())
            .or_insert_with(|| json!({}));
        if let (Some(base), Some(patch_obj)) = (entry.as_object_mut(), patch.as_object()) {
            for (k, v) in patch_obj {
                base.insert(k.clone(), v.clone());
            }
        }
        Ok(entry.clone())
    }

    fn ui_command(&self, ext_id: &str, command: UiCommand) -> HostResult<Value> {
        let mut s = self
            .state
            .lock()
            .map_err(|e| HostError::OperationFailed(e.to_string()))?;
        s.ui_commands.push((ext_id.to_owned(), command));
        Ok(json!({ "ok": true }))
    }

    fn ipc_register(&self, ext_id: &str, target: &str) -> HostResult<()> {
        let mut s = self
            .state
            .lock()
            .map_err(|e| HostError::OperationFailed(e.to_string()))?;
        s.ipc_registered
            .push((ext_id.to_owned(), target.to_owned()));
        Ok(())
    }

    fn timer_schedule(&self, ext_id: &str, spec: TimerSpec) -> HostResult<String> {
        let mut s = self
            .state
            .lock()
            .map_err(|e| HostError::OperationFailed(e.to_string()))?;
        let id = format!("timer-{}", s.timers.len() + 1);
        s.timers.push((ext_id.to_owned(), id.clone(), spec));
        Ok(id)
    }

    fn timer_cancel(&self, _ext_id: &str, timer_id: &str) -> HostResult<bool> {
        let mut s = self
            .state
            .lock()
            .map_err(|e| HostError::OperationFailed(e.to_string()))?;
        s.cancelled_timers.push(timer_id.to_owned());
        Ok(true)
    }

    fn fs_read(&self, _ext_id: &str, path: &str) -> HostResult<String> {
        let s = self
            .state
            .lock()
            .map_err(|e| HostError::OperationFailed(e.to_string()))?;
        let bytes = s
            .files
            .get(path)
            .ok_or_else(|| HostError::NotFound(path.to_owned()))?;
        String::from_utf8(bytes.clone()).map_err(|e| HostError::OperationFailed(e.to_string()))
    }

    fn fs_exists(&self, _ext_id: &str, path: &str) -> HostResult<bool> {
        let s = self
            .state
            .lock()
            .map_err(|e| HostError::OperationFailed(e.to_string()))?;
        Ok(s.files.contains_key(path))
    }

    fn fs_watch(&self, ext_id: &str, path: &str, topic: &str) -> HostResult<String> {
        let mut s = self
            .state
            .lock()
            .map_err(|e| HostError::OperationFailed(e.to_string()))?;
        s.watched_paths
            .push((ext_id.to_owned(), path.to_owned(), topic.to_owned()));
        Ok(format!("watch:{path}"))
    }

    fn xdg_paths(&self) -> HostResult<XdgPaths> {
        Ok(XdgPaths {
            home: "/home/tester".to_owned(),
            config_home: "/home/tester/.config".to_owned(),
            state_home: "/home/tester/.local/state".to_owned(),
            cache_home: "/home/tester/.cache".to_owned(),
            data_home: "/home/tester/.local/share".to_owned(),
            runtime_dir: Some("/run/user/1000".to_owned()),
        })
    }

    fn process_run(
        &self,
        _ext_id: &str,
        request: ProcessRunRequest,
    ) -> HostResult<ProcessRunOutput> {
        let mut s = self
            .state
            .lock()
            .map_err(|e| HostError::OperationFailed(e.to_string()))?;
        s.process_runs.push(request.clone());

        let (exit_code, stdout) = match request.program.as_str() {
            "omarchy-hyprland-workspace-layout-current" => {
                let ws_id: i32 = request
                    .args
                    .first()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(1);
                let layout = s
                    .workspace_layouts
                    .get(&ws_id)
                    .cloned()
                    .unwrap_or_else(|| "dwindle".to_owned());
                (0, format!("{layout}\n"))
            }
            "omarchy-hyprland-workspace-layout-toggle" => {
                let entry = s
                    .workspace_layouts
                    .entry(1)
                    .or_insert_with(|| "dwindle".to_owned());
                *entry = match entry.as_str() {
                    "dwindle" => "scrolling".to_owned(),
                    "scrolling" => "floating".to_owned(),
                    _ => "dwindle".to_owned(),
                };
                (0, String::new())
            }
            "omarchy-sudo-passwordless" => {
                if request.args.iter().any(|a| a == "--disable") {
                    s.sudo_passwordless = false;
                    (0, String::new())
                } else if s.sudo_passwordless {
                    (0, "active\n".to_owned())
                } else {
                    (1, String::new())
                }
            }
            "omarchy-setup-security-passwordless-login" => {
                if s.login_passwordless {
                    (0, "active\n".to_owned())
                } else {
                    (1, String::new())
                }
            }
            "omarchy-capture-screenrecording" => {
                if s.screen_recording {
                    (0, "recording\n".to_owned())
                } else {
                    (1, String::new())
                }
            }
            "pgrep" => {
                if request.args.iter().any(|a| a == "gliff-server") && s.gliff_running {
                    (0, "12345\n".to_owned())
                } else {
                    (1, String::new())
                }
            }
            "who" => (0, s.who_stdout.clone()),
            "omarchy-reminder" => (0, s.reminder_json.clone()),
            "hyprctl" => {
                if request.args.first().map(String::as_str) == Some("hyprsunset") {
                    match request.args.get(1).map(String::as_str) {
                        Some("temperature") => {
                            if let Some(val_str) = request.args.get(2)
                                && let Ok(v) = val_str.parse::<i32>()
                            {
                                s.night_light_temp = v;
                                (0, format!("{v}\n"))
                            } else {
                                (0, format!("{}\n", s.night_light_temp))
                            }
                        }
                        Some("identity") => {
                            s.night_light_temp = 6500;
                            (0, "ok\n".to_owned())
                        }
                        _ => (0, String::new()),
                    }
                } else {
                    (0, String::new())
                }
            }
            "omarchy-update-available" => {
                if s.updates_available {
                    (0, "5\n".to_owned())
                } else {
                    (1, String::new())
                }
            }
            _ => (0, String::new()),
        };

        Ok(ProcessRunOutput {
            exit_code,
            stdout,
            stderr: String::new(),
            timed_out: false,
        })
    }

    fn process_spawn(&self, _ext_id: &str, request: ProcessSpawnRequest) -> HostResult<u32> {
        let mut s = self
            .state
            .lock()
            .map_err(|e| HostError::OperationFailed(e.to_string()))?;
        s.process_spawns.push(request);
        Ok(9001)
    }

    fn service_call(
        &self,
        ext_id: &str,
        domain: ServiceDomain,
        method: &str,
        params: Value,
    ) -> HostResult<Value> {
        let mut s = self
            .state
            .lock()
            .map_err(|e| HostError::OperationFailed(e.to_string()))?;
        s.service_calls
            .push((ext_id.to_owned(), domain, method.to_owned(), params.clone()));

        match (domain, method) {
            (ServiceDomain::Launcher, "is_visible") => Ok(Value::Bool(s.launcher_visible)),
            (ServiceDomain::Launcher, "toggle") => {
                s.launcher_visible = !s.launcher_visible;
                Ok(Value::Bool(s.launcher_visible))
            }
            (ServiceDomain::Hyprland, "workspaces") => {
                Ok(Value::Array(s.hyprland_workspaces.clone()))
            }
            (ServiceDomain::Hyprland, "monitors") => Ok(Value::Array(s.hyprland_monitors.clone())),
            (ServiceDomain::Hyprland, "dispatch") => {
                if let Some(arr) = params.as_array()
                    && arr.first().and_then(Value::as_str) == Some("workspace")
                    && let Some(target_id) = arr
                        .get(1)
                        .and_then(Value::as_str)
                        .and_then(|v| v.parse::<i32>().ok())
                {
                    // Update active_workspace_id on matching monitor
                    let target_mon = if (11..=20).contains(&target_id) && target_id != 15 {
                        "HDMI-A-1"
                    } else {
                        "DP-1"
                    };
                    for mon in &mut s.hyprland_monitors {
                        if mon.get("name").and_then(Value::as_str) == Some(target_mon)
                            && let Some(obj) = mon.as_object_mut()
                        {
                            obj.insert("active_workspace_id".to_owned(), json!(target_id));
                        }
                    }
                }
                Ok(json!({ "ok": true }))
            }
            (ServiceDomain::Hyprland, "eval") => Ok(json!({ "ok": true })),
            (ServiceDomain::Idle, "is_inhibited") => Ok(Value::Bool(s.idle_inhibited)),
            (ServiceDomain::Idle, "toggle") => {
                s.idle_inhibited = !s.idle_inhibited;
                Ok(Value::Bool(s.idle_inhibited))
            }
            (ServiceDomain::Idle, "set_inhibited") => {
                if let Some(flag) = params.as_bool() {
                    s.idle_inhibited = flag;
                }
                Ok(Value::Bool(s.idle_inhibited))
            }
            (ServiceDomain::PipeWire, "peak_level") => {
                let norm = ((s.mic_peak_dbfs + 45.0) / 30.0).clamp(0.0, 1.0);
                Ok(json!({
                    "active": s.screen_recording && norm > 0.0,
                    "dbfs": s.mic_peak_dbfs,
                    "normalized": norm
                }))
            }
            _ => Ok(Value::Null),
        }
    }

    fn notifications_is_dnd(&self, _ext_id: &str) -> HostResult<bool> {
        Ok(self.state.lock().expect("lock").notifications_dnd)
    }

    fn notifications_toggle_dnd(&self, _ext_id: &str) -> HostResult<bool> {
        let mut s = self.state.lock().expect("lock");
        s.notifications_dnd = !s.notifications_dnd;
        Ok(s.notifications_dnd)
    }
}

// ============================================================================
// ViewNode Tree Inspection Helpers
// ============================================================================

fn collect_nodes<'a>(node: &'a ViewNode, out: &mut Vec<&'a ViewNode>) {
    out.push(node);
    match node {
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. }
        | ViewNode::Box { children, .. } => {
            for child in children {
                collect_nodes(child, out);
            }
        }
        ViewNode::PanelHero { trailing, .. } | ViewNode::SectionHeader { trailing, .. } => {
            if let Some(t) = trailing {
                collect_nodes(t, out);
            }
        }
        _ => {}
    }
}

fn find_by_key<'a>(root: &'a ViewNode, key: &str) -> Option<&'a ViewNode> {
    let mut all = Vec::new();
    collect_nodes(root, &mut all);
    all.into_iter().find(|n| node_key(n) == Some(key))
}

fn node_key(node: &ViewNode) -> Option<&str> {
    let events = match node {
        ViewNode::Row { props, .. }
        | ViewNode::Col { props, .. }
        | ViewNode::Stack { props, .. }
        | ViewNode::Spacer { props, .. }
        | ViewNode::Scroll { props, .. }
        | ViewNode::Grid { props, .. }
        | ViewNode::Box { props, .. }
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
        | ViewNode::Canvas { props, .. } => &props.events,
    };
    events.key.as_deref()
}

fn collect_all_text(node: &ViewNode) -> Vec<String> {
    let mut all = Vec::new();
    collect_nodes(node, &mut all);
    all.into_iter()
        .filter_map(|n| match n {
            ViewNode::Text { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

fn load_all_extensions(host: Arc<RichMockHost>) -> ExtensionManager {
    let mut mgr = ExtensionManager::with_dirs(host, Some(extensions_dir()), None);
    let errs = mgr.discover_and_load();
    assert!(
        errs.is_empty(),
        "expected zero extension load errors, got: {errs:?}"
    );
    mgr
}

// ============================================================================
// 1. Discovery, Manifest & Settings Schema Validation
// ============================================================================

#[test]
fn discover_and_validate_all_five_left_center_extensions() {
    let host = RichMockHost::new();
    let mgr = load_all_extensions(host);

    for ext_id in [
        "local.omarchy-startmenu",
        "omarchy.workspaces",
        "omarchy.clock",
        "omarchy.indicators",
        "omarchy.system-update",
    ] {
        assert_eq!(
            mgr.extension_status(ext_id),
            Some(&ExtensionStatus::Active),
            "extension '{ext_id}' should be Active"
        );
    }

    // Verify omarchy.clock manifest & settings_schema
    let clock_manifest = mgr
        .extension_manifest("omarchy.clock")
        .expect("omarchy.clock manifest missing");
    assert!(clock_manifest.has_kind(ExtensionKind::BarWidget));
    assert!(clock_manifest.has_kind(ExtensionKind::Panel));
    assert_eq!(
        clock_manifest.defaults.get("format"),
        Some(&json!("dddd HH:mm"))
    );
    assert_eq!(
        clock_manifest.defaults.get("formatAlt"),
        Some(&json!("d MMMM 'W'ww yyyy"))
    );
    assert_eq!(
        clock_manifest.defaults.get("verticalFormat"),
        Some(&json!("HH\nmm"))
    );
    assert_eq!(
        clock_manifest.defaults.get("weekStartDay"),
        Some(&json!("monday"))
    );
    assert_eq!(clock_manifest.defaults.get("birthYear"), Some(&json!(0)));
    assert_eq!(
        clock_manifest.defaults.get("lifeExpectancy"),
        Some(&json!(90))
    );

    let keys: Vec<&str> = clock_manifest
        .settings_schema
        .iter()
        .map(|f| f.key.as_str())
        .collect();
    assert_eq!(
        keys,
        vec![
            "format",
            "formatAlt",
            "verticalFormat",
            "verticalFormatAlt",
            "weekStartDay",
            "birthYear",
            "lifeExpectancy"
        ]
    );

    let week_field = clock_manifest
        .settings_schema
        .iter()
        .find(|f| f.key == "weekStartDay")
        .expect("weekStartDay field missing");
    match &week_field.kind {
        SettingFieldKind::Enum { options } => {
            let vals: Vec<&str> = options.iter().map(|o| o.value.as_str()).collect();
            assert_eq!(vals, vec!["monday", "sunday"]);
        }
        other => panic!("expected Enum for weekStartDay, got {other:?}"),
    }

    let birth_field = clock_manifest
        .settings_schema
        .iter()
        .find(|f| f.key == "birthYear")
        .expect("birthYear field missing");
    assert_eq!(
        birth_field.kind,
        SettingFieldKind::Int {
            min: Some(0),
            max: Some(2100),
            step: Some(1),
            unit: None,
        }
    );

    let life_field = clock_manifest
        .settings_schema
        .iter()
        .find(|f| f.key == "lifeExpectancy")
        .expect("lifeExpectancy field missing");
    assert_eq!(
        life_field.kind,
        SettingFieldKind::Int {
            min: Some(1),
            max: Some(150),
            step: Some(1),
            unit: Some("years".to_owned()),
        }
    );

    // Verify omarchy.indicators manifest & settings_schema
    let ind_manifest = mgr
        .extension_manifest("omarchy.indicators")
        .expect("omarchy.indicators manifest missing");
    assert_eq!(ind_manifest.defaults.get("alwaysShow"), Some(&json!(false)));
    let default_items = ind_manifest
        .defaults
        .get("items")
        .and_then(Value::as_array)
        .expect("default items array");
    assert_eq!(default_items.len(), 8);
    assert!(ind_manifest.has_capability(Capability::Notifications));
    assert!(ind_manifest.has_capability(Capability::Idle));
    assert!(ind_manifest.has_capability(Capability::PipeWire));
    assert!(ind_manifest.has_capability(Capability::Hyprland));
}

// ============================================================================
// 2. local.omarchy-startmenu (WI-07)
// ============================================================================

#[test]
fn startmenu_trigger_renders_clicks_and_tracks_visibility() {
    let host = RichMockHost::new();
    let mut mgr = load_all_extensions(host.clone());
    let ctx = MonitorCtx::default();

    let node = mgr
        .render_bar("local.omarchy-startmenu", &ctx)
        .expect("startmenu should render bar node");
    match &node {
        ViewNode::BarIconButton {
            glyph,
            font_family,
            slot,
            active,
            props,
            ..
        } => {
            assert_eq!(glyph.as_deref(), Some("\u{e900}"));
            assert_eq!(font_family.as_deref(), Some("omarchy"));
            assert_eq!(*slot, BarSlotKind::Icon);
            assert!(!*active);
            assert_eq!(
                props.events.on_press.as_ref().map(|a| a.handler.as_str()),
                Some("toggle_launcher")
            );
            assert_eq!(
                props
                    .events
                    .on_secondary_press
                    .as_ref()
                    .map(|a| a.handler.as_str()),
                Some("open_terminal")
            );
        }
        other => panic!("expected BarIconButton, got {other:?}"),
    }

    // Left click -> shell.launcher.toggle("root") -> active becomes true
    mgr.on_action("local.omarchy-startmenu", "toggle_launcher", Value::Null)
        .expect("toggle_launcher failed");
    let node_active = mgr
        .render_bar("local.omarchy-startmenu", &ctx)
        .expect("startmenu render after toggle");
    match node_active {
        ViewNode::BarIconButton { active, .. } => assert!(active),
        other => panic!("expected BarIconButton, got {other:?}"),
    }

    host.with_state(|s| {
        assert!(s.service_calls.iter().any(|(_, dom, method, params)| {
            *dom == ServiceDomain::Launcher && method == "toggle" && *params == json!("root")
        }));
    });

    // Right click -> spawn_detached({"xdg-terminal-exec"})
    mgr.on_action("local.omarchy-startmenu", "open_terminal", Value::Null)
        .expect("open_terminal failed");
    host.with_state(|s| {
        assert!(s.process_spawns.iter().any(|req| {
            req.program == "xdg-terminal-exec" && req.detached && req.args.is_empty()
        }));
    });

    // launcher.* event updates visibility back to false
    let notified = mgr.on_event("launcher.visibility", json!({ "visible": false }));
    assert!(notified.contains(&"local.omarchy-startmenu".to_owned()));
    let node_after_event = mgr
        .render_bar("local.omarchy-startmenu", &ctx)
        .expect("startmenu render after event");
    match node_after_event {
        ViewNode::BarIconButton { active, .. } => assert!(!active),
        other => panic!("expected BarIconButton, got {other:?}"),
    }

    // Arbitrary launcher.* topic (e.g. launcher.opened) also works
    let notified2 = mgr.on_event("launcher.opened", Value::Bool(true));
    assert!(notified2.contains(&"local.omarchy-startmenu".to_owned()));
    let node_after_event2 = mgr
        .render_bar("local.omarchy-startmenu", &ctx)
        .expect("startmenu render after launcher.opened");
    match node_after_event2 {
        ViewNode::BarIconButton { active, .. } => assert!(active),
        other => panic!("expected BarIconButton, got {other:?}"),
    }
}

// ============================================================================
// 3. omarchy.workspaces (WI-09)
// ============================================================================

#[test]
fn workspaces_per_monitor_slots_guests_layout_cache_and_wheel() {
    let host = RichMockHost::new();
    let mut mgr = load_all_extensions(host.clone());

    // DP-1 is block 0: slots 1..5 + occupied slot 7 + guest 15 (with 6px separator)
    let dp1_ctx = MonitorCtx {
        monitor_name: "DP-1".to_owned(),
        ..MonitorCtx::default()
    };
    let dp1_node = mgr
        .render_bar("omarchy.workspaces", &dp1_ctx)
        .expect("DP-1 workspaces node");

    // Check active workspace 1 renders dwindle glyph 󱓻
    match find_by_key(&dp1_node, "ws-1") {
        Some(ViewNode::BarIconButton {
            glyph,
            active,
            props,
            ..
        }) => {
            assert!(*active);
            assert_eq!(glyph.as_deref(), Some("󱓻"));
            assert_eq!(
                props.events.on_press.as_ref().map(|a| a.handler.as_str()),
                Some("toggle_layout")
            );
        }
        other => panic!("expected active ws-1 BarIconButton, got {other:?}"),
    }

    // Check occupied inactive workspace 2 has label "2" and opacity 1.0
    match find_by_key(&dp1_node, "ws-2") {
        Some(ViewNode::BarIconButton {
            label,
            active,
            opacity,
            props,
            ..
        }) => {
            assert!(!*active);
            assert_eq!(label.as_deref(), Some("2"));
            assert_eq!(*opacity, Some(1.0));
            assert_eq!(
                props.events.on_press.as_ref().map(|a| a.handler.as_str()),
                Some("focus_workspace")
            );
        }
        other => panic!("expected inactive occupied ws-2, got {other:?}"),
    }

    // Check empty inactive workspace 3 has label "3" and opacity 0.5
    match find_by_key(&dp1_node, "ws-3") {
        Some(ViewNode::BarIconButton {
            label,
            active,
            opacity,
            ..
        }) => {
            assert!(!*active);
            assert_eq!(label.as_deref(), Some("3"));
            assert_eq!(*opacity, Some(0.5));
        }
        other => panic!("expected empty ws-3, got {other:?}"),
    }

    // Occupied slot 7 is shown; unoccupied slot 6 is omitted
    assert!(find_by_key(&dp1_node, "ws-7").is_some());
    assert!(find_by_key(&dp1_node, "ws-6").is_none());

    // Guest workspace 15 is separated by 6px separator
    match find_by_key(&dp1_node, "ws-guest-separator") {
        Some(ViewNode::Box { props, .. }) => {
            assert_eq!(props.style.width, Some(6.0));
        }
        other => panic!("expected 6px ws-guest-separator, got {other:?}"),
    }
    assert!(find_by_key(&dp1_node, "ws-15").is_some());

    // HDMI-A-1 is block 1: slots 11..15 + occupied slot 20 showing label "0", active 11 showing floating 󰔶
    let hdmi_ctx = MonitorCtx {
        monitor_name: "HDMI-A-1".to_owned(),
        ..MonitorCtx::default()
    };
    let hdmi_node = mgr
        .render_bar("omarchy.workspaces", &hdmi_ctx)
        .expect("HDMI-A-1 workspaces node");
    match find_by_key(&hdmi_node, "ws-11") {
        Some(ViewNode::BarIconButton { glyph, active, .. }) => {
            assert!(*active);
            assert_eq!(glyph.as_deref(), Some("󰔶"));
        }
        other => panic!("expected active ws-11 floating glyph, got {other:?}"),
    }
    match find_by_key(&hdmi_node, "ws-20") {
        Some(ViewNode::BarIconButton { label, opacity, .. }) => {
            assert_eq!(label.as_deref(), Some("0"));
            assert_eq!(*opacity, Some(1.0));
        }
        other => panic!("expected slot 10 (ws-20) label '0', got {other:?}"),
    }

    // Verify layout query is cached (invalidating render cache does NOT re-run layout command)
    let runs_before = host.with_state(|s| {
        s.process_runs
            .iter()
            .filter(|r| r.program == "omarchy-hyprland-workspace-layout-current")
            .count()
    });
    mgr.invalidate_render_cache("omarchy.workspaces");
    let _ = mgr.render_bar("omarchy.workspaces", &dp1_ctx);
    let runs_after = host.with_state(|s| {
        s.process_runs
            .iter()
            .filter(|r| r.program == "omarchy-hyprland-workspace-layout-current")
            .count()
    });
    assert_eq!(
        runs_before, runs_after,
        "layout lookup for ws-1 should be cached"
    );

    // Clicking active workspace toggles layout (dwindle -> scrolling 󰝥)
    mgr.on_action(
        "omarchy.workspaces",
        "toggle_layout",
        json!({ "id": 1, "monitor": "DP-1" }),
    )
    .expect("toggle_layout failed");
    let dp1_after_toggle = mgr
        .render_bar("omarchy.workspaces", &dp1_ctx)
        .expect("DP-1 render after toggle");
    match find_by_key(&dp1_after_toggle, "ws-1") {
        Some(ViewNode::BarIconButton { glyph, .. }) => {
            assert_eq!(glyph.as_deref(), Some("󰝥"));
        }
        other => panic!("expected scrolling glyph after toggle, got {other:?}"),
    }

    // Wheel negative on first workspace (ws-1) is clamped (no wrap to ws-15!)
    mgr.on_action(
        "omarchy.workspaces",
        "wheel_step",
        json!({ "monitor": "DP-1", "delta_y": -1 }),
    )
    .expect("wheel_step clamp failed");
    let dp1_clamped = mgr
        .render_bar("omarchy.workspaces", &dp1_ctx)
        .expect("DP-1 clamped render");
    match find_by_key(&dp1_clamped, "ws-1") {
        Some(ViewNode::BarIconButton { active, .. }) => {
            assert!(*active, "wheel down at index 1 must clamp without wrapping");
        }
        other => panic!("expected ws-1 still active, got {other:?}"),
    }

    // Wheel positive steps to ws-2 (which has scrolling layout 󰝥)
    mgr.on_action(
        "omarchy.workspaces",
        "wheel_step",
        json!({ "monitor": "DP-1", "delta_y": 1 }),
    )
    .expect("wheel_step forward failed");
    let dp1_stepped = mgr
        .render_bar("omarchy.workspaces", &dp1_ctx)
        .expect("DP-1 stepped render");
    match find_by_key(&dp1_stepped, "ws-2") {
        Some(ViewNode::BarIconButton { active, glyph, .. }) => {
            assert!(*active);
            assert_eq!(glyph.as_deref(), Some("󰝥"));
        }
        other => panic!("expected ws-2 active after wheel +1, got {other:?}"),
    }

    // Clicking inactive workspace focuses it via hyprland.dispatch
    mgr.on_action(
        "omarchy.workspaces",
        "focus_workspace",
        json!({ "id": 7, "monitor": "DP-1" }),
    )
    .expect("focus_workspace failed");
    host.with_state(|s| {
        assert!(s.service_calls.iter().any(|(_, dom, method, params)| {
            *dom == ServiceDomain::Hyprland
                && method == "dispatch"
                && *params == json!(["workspace", "7"])
        }));
    });

    // IPC refresh invalidates layout cache and succeeds
    let ipc_res = mgr
        .on_ipc("omarchy.workspaces", "refresh", vec![])
        .expect("omarchy.workspaces IPC refresh failed");
    assert_eq!(ipc_res.get("ok"), Some(&Value::Bool(true)));
}

// ============================================================================
// 4. omarchy.clock (WI-10)
// ============================================================================

#[test]
fn clock_wall_timer_format_ring_iso_week_and_calendar_panel() {
    let host = RichMockHost::new();
    let mut mgr = load_all_extensions(host.clone());
    let ctx = MonitorCtx::default();

    // Verify initial wall_clock timer uses 60000ms (no unquoted 's' in "dddd HH:mm")
    host.with_state(|s| {
        assert!(s.timers.iter().any(|(ext, _, spec)| {
            ext == "omarchy.clock" && matches!(spec, TimerSpec::WallClock { step_ms: 60000, .. })
        }));
    });

    // Drive deterministic mid-week timestamp via clock.tick: 2026-12-03 12:00:00 UTC (Thursday, W49 in all timezones UTC-12..+14)
    let fixed_ts = 1_796_299_200_i64;
    let notified = mgr.on_event("clock.tick", json!({ "timestamp": fixed_ts }));
    assert!(notified.contains(&"omarchy.clock".to_owned()));

    // Check bar node tooltip and actions
    let bar_node = mgr
        .render_bar("omarchy.clock", &ctx)
        .expect("clock bar node");
    match &bar_node {
        ViewNode::Box { props, .. } => {
            assert_eq!(props.events.tooltip.as_deref(), Some("Toggle clock format"));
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
                Some("cycle_format")
            );
            assert_eq!(
                props
                    .events
                    .on_middle_press
                    .as_ref()
                    .map(|a| a.handler.as_str()),
                Some("open_timezone")
            );
        }
        other => panic!("expected Box for clock bar, got {other:?}"),
    }

    // Left click toggles panel
    mgr.on_action("omarchy.clock", "toggle_panel", Value::Null)
        .expect("toggle_panel failed");
    host.with_state(|s| {
        assert!(s.ui_commands.iter().any(|(ext, cmd)| {
            ext == "omarchy.clock"
                && matches!(
                    cmd,
                    UiCommand::TogglePanel {
                        panel_id: Some(pid),
                        ..
                    } if pid == "omarchy.clock"
                )
        }));
    });

    // Middle click runs omarchy-menu-timezone
    mgr.on_action("omarchy.clock", "open_timezone", Value::Null)
        .expect("open_timezone failed");
    host.with_state(|s| {
        assert!(
            s.process_spawns
                .iter()
                .any(|req| req.program == "omarchy-menu-timezone" && req.detached)
        );
    });

    // Right click cycles to formatAlt ("d MMMM 'W'ww yyyy") with ISO week 'W49' and persists via config.update_self
    mgr.on_action("omarchy.clock", "cycle_format", Value::Null)
        .expect("cycle_format 1 failed");
    let alt_bar = mgr
        .render_bar("omarchy.clock", &ctx)
        .expect("clock alt bar node");
    let alt_texts = collect_all_text(&alt_bar);
    assert!(
        alt_texts
            .iter()
            .any(|t| t.contains("W49") && t.contains("2026")),
        "expected ISO week W49 and 2026 in formatted alt clock, got: {alt_texts:?}"
    );
    host.with_state(|s| {
        assert_eq!(
            s.configs.get("omarchy.clock").and_then(|c| c.get("format")),
            Some(&json!("d MMMM 'W'ww yyyy"))
        );
    });

    // Cycle further until we hit "HH:mm:ss" -> timer switches to wall_clock(1000)!
    mgr.on_action("omarchy.clock", "cycle_format", Value::Null)
        .expect("cycle_format 2 failed"); // HH:mm
    mgr.on_action("omarchy.clock", "cycle_format", Value::Null)
        .expect("cycle_format 3 failed"); // HH:mm:ss
    host.with_state(|s| {
        assert!(
            s.timers.iter().any(|(ext, _, spec)| {
                ext == "omarchy.clock" && matches!(spec, TimerSpec::WallClock { step_ms: 1000, .. })
            }),
            "expected wall_clock(1000) when format has unquoted 's', timers: {:?}",
            s.timers
        );
        assert!(
            !s.cancelled_timers.is_empty(),
            "old 60000ms timer should have been cancelled"
        );
    });

    // Render 560px Calendar Panel
    let panel_ctx = PanelCtx {
        width: 560.0,
        ..PanelCtx::default()
    };
    let panel_node = mgr
        .render_panel("omarchy.clock", &panel_ctx)
        .expect("clock calendar panel");

    // Root panel column must not hardcode outer width or redundant padding (panel_card_frame owns card framing)
    match &panel_node {
        ViewNode::Col { props, .. } => {
            assert_eq!(props.events.key.as_deref(), Some("omarchy.clock.panel"));
            assert!(
                props.style.width.is_none(),
                "clock panel root must inherit panel_card_frame inner width instead of setting fixed width"
            );
            assert!(
                props.style.padding.is_none(),
                "clock panel root must not double-pad inside panel_card_frame"
            );
        }
        other => panic!("expected root Col for clock panel, got {other:?}"),
    }

    // Verify Hero (48px 󰃭), Year progress bar, and fixed 6x7+ISO-week grid (8 cols x 7 rows = 56 cells)
    match find_by_key(&panel_node, "clock-panel-hero") {
        Some(ViewNode::PanelHero {
            icon, icon_size, ..
        }) => {
            assert_eq!(icon.as_deref(), Some("󰃭"));
            assert_eq!(*icon_size, Some(48.0));
        }
        other => panic!("expected PanelHero, got {other:?}"),
    }
    match find_by_key(&panel_node, "clock-year-progress-header") {
        Some(ViewNode::Row { props, .. }) => {
            assert_eq!(props.style.justify, Some(Justify::SpaceBetween));
            assert_eq!(props.style.align, Some(Align::Center));
        }
        other => panic!("expected clock-year-progress-header Row, got {other:?}"),
    }
    assert!(find_by_key(&panel_node, "clock-year-progress").is_some());
    assert!(
        find_by_key(&panel_node, "clock-life-progress").is_none(),
        "life progress hidden while birthYear == 0"
    );

    // Month nav: symmetric 32x32 ghost buttons and centered month title
    for nav_btn_key in ["clock-prev-month", "clock-next-month"] {
        match find_by_key(&panel_node, nav_btn_key) {
            Some(ViewNode::Button { props, .. }) => {
                assert_eq!(props.style.width, Some(32.0));
                assert_eq!(props.style.height, Some(32.0));
                assert_eq!(props.style.padding, Some(EdgeInsets::all(0.0)));
            }
            other => panic!("expected {nav_btn_key} Button, got {other:?}"),
        }
    }
    match find_by_key(&panel_node, "clock-month-title") {
        Some(ViewNode::Box { props, .. }) => {
            assert_eq!(props.style.align, Some(Align::Center));
            assert_eq!(props.style.justify, Some(Justify::Center));
        }
        other => panic!("expected clock-month-title Box, got {other:?}"),
    }

    match find_by_key(&panel_node, "clock-calendar-grid") {
        Some(ViewNode::Grid {
            columns,
            row_gap,
            col_gap,
            children,
            ..
        }) => {
            assert_eq!(*columns, 8);
            assert_eq!(*row_gap, Some(4.0));
            assert_eq!(*col_gap, Some(4.0));
            assert_eq!(children.len(), 56, "8 header cells + 6 rows * 8 cells = 56");
        }
        other => panic!("expected 8-column calendar Grid, got {other:?}"),
    }

    // Today's cell (2026-12-03) uses centered uniform height, rounded accent outline, and no narrow horizontal squeeze
    match find_by_key(&panel_node, "clock-day-2026-12-03") {
        Some(ViewNode::Box { props, .. }) => {
            assert_eq!(props.style.height, Some(32.0));
            assert_eq!(props.style.radius, Some(6.0));
            assert_eq!(props.style.align, Some(Align::Center));
            assert_eq!(props.style.justify, Some(Justify::Center));
            assert_eq!(props.style.border_width, Some(1.0));
            assert_eq!(props.style.border_color.as_deref(), Some("accent"));
        }
        other => panic!("expected today's clock-day-2026-12-03 Box, got {other:?}"),
    }

    // Double-click opens Memento Mori inline editor; NumberFields must NOT prematurely close on_commit
    mgr.on_action("omarchy.clock", "toggle_memento_editor", Value::Null)
        .expect("toggle_memento_editor failed");
    let panel_editing = mgr
        .render_panel("omarchy.clock", &panel_ctx)
        .expect("panel while editing memento mori");
    match find_by_key(&panel_editing, "memento-born-field") {
        Some(ViewNode::NumberField { on_commit, .. }) => {
            assert!(
                on_commit.is_none(),
                "memento-born-field must not wire on_commit to prevent premature close"
            );
        }
        other => panic!("expected memento-born-field NumberField, got {other:?}"),
    }
    match find_by_key(&panel_editing, "memento-live-to-field") {
        Some(ViewNode::NumberField { on_commit, .. }) => {
            assert!(
                on_commit.is_none(),
                "memento-live-to-field must not wire on_commit to prevent premature close"
            );
        }
        other => panic!("expected memento-live-to-field NumberField, got {other:?}"),
    }

    // Escape while editing cancels inline editor without closing the panel
    mgr.on_action(
        "omarchy.clock",
        "memento_born_change",
        json!({ "value": 1980 }),
    )
    .expect("draft born change before escape");
    mgr.on_action("omarchy.clock", "key", json!({ "key": "Escape" }))
        .expect("Escape cancel memento editor via 'key'");
    let panel_after_cancel = mgr
        .render_panel("omarchy.clock", &panel_ctx)
        .expect("panel after escape cancel");
    assert!(find_by_key(&panel_after_cancel, "memento-born-field").is_none());
    assert!(find_by_key(&panel_after_cancel, "clock-life-progress").is_none());
    host.with_state(|s| {
        assert!(
            !s.ui_commands.iter().any(|(ext, cmd)| {
                ext == "omarchy.clock" && matches!(cmd, UiCommand::ClosePanel { .. })
            }),
            "Escape while memento_editing must cancel editor, not close panel"
        );
    });

    // Re-open editor, update both fields, and commit via Enter ("key" action_id from LuauPanelSurface)
    mgr.on_action("omarchy.clock", "toggle_memento_editor", Value::Null)
        .expect("reopen memento editor");
    mgr.on_action(
        "omarchy.clock",
        "memento_born_change",
        json!({ "value": 1990 }),
    )
    .expect("memento_born_change failed");
    mgr.on_action(
        "omarchy.clock",
        "memento_live_to_change",
        json!({ "value": 85 }),
    )
    .expect("memento_live_to_change failed");
    mgr.on_action("omarchy.clock", "key", json!({ "key": "Enter" }))
        .expect("Enter commit via 'key' failed");

    let panel_with_life = mgr
        .render_panel("omarchy.clock", &panel_ctx)
        .expect("panel with life bar");
    assert!(find_by_key(&panel_with_life, "clock-life-progress").is_some());
    assert!(find_by_key(&panel_with_life, "memento-born-field").is_none());
    host.with_state(|s| {
        let cfg = s.configs.get("omarchy.clock").expect("clock saved config");
        assert_eq!(cfg.get("birthYear"), Some(&json!(1990)));
        assert_eq!(cfg.get("lifeExpectancy"), Some(&json!(85)));
    });

    // Keyboard & wheel navigation (covering both 'key' from LuauPanelSurface and 'panel_key')
    mgr.on_action("omarchy.clock", "key", json!({ "key": "l" }))
        .expect("key l failed");
    let panel_next_m = mgr
        .render_panel("omarchy.clock", &panel_ctx)
        .expect("panel next month");
    let next_m_texts = collect_all_text(&panel_next_m);
    assert!(
        next_m_texts.iter().any(|t| t == "January 2027"),
        "expected January 2027 after 'l', got: {next_m_texts:?}"
    );

    mgr.on_action("omarchy.clock", "panel_key", json!({ "key": "k" }))
        .expect("panel_key k failed");
    let panel_prev_y = mgr
        .render_panel("omarchy.clock", &panel_ctx)
        .expect("panel prev year");
    assert!(
        collect_all_text(&panel_prev_y)
            .iter()
            .any(|t| t == "January 2026")
    );

    mgr.on_action("omarchy.clock", "panel_key", json!({ "key": "t" }))
        .expect("panel_key t failed");
    let panel_today = mgr
        .render_panel("omarchy.clock", &panel_ctx)
        .expect("panel today");
    assert!(
        collect_all_text(&panel_today)
            .iter()
            .any(|t| t == "December 2026")
    );

    mgr.on_action("omarchy.clock", "panel_wheel", json!({ "delta_y": -1 }))
        .expect("panel_wheel failed");
    let panel_nov = mgr
        .render_panel("omarchy.clock", &panel_ctx)
        .expect("panel nov");
    assert!(
        collect_all_text(&panel_nov)
            .iter()
            .any(|t| t == "November 2026")
    );

    // Toggle week start via 'w' key
    mgr.on_action("omarchy.clock", "panel_key", json!({ "key": "w" }))
        .expect("panel_key w failed");
    let panel_sun = mgr
        .render_panel("omarchy.clock", &panel_ctx)
        .expect("panel sunday start");
    match find_by_key(&panel_sun, "clock-dow-1") {
        Some(node) => assert_eq!(collect_all_text(node), vec!["Su".to_owned()]),
        None => panic!("clock-dow-1 missing"),
    }

    // Esc closes panel
    mgr.on_action("omarchy.clock", "panel_key", json!({ "key": "Escape" }))
        .expect("panel_key Escape failed");
    host.with_state(|s| {
        assert!(s.ui_commands.iter().any(|(ext, cmd)| {
            ext == "omarchy.clock" && matches!(cmd, UiCommand::ClosePanel { .. })
        }));
    });

    // IPC commands on omarchy.clock
    let r_ref = mgr
        .on_ipc("omarchy.clock", "refresh", vec![])
        .expect("clock IPC refresh");
    assert_eq!(r_ref.get("ok"), Some(&Value::Bool(true)));
    let r_resync = mgr
        .on_ipc("omarchy.clock", "resync", vec![])
        .expect("clock IPC resync");
    assert_eq!(r_resync.get("ok"), Some(&Value::Bool(true)));
    let r_cycle = mgr
        .on_ipc("omarchy.clock", "cycleFormat", vec![])
        .expect("clock IPC cycleFormat");
    assert_eq!(r_cycle.get("ok"), Some(&Value::Bool(true)));
    let r_week = mgr
        .on_ipc("omarchy.clock", "toggleWeekStart", vec![])
        .expect("clock IPC toggleWeekStart");
    assert_eq!(r_week.get("weekStartDay"), Some(&json!("monday")));
    let _ = mgr
        .on_ipc("omarchy.clock", "open", vec![])
        .expect("clock IPC open");
    let _ = mgr
        .on_ipc("omarchy.clock", "close", vec![])
        .expect("clock IPC close");
    let _ = mgr
        .on_ipc("omarchy.clock", "show", vec![])
        .expect("clock IPC show");
    let _ = mgr
        .on_ipc("omarchy.clock", "hide", vec![])
        .expect("clock IPC hide");
    let _ = mgr
        .on_ipc("omarchy.clock", "toggle", vec![])
        .expect("clock IPC toggle");
}

// ============================================================================
// 5. omarchy.indicators (WI-13 — Container + All 8 Sub-Indicators)
// ============================================================================

#[test]
fn indicators_hover_reveal_and_all_eight_submodules() {
    let host = RichMockHost::new();
    let mut mgr = load_all_extensions(host.clone());
    let ctx = MonitorCtx::default();

    // Initially only stay_awake is active; inactive block is collapsed (alwaysShow = false)
    let bar_initial = mgr
        .render_bar("omarchy.indicators", &ctx)
        .expect("indicators bar node");
    assert!(find_by_key(&bar_initial, "indicators.active_block").is_some());
    assert!(find_by_key(&bar_initial, "indicators.inactive_block").is_none());
    match find_by_key(&bar_initial, "indicator.stay_awake") {
        Some(ViewNode::BarIconButton {
            glyph,
            slot,
            opacity,
            active,
            ..
        }) => {
            assert_eq!(glyph.as_deref(), Some(""));
            assert_eq!(*slot, BarSlotKind::Status);
            assert_eq!(*opacity, Some(1.0));
            assert!(*active);
        }
        other => panic!("expected active stay_awake button, got {other:?}"),
    }

    // Hover enter reveals inactive revealable indicators at 0.45 opacity, NOT active-only urgent ones
    mgr.on_action(
        "omarchy.indicators",
        "hover_change",
        json!({ "hovered": true }),
    )
    .expect("hover enter failed");
    let bar_hovered = mgr
        .render_bar("omarchy.indicators", &ctx)
        .expect("indicators hovered bar node");
    assert!(find_by_key(&bar_hovered, "indicators.inactive_block").is_some());
    for revealable_key in [
        "indicator.screen_recording.btn",
        "indicator.reminder",
        "indicator.night_light",
        "indicator.dnd",
    ] {
        match find_by_key(&bar_hovered, revealable_key) {
            Some(ViewNode::BarIconButton {
                opacity, active, ..
            }) => {
                assert!(!*active, "{revealable_key} should be inactive");
                assert_eq!(
                    *opacity,
                    Some(0.45),
                    "{revealable_key} should have 0.45 opacity when hover-revealed"
                );
            }
            other => panic!("expected revealable {revealable_key}, got {other:?}"),
        }
    }
    // Active-only indicators stay hidden while inactive even on hover
    assert!(find_by_key(&bar_hovered, "indicator.passwordless_sudo").is_none());
    assert!(find_by_key(&bar_hovered, "indicator.passwordless_login").is_none());
    assert!(find_by_key(&bar_hovered, "indicator.remote_session").is_none());

    // Hover exit schedules 120ms collapse timer; firing collapse event hides inactive block again
    mgr.on_action(
        "omarchy.indicators",
        "hover_change",
        json!({ "hovered": false }),
    )
    .expect("hover exit failed");
    let _ = mgr.on_event("indicators.collapse", Value::Null);
    let bar_collapsed = mgr
        .render_bar("omarchy.indicators", &ctx)
        .expect("indicators collapsed");
    assert!(find_by_key(&bar_collapsed, "indicators.inactive_block").is_none());

    // Enable ALL 8 indicators via mock host state and invoke `omarchy.indicators` IPC `refresh`
    host.with_state(|s| {
        s.sudo_passwordless = true;
        s.login_passwordless = true;
        s.screen_recording = true;
        s.mic_peak_dbfs = -20.0;
        s.gliff_running = true;
        s.who_stdout = "wmfeht pts/0 2026-12-06 14:00 (10.0.0.42)\n".to_owned();
        s.reminder_json = r#"{"count":2,"tooltip":"Buy milk\nCall Alice"}"#.to_owned();
        s.night_light_temp = 4000;
        s.notifications_dnd = true;
        s.idle_inhibited = true;
    });

    let refresh_res = mgr
        .on_ipc("omarchy.indicators", "refresh", vec![])
        .expect("indicators IPC refresh");
    assert_eq!(refresh_res.get("ok"), Some(&Value::Bool(true)));

    let bar_all_active = mgr
        .render_bar("omarchy.indicators", &ctx)
        .expect("indicators all active");

    // 1. passwordless_sudo (urgent, 󰟵)
    match find_by_key(&bar_all_active, "indicator.passwordless_sudo") {
        Some(ViewNode::BarIconButton {
            glyph,
            color,
            active,
            ..
        }) => {
            assert_eq!(glyph.as_deref(), Some("󰟵"));
            assert_eq!(color.as_deref(), Some("urgent"));
            assert!(*active);
        }
        other => panic!("expected passwordless_sudo, got {other:?}"),
    }

    // 2. passwordless_login (urgent, )
    match find_by_key(&bar_all_active, "indicator.passwordless_login") {
        Some(ViewNode::BarIconButton { glyph, color, .. }) => {
            assert_eq!(glyph.as_deref(), Some(""));
            assert_eq!(color.as_deref(), Some("urgent"));
        }
        other => panic!("expected passwordless_login, got {other:?}"),
    }

    // 3. screen_recording (󰻂 + pulsing mic-level Dot driven by PipeWire)
    assert!(find_by_key(&bar_all_active, "indicator.screen_recording.btn").is_some());
    match find_by_key(&bar_all_active, "indicator.screen_recording.mic_pulse") {
        Some(ViewNode::Dot { diameter, fill, .. }) => {
            assert!(
                *diameter > 12.0,
                "expected pulsing mic dot diameter > 12, got {diameter}"
            );
            assert_eq!(fill.as_deref(), Some("urgent"));
        }
        other => panic!("expected screen_recording mic_pulse Dot, got {other:?}"),
    }

    // 4. remote_session (urgent, 󰢹, non-clickable!)
    match find_by_key(&bar_all_active, "indicator.remote_session") {
        Some(ViewNode::BarIconButton {
            glyph,
            color,
            props,
            ..
        }) => {
            assert_eq!(glyph.as_deref(), Some("󰢹"));
            assert_eq!(color.as_deref(), Some("urgent"));
            assert!(
                props.events.on_press.is_none(),
                "remote_session must be non-clickable"
            );
            let tt = props.events.tooltip.as_deref().unwrap_or("");
            assert!(tt.contains("gliff-server") && tt.contains("10.0.0.42"));
        }
        other => panic!("expected remote_session, got {other:?}"),
    }

    // Screencast event triggers no_screen_share false rule
    let _ = mgr.on_event("hyprland.screencast", json!({ "active": true }));
    host.with_state(|s| {
        assert!(s.service_calls.iter().any(|(_, dom, method, params)| {
            *dom == ServiceDomain::Hyprland
                && method == "eval"
                && params
                    .as_str()
                    .is_some_and(|v| v.contains("no_screen_share false"))
        }));
    });

    // 5. reminder (󰢌, parsed JSON tooltip)
    match find_by_key(&bar_all_active, "indicator.reminder") {
        Some(ViewNode::BarIconButton { glyph, props, .. }) => {
            assert_eq!(glyph.as_deref(), Some("󰢌"));
            assert_eq!(
                props.events.tooltip.as_deref(),
                Some("Buy milk\nCall Alice")
            );
        }
        other => panic!("expected reminder, got {other:?}"),
    }

    // 6. night_light (󰔎, 4000K) + `nightlight` IPC toggle -> 6500K + identity
    match find_by_key(&bar_all_active, "indicator.night_light") {
        Some(ViewNode::BarIconButton { glyph, props, .. }) => {
            assert_eq!(glyph.as_deref(), Some("󰔎"));
            assert_eq!(props.events.tooltip.as_deref(), Some("Night light (4000K)"));
        }
        other => panic!("expected night_light, got {other:?}"),
    }
    let nl_off = mgr
        .on_ipc("nightlight", "toggle", vec![])
        .expect("nightlight IPC toggle");
    assert_eq!(nl_off.get("active"), Some(&Value::Bool(false)));
    assert_eq!(nl_off.get("temperature"), Some(&json!(6500)));

    // 7. dnd (󰂛, wired to shell.notifications)
    match find_by_key(&bar_all_active, "indicator.dnd") {
        Some(ViewNode::BarIconButton { glyph, active, .. }) => {
            assert_eq!(glyph.as_deref(), Some("󰂛"));
            assert!(*active);
        }
        other => panic!("expected dnd, got {other:?}"),
    }
    mgr.on_action(
        "omarchy.indicators",
        "indicator_click",
        json!({ "id": "dnd" }),
    )
    .expect("dnd click");
    host.with_state(|s| assert!(!s.notifications_dnd));

    // 8. stay_awake (`idle` IPC toggle -> inhibited false)
    let idle_off = mgr
        .on_ipc("idle", "toggle", vec![])
        .expect("idle IPC toggle");
    assert_eq!(idle_off.get("inhibited"), Some(&Value::Bool(false)));

    // Click passwordless_sudo disables it
    mgr.on_action(
        "omarchy.indicators",
        "indicator_click",
        json!({ "id": "passwordless_sudo" }),
    )
    .expect("passwordless_sudo click");
    host.with_state(|s| assert!(!s.sudo_passwordless));

    // alwaysShow = true reveals inactive indicators without hover
    mgr.on_config_changed("omarchy.indicators", json!({ "alwaysShow": true }))
        .expect("on_config_changed failed");
    let bar_always = mgr
        .render_bar("omarchy.indicators", &ctx)
        .expect("indicators alwaysShow");
    assert!(find_by_key(&bar_always, "indicators.inactive_block").is_some());
}

// ============================================================================
// 6. omarchy.system-update (WI-14)
// ============================================================================

#[test]
fn system_update_probes_visibility_connectivity_ipc_and_click() {
    let host = RichMockHost::new();
    let mut mgr = load_all_extensions(host.clone());
    let ctx = MonitorCtx::default();

    // Up to date -> returns None
    assert!(
        mgr.render_bar("omarchy.system-update", &ctx).is_none(),
        "system-update must return nil when up to date"
    );

    // Schedules 6h (21600000ms) timer
    host.with_state(|s| {
        assert!(s.timers.iter().any(|(ext, _, spec)| {
            ext == "omarchy.system-update"
                && matches!(
                    spec,
                    TimerSpec::EveryMs {
                        interval_ms: 21_600_000,
                        ..
                    }
                )
        }));
    });

    // When updates become available, network.connectivity "Full" triggers probe
    host.with_state(|s| s.updates_available = true);
    let notified = mgr.on_event("network.connectivity", json!("Full"));
    assert!(notified.contains(&"omarchy.system-update".to_owned()));

    let bar_node = mgr
        .render_bar("omarchy.system-update", &ctx)
        .expect("system-update should render when updates pending");
    match &bar_node {
        ViewNode::BarIconButton {
            glyph, slot, props, ..
        } => {
            assert_eq!(glyph.as_deref(), Some(""));
            assert_eq!(*slot, BarSlotKind::Status);
            assert_eq!(props.events.tooltip.as_deref(), Some("Pending updates"));
            assert_eq!(
                props.events.on_press.as_ref().map(|a| a.handler.as_str()),
                Some("launch_update")
            );
        }
        other => panic!("expected BarIconButton, got {other:?}"),
    }

    // Click launches floating terminal presentation with omarchy-update
    mgr.on_action("omarchy.system-update", "launch_update", Value::Null)
        .expect("launch_update failed");
    host.with_state(|s| {
        assert!(s.process_spawns.iter().any(|req| {
            req.program == "omarchy-launch-floating-terminal-with-presentation"
                && req.args == vec!["omarchy-update".to_owned()]
                && req.detached
        }));
    });

    // IPC clear hides it; IPC refresh re-probes and restores it
    let cleared = mgr
        .on_ipc("omarchy.system-update", "clear", vec![])
        .expect("system-update IPC clear");
    assert_eq!(cleared.get("pending"), Some(&Value::Bool(false)));
    assert!(mgr.render_bar("omarchy.system-update", &ctx).is_none());

    let refreshed = mgr
        .on_ipc("omarchy.system-update", "refresh", vec![])
        .expect("system-update IPC refresh");
    assert_eq!(refreshed.get("pending"), Some(&Value::Bool(true)));
    assert!(mgr.render_bar("omarchy.system-update", &ctx).is_some());
}

// ============================================================================
// 7. Edge Cases: Clock Quoted 's', Vertical Ring, Indicators Live Events & Aliases
// ============================================================================

#[test]
fn clock_quoted_seconds_stays_60s_and_vertical_cycles_four_presets() {
    let host = RichMockHost::new();
    let mut mgr = load_all_extensions(host.clone());

    // Quoted 's' must NOT switch timer to 1000ms
    mgr.on_config_changed("omarchy.clock", json!({ "format": "'secs' HH:mm" }))
        .expect("quoted s config update");
    host.with_state(|s| {
        assert!(
            !s.timers.iter().any(|(ext, _, spec)| {
                ext == "omarchy.clock" && matches!(spec, TimerSpec::WallClock { step_ms: 1000, .. })
            }),
            "quoted 's' must keep 60000ms wall_clock timer"
        );
    });

    // Switch to vertical bar and cycle through all 4 vertical presets
    let v_ctx = MonitorCtx {
        vertical: true,
        bar_position: "left".to_owned(),
        ..MonitorCtx::default()
    };
    let _ = mgr
        .render_bar("omarchy.clock", &v_ctx)
        .expect("vertical clock bar");

    let mut seen_formats = Vec::new();
    for _ in 0..4 {
        let res = mgr
            .on_ipc("omarchy.clock", "cycleFormat", vec![])
            .expect("vertical cycleFormat");
        let fmt = res
            .get("format")
            .and_then(Value::as_str)
            .expect("format string")
            .to_owned();
        seen_formats.push(fmt);
    }
    assert_eq!(seen_formats.len(), 4);
    assert!(seen_formats.contains(&"HH\nmm\nss".to_owned()));
    assert!(seen_formats.contains(&"HH\nmm".to_owned()));
}

#[test]
fn indicators_live_events_clicks_and_pascal_case_items() {
    let host = RichMockHost::new();
    let mut mgr = load_all_extensions(host.clone());
    let ctx = MonitorCtx::default();

    // PascalCase items from Omarchy shell.json work seamlessly
    mgr.on_config_changed(
        "omarchy.indicators",
        json!({
            "alwaysShow": true,
            "items": ["StayAwake", "Dnd", "ScreenRecording", "Reminder", "PasswordlessLogin"]
        }),
    )
    .expect("pascal case config");

    // Live events update DND and StayAwake without polling
    let _ = mgr.on_event("notifications.changed", json!({ "dnd": true }));
    let _ = mgr.on_event("idle.changed", json!({ "inhibited": false }));
    let bar = mgr
        .render_bar("omarchy.indicators", &ctx)
        .expect("indicators after live events");
    match find_by_key(&bar, "indicator.dnd") {
        Some(ViewNode::BarIconButton { active, .. }) => assert!(*active),
        other => panic!("expected active dnd, got {other:?}"),
    }
    match find_by_key(&bar, "indicator.stay_awake") {
        Some(ViewNode::BarIconButton { active, .. }) => assert!(!*active),
        other => panic!("expected inactive stay_awake, got {other:?}"),
    }

    // Reminder click when inactive runs `omarchy-reminder -i`, when active runs `omarchy-reminder show`
    mgr.on_action(
        "omarchy.indicators",
        "indicator_click",
        json!({ "id": "reminder" }),
    )
    .expect("inactive reminder click");
    host.with_state(|s| {
        assert!(
            s.process_spawns
                .iter()
                .any(|p| p.program == "omarchy-reminder" && p.args == vec!["-i".to_owned()])
        );
        s.reminder_json = r#"{"count":1,"tooltip":"Stand up"}"#.to_owned();
        s.screen_recording = true;
        s.login_passwordless = true;
    });
    let _ = mgr
        .on_ipc("omarchy.indicators", "refresh", vec![])
        .expect("refresh");

    // PipeWire live event updates mic pulse dot inside a stable 21x21 layout container (no jitter)
    let _ = mgr.on_event("pipewire.changed", json!({ "active": true, "dbfs": -15.0 }));
    let bar_rec = mgr
        .render_bar("omarchy.indicators", &ctx)
        .expect("bar with max mic peak");
    match find_by_key(&bar_rec, "indicator.screen_recording") {
        Some(ViewNode::Stack { props, .. }) => {
            assert_eq!(props.style.width, Some(21.0));
            assert_eq!(props.style.height, Some(21.0));
        }
        other => panic!("expected fixed 21x21 screen_recording Stack, got {other:?}"),
    }
    match find_by_key(&bar_rec, "indicator.screen_recording.mic_pulse_wrap") {
        Some(ViewNode::Box { props, .. }) => {
            assert_eq!(props.style.width, Some(21.0));
            assert_eq!(props.style.height, Some(21.0));
        }
        other => panic!("expected fixed 21x21 mic_pulse_wrap Box, got {other:?}"),
    }
    match find_by_key(&bar_rec, "indicator.screen_recording.mic_pulse") {
        Some(ViewNode::Dot { diameter, .. }) => {
            assert!(
                (*diameter - 18.0).abs() < 0.01,
                "expected full peak diameter 18.0, got {diameter}"
            );
        }
        other => panic!("expected mic_pulse Dot, got {other:?}"),
    }

    // Active clicks: reminder show, screen_recording --stop-recording, passwordless_login floating terminal
    mgr.on_action(
        "omarchy.indicators",
        "indicator_click",
        json!({ "id": "reminder" }),
    )
    .expect("active reminder click");
    mgr.on_action(
        "omarchy.indicators",
        "indicator_click",
        json!({ "id": "screen_recording" }),
    )
    .expect("active screen_recording click");
    mgr.on_action(
        "omarchy.indicators",
        "indicator_click",
        json!({ "id": "passwordless_login" }),
    )
    .expect("active passwordless_login click");

    host.with_state(|s| {
        assert!(
            s.process_spawns
                .iter()
                .any(|p| p.program == "omarchy-reminder" && p.args == vec!["show".to_owned()])
        );
        assert!(s.process_spawns.iter().any(|p| {
            p.program == "omarchy-capture-screenrecording"
                && p.args == vec!["--stop-recording".to_owned()]
        }));
        assert!(s.process_spawns.iter().any(|p| {
            p.program == "omarchy-launch-floating-terminal-with-presentation"
                && p.args
                    == vec![
                        "omarchy-setup-security-passwordless-login".to_owned(),
                        "--disable".to_owned(),
                    ]
        }));
    });
}

// ============================================================================
// 8. Regression Tests: Surrogate Pairs, Local `who` Seats, ISO-8601 Week Boundaries
// ============================================================================

#[test]
fn reminder_decodes_utf16_surrogate_pairs_and_survives_malformed_json() {
    let host = RichMockHost::new();
    let mut mgr = load_all_extensions(host.clone());
    let ctx = MonitorCtx::default();

    // Valid surrogate pairs (\uD83D\uDD14 = 🔔, \uD83D\uDE80 = 🚀), lone surrogates -> U+FFFD, \b and \f
    host.with_state(|s| {
        s.reminder_json =
            r#"{"count":3,"tooltip":"Alert \uD83D\uDD14 Launch \uD83D\uDE80 Lone:\uD800|\uDC00\b\f"}"#
                .to_owned();
    });
    let _ = mgr
        .on_ipc("omarchy.indicators", "refresh", vec![])
        .expect("refresh with surrogate JSON");
    let bar = mgr
        .render_bar("omarchy.indicators", &ctx)
        .expect("render bar after surrogate JSON");
    match find_by_key(&bar, "indicator.reminder") {
        Some(ViewNode::BarIconButton { active, props, .. }) => {
            assert!(*active);
            assert_eq!(
                props.events.tooltip.as_deref(),
                Some("Alert 🔔 Launch 🚀 Lone:\u{FFFD}|\u{FFFD}\x08\x0c")
            );
        }
        other => panic!("expected active reminder with decoded emoji tooltip, got {other:?}"),
    }

    // Malformed / truncated JSON degrades safely to inactive without erroring the extension
    for bad_json in [
        "",
        "{not valid json",
        r#"{"count": 2, "tooltip": "unterminated"#,
        r#"{"count": 1, "tooltip": "\uZZZZ"}"#,
    ] {
        host.with_state(|s| {
            s.reminder_json = bad_json.to_owned();
        });
        let _ = mgr
            .on_ipc("omarchy.indicators", "refresh", vec![])
            .expect("refresh must not fail on malformed JSON");
        assert_eq!(
            mgr.extension_status("omarchy.indicators"),
            Some(&ExtensionStatus::Active)
        );
    }
}

#[test]
fn remote_session_ignores_local_who_seats_and_loopback() {
    let host = RichMockHost::new();
    let mut mgr = load_all_extensions(host.clone());
    let ctx = MonitorCtx::default();

    // Local seats, ttys, X displays, and loopback must NOT activate remote_session
    host.with_state(|s| {
        s.gliff_running = false;
        s.who_stdout = concat!(
            "wmfeht seat0 2026-12-03 09:00 (seat0)\n",
            "wmfeht tty1  2026-12-03 09:01 (tty1)\n",
            "wmfeht tty2  2026-12-03 09:02 (:0)\n",
            "wmfeht pts/0 2026-12-03 09:03 (127.0.0.1)\n",
            "wmfeht pts/1 2026-12-03 09:04 (localhost)\n",
            "wmfeht pts/2 2026-12-03 09:05 (::1)\n",
        )
        .to_owned();
    });
    let _ = mgr
        .on_ipc("omarchy.indicators", "refresh", vec![])
        .expect("refresh local who");
    let bar_local = mgr
        .render_bar("omarchy.indicators", &ctx)
        .expect("bar with local sessions only");
    assert!(
        find_by_key(&bar_local, "indicator.remote_session").is_none(),
        "local seat/tty/display/loopback must NOT trigger remote_session"
    );

    // Real remote IPv4 / IPv6 peer DOES activate remote_session
    host.with_state(|s| {
        s.who_stdout = "wmfeht pts/3 2026-12-03 09:10 (2001:db8::42)\n".to_owned();
    });
    let _ = mgr
        .on_ipc("omarchy.indicators", "refresh", vec![])
        .expect("refresh remote ipv6");
    let bar_remote = mgr
        .render_bar("omarchy.indicators", &ctx)
        .expect("bar with remote ipv6");
    match find_by_key(&bar_remote, "indicator.remote_session") {
        Some(ViewNode::BarIconButton { active, props, .. }) => {
            assert!(*active);
            assert!(
                props
                    .events
                    .tooltip
                    .as_deref()
                    .unwrap_or("")
                    .contains("2001:db8::42")
            );
        }
        other => panic!("expected active remote_session for IPv6 peer, got {other:?}"),
    }
}

#[test]
fn clock_iso_week_year_boundaries_are_exact() {
    let host = RichMockHost::new();
    let mut mgr = load_all_extensions(host);
    let ctx = MonitorCtx::default();

    mgr.on_config_changed("omarchy.clock", json!({ "format": "'W'ww" }))
        .expect("set ISO week format");

    // Noon UTC timestamps whose ISO week is identical across UTC-12..UTC+14
    let cases = [
        ("2016-01-01", 1_451_649_600_i64, "W53"),
        ("2020-12-31", 1_609_416_000_i64, "W53"),
        ("2021-01-01", 1_609_502_400_i64, "W53"),
        ("2024-12-30", 1_735_560_000_i64, "W01"),
    ];

    for (label, ts, expected_week) in cases {
        let _ = mgr.on_event("clock.tick", json!({ "timestamp": ts }));
        let bar = mgr
            .render_bar("omarchy.clock", &ctx)
            .expect("render clock bar");
        let texts = collect_all_text(&bar);
        assert_eq!(
            texts,
            vec![expected_week.to_owned()],
            "ISO-8601 week mismatch for {label}"
        );
    }
}
