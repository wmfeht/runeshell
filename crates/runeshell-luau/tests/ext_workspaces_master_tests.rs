use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use runeshell_luau::{
    ExtensionManager, HostBridge, HostError, HostResult, MonitorCtx, ProcessRunOutput,
    ProcessRunRequest, ServiceDomain, ViewNode, XdgPaths,
};
use serde_json::{Value, json};

const MASTER_GLYPH: &str = "󰯌";
const DWINDLE_GLYPH: &str = "󱓻";
const SCROLLING_GLYPH: &str = "󰝥";
const FLOATING_GLYPH: &str = "󰔶";

fn extensions_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("extensions")
}

#[derive(Clone)]
enum EvalBehavior {
    OkString(String),
    HostErr(String),
}

struct MasterMockState {
    files: HashMap<String, Vec<u8>>,
    written_files: Vec<(String, String)>,
    process_runs: Vec<ProcessRunRequest>,
    eval_calls: Vec<String>,
    eval_behavior: EvalBehavior,
    hyprland_workspaces: Vec<Value>,
    hyprland_monitors: Vec<Value>,
    workspace_layouts: HashMap<i32, String>,
    active_workspace_for_legacy_toggle: i32,
}

impl Default for MasterMockState {
    fn default() -> Self {
        let mut workspace_layouts = HashMap::new();
        workspace_layouts.insert(1, "dwindle".to_owned());
        workspace_layouts.insert(2, "master".to_owned());
        workspace_layouts.insert(3, "  MASTER \n".to_owned());

        let mut files = HashMap::new();
        files.insert(
            "/home/tester/.local/state/omarchy/monitors/workspaces".to_owned(),
            b"0\tDP-1\n".to_vec(),
        );

        Self {
            files,
            written_files: Vec::new(),
            process_runs: Vec::new(),
            eval_calls: Vec::new(),
            eval_behavior: EvalBehavior::OkString("ok".to_owned()),
            hyprland_workspaces: vec![
                json!({ "id": 1, "name": "1", "windows": 1, "monitor": "DP-1" }),
                json!({ "id": 2, "name": "2", "windows": 2, "monitor": "DP-1" }),
                json!({ "id": 3, "name": "3", "windows": 1, "monitor": "DP-1" }),
            ],
            hyprland_monitors: vec![json!({
                "id": 0,
                "name": "DP-1",
                "width": 2560,
                "height": 1440,
                "scale": 1.0,
                "active_workspace_id": 2,
                "focused": true
            })],
            workspace_layouts,
            active_workspace_for_legacy_toggle: 1,
        }
    }
}

struct MasterMockHost {
    state: Mutex<MasterMockState>,
}

impl MasterMockHost {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(MasterMockState::default()),
        })
    }

    fn with_state<R>(&self, f: impl FnOnce(&mut MasterMockState) -> R) -> R {
        let mut guard = self.state.lock().expect("mock host lock poisoned");
        f(&mut guard)
    }
}

impl HostBridge for MasterMockHost {
    fn ipc_register(&self, _ext_id: &str, _target: &str) -> HostResult<()> {
        Ok(())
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

    fn fs_write_atomic(&self, _ext_id: &str, path: &str, data: &[u8]) -> HostResult<()> {
        let mut s = self
            .state
            .lock()
            .map_err(|e| HostError::OperationFailed(e.to_string()))?;
        let text = String::from_utf8(data.to_vec())
            .map_err(|e| HostError::OperationFailed(e.to_string()))?;
        s.files.insert(path.to_owned(), data.to_vec());
        s.written_files.push((path.to_owned(), text));
        Ok(())
    }

    fn fs_exists(&self, _ext_id: &str, path: &str) -> HostResult<bool> {
        let s = self
            .state
            .lock()
            .map_err(|e| HostError::OperationFailed(e.to_string()))?;
        Ok(s.files.contains_key(path))
    }

    fn fs_watch(&self, _ext_id: &str, path: &str, _topic: &str) -> HostResult<String> {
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
                let state_file =
                    format!("/home/tester/.local/state/omarchy/workspace-layouts/{ws_id}.lua");
                let persisted_mode = s.files.get(&state_file).and_then(|bytes| {
                    let text = std::str::from_utf8(bytes).ok()?;
                    let marker = "mode = \"";
                    let start = text.find(marker)? + marker.len();
                    let rest = &text[start..];
                    let end = rest.find('"')?;
                    Some(rest[..end].to_owned())
                });
                let layout = persisted_mode
                    .or_else(|| s.workspace_layouts.get(&ws_id).cloned())
                    .unwrap_or_else(|| "dwindle".to_owned());
                (0, format!("{layout}\n"))
            }
            "omarchy-hyprland-workspace-layout-toggle" => {
                let ws_id = s.active_workspace_for_legacy_toggle;
                let entry = s
                    .workspace_layouts
                    .entry(ws_id)
                    .or_insert_with(|| "dwindle".to_owned());
                *entry = match entry.trim().to_ascii_lowercase().as_str() {
                    "dwindle" => "scrolling".to_owned(),
                    "scrolling" => "floating".to_owned(),
                    _ => "dwindle".to_owned(),
                };
                (0, String::new())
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

    fn service_call(
        &self,
        _ext_id: &str,
        domain: ServiceDomain,
        method: &str,
        params: Value,
    ) -> HostResult<Value> {
        let mut s = self
            .state
            .lock()
            .map_err(|e| HostError::OperationFailed(e.to_string()))?;

        match (domain, method) {
            (ServiceDomain::Hyprland, "workspaces") => {
                Ok(Value::Array(s.hyprland_workspaces.clone()))
            }
            (ServiceDomain::Hyprland, "monitors") => Ok(Value::Array(s.hyprland_monitors.clone())),
            (ServiceDomain::Hyprland, "eval") => {
                let expr = params
                    .as_str()
                    .map(str::to_owned)
                    .or_else(|| {
                        params
                            .as_array()
                            .and_then(|arr| arr.first())
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                    })
                    .unwrap_or_default();
                s.eval_calls.push(expr);
                match s.eval_behavior.clone() {
                    EvalBehavior::OkString(reply) => Ok(Value::String(reply)),
                    EvalBehavior::HostErr(msg) => Err(HostError::OperationFailed(msg)),
                }
            }
            (ServiceDomain::Hyprland, "dispatch") => Ok(json!({ "ok": true })),
            _ => Ok(Value::Null),
        }
    }
}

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

fn find_by_key<'a>(root: &'a ViewNode, key: &str) -> Option<&'a ViewNode> {
    let mut all = Vec::new();
    collect_nodes(root, &mut all);
    all.into_iter().find(|n| node_key(n) == Some(key))
}

fn load_workspaces_ext(host: Arc<MasterMockHost>) -> ExtensionManager {
    let mut mgr = ExtensionManager::with_dirs(host, Some(extensions_dir()), None);
    let errs = mgr.discover_and_load();
    assert!(
        errs.is_empty(),
        "expected zero extension load errors, got: {errs:?}"
    );
    mgr
}

#[test]
fn query_layout_recognizes_master_and_renders_glyph_and_tooltip() {
    let host = MasterMockHost::new();
    let mut mgr = load_workspaces_ext(host.clone());
    let dp1_ctx = MonitorCtx {
        monitor_name: "DP-1".to_owned(),
        ..MonitorCtx::default()
    };

    let node = mgr
        .render_bar("omarchy.workspaces", &dp1_ctx)
        .expect("DP-1 workspaces node");

    match find_by_key(&node, "ws-2") {
        Some(ViewNode::BarIconButton {
            glyph,
            active,
            props,
            ..
        }) => {
            assert!(*active);
            assert_eq!(glyph.as_deref(), Some(MASTER_GLYPH));
            assert_eq!(
                props.events.tooltip.as_deref(),
                Some("Workspace 2 (master)")
            );
            assert_eq!(
                props.events.on_press.as_ref().map(|a| a.handler.as_str()),
                Some("toggle_layout")
            );
        }
        other => panic!("expected active ws-2 BarIconButton with master glyph, got {other:?}"),
    }

    // Verify case-insensitive / whitespace-trimmed "  MASTER \n" on workspace 3
    host.with_state(|s| {
        s.hyprland_monitors[0]
            .as_object_mut()
            .expect("monitor object")
            .insert("active_workspace_id".to_owned(), json!(3));
    });
    mgr.on_event("hyprland.workspacev2", json!({ "id": 3 }));
    let node_ws3 = mgr
        .render_bar("omarchy.workspaces", &dp1_ctx)
        .expect("DP-1 render on ws-3");
    match find_by_key(&node_ws3, "ws-3") {
        Some(ViewNode::BarIconButton {
            glyph,
            active,
            props,
            ..
        }) => {
            assert!(*active);
            assert_eq!(glyph.as_deref(), Some(MASTER_GLYPH));
            assert_eq!(
                props.events.tooltip.as_deref(),
                Some("Workspace 3 (master)")
            );
        }
        other => panic!("expected active ws-3 BarIconButton with master glyph, got {other:?}"),
    }
}

#[test]
fn toggle_layout_cycles_full_four_way_rotation_with_eval_and_persistence() {
    let host = MasterMockHost::new();
    let mut mgr = load_workspaces_ext(host.clone());
    let dp1_ctx = MonitorCtx {
        monitor_name: "DP-1".to_owned(),
        ..MonitorCtx::default()
    };

    // Initial render queries ws-2 -> master
    let initial = mgr
        .render_bar("omarchy.workspaces", &dp1_ctx)
        .expect("initial DP-1 render");
    match find_by_key(&initial, "ws-2") {
        Some(ViewNode::BarIconButton { glyph, props, .. }) => {
            assert_eq!(glyph.as_deref(), Some(MASTER_GLYPH));
            assert_eq!(
                props.events.tooltip.as_deref(),
                Some("Workspace 2 (master)")
            );
        }
        other => panic!("expected initial ws-2 master button, got {other:?}"),
    }

    let expected_steps = [
        ("dwindle", DWINDLE_GLYPH),
        ("scrolling", SCROLLING_GLYPH),
        ("floating", FLOATING_GLYPH),
        ("master", MASTER_GLYPH),
    ];

    for (idx, (expected_mode, expected_glyph)) in expected_steps.iter().enumerate() {
        mgr.on_action(
            "omarchy.workspaces",
            "toggle_layout",
            json!({ "id": 2, "monitor": "DP-1" }),
        )
        .expect("toggle_layout action failed");

        let expected_expr =
            format!("o.workspace_mode({{ workspace = \"2\", mode = \"{expected_mode}\" }})");
        let expected_path = "/home/tester/.local/state/omarchy/workspace-layouts/2.lua";
        let expected_file_content = format!("{expected_expr}\n");

        host.with_state(|s| {
            assert_eq!(s.eval_calls.len(), idx + 1);
            assert_eq!(s.eval_calls[idx], expected_expr);
            assert_eq!(s.written_files.len(), idx + 1);
            assert_eq!(s.written_files[idx].0, expected_path);
            assert_eq!(s.written_files[idx].1, expected_file_content);
            assert!(
                !s.process_runs
                    .iter()
                    .any(|r| r.program == "omarchy-hyprland-workspace-layout-toggle"),
                "legacy toggle script should not run when hyprland.eval succeeds"
            );
        });

        let rendered = mgr
            .render_bar("omarchy.workspaces", &dp1_ctx)
            .expect("render after toggle");
        let expected_tooltip = format!("Workspace 2 ({expected_mode})");
        match find_by_key(&rendered, "ws-2") {
            Some(ViewNode::BarIconButton { glyph, props, .. }) => {
                assert_eq!(glyph.as_deref(), Some(*expected_glyph));
                assert_eq!(
                    props.events.tooltip.as_deref(),
                    Some(expected_tooltip.as_str())
                );
            }
            other => panic!("expected ws-2 button for {expected_mode}, got {other:?}"),
        }
    }

    // IPC refresh invalidates layout cache and re-queries persisted master state cleanly
    let ipc_res = mgr
        .on_ipc("omarchy.workspaces", "refresh", vec![])
        .expect("IPC refresh failed");
    assert_eq!(ipc_res.get("ok"), Some(&Value::Bool(true)));
    let after_refresh = mgr
        .render_bar("omarchy.workspaces", &dp1_ctx)
        .expect("render after refresh");
    match find_by_key(&after_refresh, "ws-2") {
        Some(ViewNode::BarIconButton { glyph, props, .. }) => {
            assert_eq!(glyph.as_deref(), Some(MASTER_GLYPH));
            assert_eq!(
                props.events.tooltip.as_deref(),
                Some("Workspace 2 (master)")
            );
        }
        other => panic!("expected persisted master layout after refresh, got {other:?}"),
    }
}

#[test]
fn toggle_layout_falls_back_to_legacy_script_when_eval_errors() {
    let host = MasterMockHost::new();
    host.with_state(|s| {
        s.eval_behavior = EvalBehavior::HostErr("hyprland eval unavailable".to_owned());
        s.hyprland_monitors[0]
            .as_object_mut()
            .expect("monitor object")
            .insert("active_workspace_id".to_owned(), json!(1));
        s.active_workspace_for_legacy_toggle = 1;
    });

    let mut mgr = load_workspaces_ext(host.clone());
    let dp1_ctx = MonitorCtx {
        monitor_name: "DP-1".to_owned(),
        ..MonitorCtx::default()
    };

    let initial = mgr
        .render_bar("omarchy.workspaces", &dp1_ctx)
        .expect("initial render");
    match find_by_key(&initial, "ws-1") {
        Some(ViewNode::BarIconButton { glyph, .. }) => {
            assert_eq!(glyph.as_deref(), Some(DWINDLE_GLYPH));
        }
        other => panic!("expected initial ws-1 dwindle glyph, got {other:?}"),
    }

    mgr.on_action(
        "omarchy.workspaces",
        "toggle_layout",
        json!({ "id": 1, "monitor": "DP-1" }),
    )
    .expect("toggle_layout fallback failed");

    host.with_state(|s| {
        assert_eq!(s.eval_calls.len(), 1);
        assert!(
            s.written_files.is_empty(),
            "must not write layout state file when eval fails"
        );
        assert!(
            s.process_runs
                .iter()
                .any(|r| r.program == "omarchy-hyprland-workspace-layout-toggle"),
            "expected fallback call to omarchy-hyprland-workspace-layout-toggle"
        );
    });

    let after_fallback = mgr
        .render_bar("omarchy.workspaces", &dp1_ctx)
        .expect("render after fallback");
    match find_by_key(&after_fallback, "ws-1") {
        Some(ViewNode::BarIconButton { glyph, props, .. }) => {
            assert_eq!(glyph.as_deref(), Some(SCROLLING_GLYPH));
            assert_eq!(
                props.events.tooltip.as_deref(),
                Some("Workspace 1 (scrolling)")
            );
        }
        other => panic!("expected scrolling glyph after legacy fallback, got {other:?}"),
    }
}

#[test]
fn toggle_layout_falls_back_when_eval_returns_error_string() {
    let host = MasterMockHost::new();
    host.with_state(|s| {
        s.eval_behavior = EvalBehavior::OkString(
            "[string \"eval\"]:1: attempt to index a nil value (global 'o')".to_owned(),
        );
        s.hyprland_monitors[0]
            .as_object_mut()
            .expect("monitor object")
            .insert("active_workspace_id".to_owned(), json!(1));
        s.active_workspace_for_legacy_toggle = 1;
    });

    let mut mgr = load_workspaces_ext(host.clone());
    let dp1_ctx = MonitorCtx {
        monitor_name: "DP-1".to_owned(),
        ..MonitorCtx::default()
    };

    let _ = mgr
        .render_bar("omarchy.workspaces", &dp1_ctx)
        .expect("initial render");

    mgr.on_action(
        "omarchy.workspaces",
        "toggle_layout",
        json!({ "id": 1, "monitor": "DP-1" }),
    )
    .expect("toggle_layout error-string fallback failed");

    host.with_state(|s| {
        assert_eq!(s.eval_calls.len(), 1);
        assert!(
            s.written_files.is_empty(),
            "must not persist state file when eval returns a Lua error string"
        );
        assert!(
            s.process_runs
                .iter()
                .any(|r| r.program == "omarchy-hyprland-workspace-layout-toggle"),
            "expected legacy toggle fallback when eval returns error string"
        );
    });

    let after_fallback = mgr
        .render_bar("omarchy.workspaces", &dp1_ctx)
        .expect("render after error-string fallback");
    match find_by_key(&after_fallback, "ws-1") {
        Some(ViewNode::BarIconButton { glyph, props, .. }) => {
            assert_eq!(glyph.as_deref(), Some(SCROLLING_GLYPH));
            assert_eq!(
                props.events.tooltip.as_deref(),
                Some("Workspace 1 (scrolling)")
            );
        }
        other => panic!("expected scrolling glyph after error-string fallback, got {other:?}"),
    }
}

#[test]
fn multi_monitor_toggle_layout_eval_and_fallback_cache_invalidation() {
    let host = MasterMockHost::new();
    host.with_state(|s| {
        s.files.insert(
            "/home/tester/.local/state/omarchy/monitors/workspaces".to_owned(),
            b"0\tDP-1\n1\tHDMI-A-1\n".to_vec(),
        );
        s.hyprland_workspaces = vec![
            json!({ "id": 1, "name": "1", "windows": 2, "monitor": "DP-1" }),
            json!({ "id": 11, "name": "11", "windows": 1, "monitor": "HDMI-A-1" }),
        ];
        s.hyprland_monitors = vec![
            json!({
                "id": 0,
                "name": "DP-1",
                "width": 2560,
                "height": 1440,
                "scale": 1.0,
                "active_workspace_id": 1,
                "focused": true
            }),
            json!({
                "id": 1,
                "name": "HDMI-A-1",
                "width": 1920,
                "height": 1080,
                "scale": 1.0,
                "active_workspace_id": 11,
                "focused": false
            }),
        ];
        s.workspace_layouts.insert(1, "dwindle".to_owned());
        s.workspace_layouts.insert(11, "master".to_owned());
        s.active_workspace_for_legacy_toggle = 1;
    });

    let mut mgr = load_workspaces_ext(host.clone());
    let dp1_ctx = MonitorCtx {
        monitor_name: "DP-1".to_owned(),
        ..MonitorCtx::default()
    };
    let hdmi_ctx = MonitorCtx {
        monitor_name: "HDMI-A-1".to_owned(),
        ..MonitorCtx::default()
    };

    // Prime caches on both monitors: DP-1 ws-1 = dwindle, HDMI-A-1 ws-11 = master
    let dp1_initial = mgr
        .render_bar("omarchy.workspaces", &dp1_ctx)
        .expect("initial DP-1 render");
    match find_by_key(&dp1_initial, "ws-1") {
        Some(ViewNode::BarIconButton { glyph, .. }) => {
            assert_eq!(glyph.as_deref(), Some(DWINDLE_GLYPH));
        }
        other => panic!("expected initial DP-1 ws-1 dwindle glyph, got {other:?}"),
    }
    let hdmi_initial = mgr
        .render_bar("omarchy.workspaces", &hdmi_ctx)
        .expect("initial HDMI-A-1 render");
    match find_by_key(&hdmi_initial, "ws-11") {
        Some(ViewNode::BarIconButton { glyph, .. }) => {
            assert_eq!(glyph.as_deref(), Some(MASTER_GLYPH));
        }
        other => panic!("expected initial HDMI-A-1 ws-11 master glyph, got {other:?}"),
    }

    let dp1_queries_before = host.with_state(|s| {
        s.process_runs
            .iter()
            .filter(|r| {
                r.program == "omarchy-hyprland-workspace-layout-current"
                    && r.args.first().map(String::as_str) == Some("1")
            })
            .count()
    });

    // (a) Eval path on non-focused monitor HDMI-A-1 ws-11: targets ws-11, persists 11.lua,
    // and leaves DP-1's ws-1 cache untouched.
    mgr.on_action(
        "omarchy.workspaces",
        "toggle_layout",
        json!({ "id": 11, "monitor": "HDMI-A-1" }),
    )
    .expect("HDMI-A-1 toggle_layout eval failed");

    let expected_expr = "o.workspace_mode({ workspace = \"11\", mode = \"dwindle\" })";
    host.with_state(|s| {
        assert_eq!(s.eval_calls, vec![expected_expr.to_owned()]);
        assert_eq!(
            s.written_files,
            vec![(
                "/home/tester/.local/state/omarchy/workspace-layouts/11.lua".to_owned(),
                format!("{expected_expr}\n"),
            )]
        );
    });

    let hdmi_after_eval = mgr
        .render_bar("omarchy.workspaces", &hdmi_ctx)
        .expect("HDMI-A-1 render after eval");
    match find_by_key(&hdmi_after_eval, "ws-11") {
        Some(ViewNode::BarIconButton { glyph, props, .. }) => {
            assert_eq!(glyph.as_deref(), Some(DWINDLE_GLYPH));
            assert_eq!(
                props.events.tooltip.as_deref(),
                Some("Workspace 11 (dwindle)")
            );
        }
        other => panic!("expected HDMI-A-1 ws-11 dwindle glyph after eval, got {other:?}"),
    }

    // Re-rendering DP-1 should still hit ws-1's cache (no extra query for ws-1).
    mgr.invalidate_render_cache("omarchy.workspaces");
    let dp1_after_eval = mgr
        .render_bar("omarchy.workspaces", &dp1_ctx)
        .expect("DP-1 render after HDMI-A-1 eval");
    match find_by_key(&dp1_after_eval, "ws-1") {
        Some(ViewNode::BarIconButton { glyph, .. }) => {
            assert_eq!(glyph.as_deref(), Some(DWINDLE_GLYPH));
        }
        other => panic!("expected DP-1 ws-1 still dwindle, got {other:?}"),
    }
    let dp1_queries_after_eval = host.with_state(|s| {
        s.process_runs
            .iter()
            .filter(|r| {
                r.program == "omarchy-hyprland-workspace-layout-current"
                    && r.args.first().map(String::as_str) == Some("1")
            })
            .count()
    });
    assert_eq!(
        dp1_queries_before, dp1_queries_after_eval,
        "successful eval on ws-11 must not disturb DP-1 ws-1 cache"
    );

    // (b) Fallback path when eval fails on non-focused HDMI-A-1 ws-11:
    // the legacy toggle script mutates globally focused ws-1 on DP-1 (dwindle -> scrolling),
    // so full cache invalidation ensures DP-1 re-queries and renders scrolling.
    host.with_state(|s| {
        s.eval_behavior = EvalBehavior::HostErr("hyprland eval unavailable".to_owned());
    });

    mgr.on_action(
        "omarchy.workspaces",
        "toggle_layout",
        json!({ "id": 11, "monitor": "HDMI-A-1" }),
    )
    .expect("HDMI-A-1 toggle_layout fallback failed");

    let dp1_after_fallback = mgr
        .render_bar("omarchy.workspaces", &dp1_ctx)
        .expect("DP-1 render after fallback");
    match find_by_key(&dp1_after_fallback, "ws-1") {
        Some(ViewNode::BarIconButton { glyph, props, .. }) => {
            assert_eq!(glyph.as_deref(), Some(SCROLLING_GLYPH));
            assert_eq!(
                props.events.tooltip.as_deref(),
                Some("Workspace 1 (scrolling)")
            );
        }
        other => panic!(
            "expected DP-1 ws-1 cache to be invalidated and updated to scrolling, got {other:?}"
        ),
    }
}

#[test]
fn toggle_layout_ignores_non_positive_ids_and_handles_missing_id_via_fallback() {
    let host = MasterMockHost::new();
    host.with_state(|s| {
        s.hyprland_monitors[0]
            .as_object_mut()
            .expect("monitor object")
            .insert("active_workspace_id".to_owned(), json!(1));
        s.workspace_layouts.insert(1, "dwindle".to_owned());
        s.active_workspace_for_legacy_toggle = 1;
    });

    let mut mgr = load_workspaces_ext(host.clone());
    let dp1_ctx = MonitorCtx {
        monitor_name: "DP-1".to_owned(),
        ..MonitorCtx::default()
    };
    let _ = mgr
        .render_bar("omarchy.workspaces", &dp1_ctx)
        .expect("initial DP-1 render");

    // Non-positive numeric IDs return early: no eval, no file write, no fallback script.
    for invalid_payload in [
        json!({ "id": 0 }),
        json!({ "id": -1 }),
        json!({ "id": -42, "monitor": "DP-1" }),
        json!({ "id": 0.5 }),
    ] {
        mgr.on_action("omarchy.workspaces", "toggle_layout", invalid_payload)
            .expect("non-positive toggle_layout should not error");
    }

    host.with_state(|s| {
        assert!(
            s.eval_calls.is_empty(),
            "eval must not be invoked for non-positive workspace IDs: {:?}",
            s.eval_calls
        );
        assert!(
            s.written_files.is_empty(),
            "no state files may be written for non-positive workspace IDs: {:?}",
            s.written_files
        );
        assert!(
            !s.process_runs
                .iter()
                .any(|r| r.program == "omarchy-hyprland-workspace-layout-toggle"),
            "legacy toggle script must not run for explicit non-positive workspace IDs"
        );
    });

    // Missing `id` (`{}`) skips eval and state writes, falling back to legacy script
    // and invalidating the cache so ws-1 picks up its toggled layout.
    mgr.on_action("omarchy.workspaces", "toggle_layout", json!({}))
        .expect("missing-id toggle_layout should fall back cleanly");

    host.with_state(|s| {
        assert!(
            s.eval_calls.is_empty(),
            "eval must not be invoked when id is omitted"
        );
        assert!(
            s.written_files.is_empty(),
            "no state files may be written when id is omitted"
        );
        assert!(
            s.process_runs
                .iter()
                .any(|r| r.program == "omarchy-hyprland-workspace-layout-toggle"),
            "missing-id toggle_layout should invoke legacy fallback script"
        );
    });

    let after_missing_id = mgr
        .render_bar("omarchy.workspaces", &dp1_ctx)
        .expect("DP-1 render after missing-id fallback");
    match find_by_key(&after_missing_id, "ws-1") {
        Some(ViewNode::BarIconButton { glyph, props, .. }) => {
            assert_eq!(glyph.as_deref(), Some(SCROLLING_GLYPH));
            assert_eq!(
                props.events.tooltip.as_deref(),
                Some("Workspace 1 (scrolling)")
            );
        }
        other => {
            panic!("expected ws-1 updated to scrolling after missing-id fallback, got {other:?}")
        }
    }
}
