use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use runeshell_luau::{
    Align, EdgeInsets, ExtensionManager, ExtensionStatus, HostBridge, HostError, HostResult,
    IconSource, Justify, ManifestSource, MonitorCtx, PanelCtx, ProcessRunOutput, ProcessRunRequest,
    ServiceDomain, SettingFieldKind, UiCommand, ViewNode,
};
use serde_json::{Value, json};

fn extensions_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions")
}

// ============================================================================
// Mock HostBridge tailored for Tray, MPRIS, Hyprland, Fcitx5 & Process calls
// ============================================================================

#[derive(Default)]
struct MockState {
    configs: HashMap<String, Value>,
    config_patches: Vec<(String, Value)>,
    ui_commands: Vec<(String, UiCommand)>,
    ipc_registered: Vec<(String, String)>,
    tray_items: Vec<Value>,
    dbusmenus: HashMap<String, Value>,
    mpris_players: Vec<Value>,
    mpris_active_key: Option<String>,
    hyprland_devices: Value,
    fcitx5_state: Value,
    xkbcli_stdout: String,
    service_calls: Vec<(String, ServiceDomain, String, Value)>,
    process_runs: Vec<ProcessRunRequest>,
}

struct ExtMockBridge {
    state: Mutex<MockState>,
}

impl ExtMockBridge {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(MockState {
                hyprland_devices: json!({ "keyboards": [], "mice": [] }),
                fcitx5_state: json!({
                    "available": false,
                    "active_im": "",
                    "short_label": "",
                    "is_ime_active": false,
                    "groups": [],
                    "input_methods": []
                }),
                ..MockState::default()
            }),
        })
    }

    fn set_tray_items(&self, items: Vec<Value>) {
        let mut s = self.state.lock().expect("lock mock state");
        s.tray_items = items;
    }

    fn set_dbusmenu(&self, id: &str, tree: Value) {
        let mut s = self.state.lock().expect("lock mock state");
        s.dbusmenus.insert(id.to_owned(), tree);
    }

    fn set_mpris(&self, players: Vec<Value>, active_key: Option<&str>) {
        let mut s = self.state.lock().expect("lock mock state");
        s.mpris_players = players;
        s.mpris_active_key = active_key.map(str::to_owned);
    }

    fn set_hyprland_devices(&self, devices: Value) {
        let mut s = self.state.lock().expect("lock mock state");
        s.hyprland_devices = devices;
    }

    fn set_fcitx5(&self, snapshot: Value) {
        let mut s = self.state.lock().expect("lock mock state");
        s.fcitx5_state = snapshot;
    }

    fn set_xkbcli_stdout(&self, stdout: &str) {
        let mut s = self.state.lock().expect("lock mock state");
        s.xkbcli_stdout = stdout.to_owned();
    }

    fn take_service_calls(&self) -> Vec<(String, ServiceDomain, String, Value)> {
        let mut s = self.state.lock().expect("lock mock state");
        std::mem::take(&mut s.service_calls)
    }

    fn take_ui_commands(&self) -> Vec<(String, UiCommand)> {
        let mut s = self.state.lock().expect("lock mock state");
        std::mem::take(&mut s.ui_commands)
    }

    fn config_patches(&self) -> Vec<(String, Value)> {
        let s = self.state.lock().expect("lock mock state");
        s.config_patches.clone()
    }

    fn process_runs(&self) -> Vec<ProcessRunRequest> {
        let s = self.state.lock().expect("lock mock state");
        s.process_runs.clone()
    }

    fn ipc_registered(&self) -> Vec<(String, String)> {
        let s = self.state.lock().expect("lock mock state");
        s.ipc_registered.clone()
    }
}

impl HostBridge for ExtMockBridge {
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
        s.config_patches.push((ext_id.to_owned(), patch.clone()));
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
        if request.program == "xkbcli" {
            return Ok(ProcessRunOutput {
                exit_code: 0,
                stdout: s.xkbcli_stdout.clone(),
                stderr: String::new(),
                timed_out: false,
            });
        }
        Ok(ProcessRunOutput::default())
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
            (ServiceDomain::Tray, "items") => Ok(Value::Array(s.tray_items.clone())),
            (ServiceDomain::Tray, "open_dbusmenu") => {
                let id = params.as_str().unwrap_or_default();
                if let Some(tree) = s.dbusmenus.get(id) {
                    Ok(tree.clone())
                } else {
                    Err(HostError::NotFound(format!("no dbusmenu for {id}")))
                }
            }
            (
                ServiceDomain::Tray,
                "activate"
                | "secondary_activate"
                | "scroll"
                | "click_menu_item"
                | "context_menu_fallback",
            ) => Ok(json!(true)),

            (ServiceDomain::Mpris, "players") => Ok(Value::Array(s.mpris_players.clone())),
            (ServiceDomain::Mpris, "active") => {
                let active = s
                    .mpris_active_key
                    .as_deref()
                    .and_then(|wanted| {
                        s.mpris_players
                            .iter()
                            .find(|p| p.get("key").and_then(Value::as_str) == Some(wanted))
                    })
                    .or_else(|| s.mpris_players.first())
                    .cloned();
                Ok(active.unwrap_or(Value::Null))
            }
            (ServiceDomain::Mpris, "select") => {
                let key = params.as_str().unwrap_or_default().to_owned();
                s.mpris_active_key = Some(key.clone());
                let found = s
                    .mpris_players
                    .iter()
                    .find(|p| p.get("key").and_then(Value::as_str) == Some(key.as_str()))
                    .cloned()
                    .unwrap_or(Value::Null);
                Ok(found)
            }
            (ServiceDomain::Mpris, "play_pause" | "play" | "pause" | "next" | "previous") => {
                Ok(json!(true))
            }

            (ServiceDomain::Hyprland, "devices") => Ok(s.hyprland_devices.clone()),
            (ServiceDomain::Hyprland, "switch_xkb_layout") => Ok(json!(true)),

            (ServiceDomain::Fcitx5, "state") => Ok(s.fcitx5_state.clone()),
            (ServiceDomain::Fcitx5, "cycle") => {
                let items = s
                    .fcitx5_state
                    .get("input_methods")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                if items.len() > 1 {
                    let current = s
                        .fcitx5_state
                        .get("active_im")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let cur_idx = items
                        .iter()
                        .position(|m| m.get("name").and_then(Value::as_str) == Some(current))
                        .unwrap_or(0);
                    let next_item = &items[(cur_idx + 1) % items.len()];
                    let next_name = next_item
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    let next_short = next_item
                        .get("short_label")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    let is_ime = !next_name.starts_with("keyboard-");
                    if let Some(obj) = s.fcitx5_state.as_object_mut() {
                        obj.insert("active_im".to_owned(), json!(next_name));
                        obj.insert("short_label".to_owned(), json!(next_short));
                        obj.insert("is_ime_active".to_owned(), json!(is_ime));
                    }
                }
                Ok(s.fcitx5_state.clone())
            }
            _ => Err(HostError::Unsupported(format!(
                "{}.{method}",
                domain.as_str()
            ))),
        }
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
        ViewNode::PanelHero {
            trailing: Some(child),
            ..
        }
        | ViewNode::SectionHeader {
            trailing: Some(child),
            ..
        } => collect_nodes(child, out),
        _ => {}
    }
}

fn node_key(node: &ViewNode) -> Option<&str> {
    match node {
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
        | ViewNode::Canvas { props, .. } => props.events.key.as_deref(),
    }
}

fn find_by_key<'a>(root: &'a ViewNode, key: &str) -> Option<&'a ViewNode> {
    let mut all = Vec::new();
    collect_nodes(root, &mut all);
    all.into_iter().find(|n| node_key(n) == Some(key))
}

fn load_manager(host: Arc<ExtMockBridge>) -> ExtensionManager {
    let root = extensions_dir();
    let mut mgr = ExtensionManager::with_dirs(host, Some(root.clone()), None);
    for ext_id in ["omarchy.tray", "omarchy.media", "omarchy.keyboard-layout"] {
        mgr.load_extension_dir(&root.join(ext_id), ManifestSource::Bundled)
            .unwrap_or_else(|err| panic!("unexpected load error for `{ext_id}`: {err}"));
    }
    mgr
}

// ============================================================================
// 1. Discovery & Manifest Schema Validation
// ============================================================================

#[test]
fn discovers_and_validates_all_three_extension_manifests() {
    let host = ExtMockBridge::new();
    let mgr = load_manager(host);

    for ext_id in ["omarchy.tray", "omarchy.media", "omarchy.keyboard-layout"] {
        assert_eq!(
            mgr.extension_status(ext_id),
            Some(&ExtensionStatus::Active),
            "extension '{ext_id}' must load as Active"
        );
    }

    let tray_manifest = mgr
        .extension_manifest("omarchy.tray")
        .expect("omarchy.tray manifest");
    assert_eq!(tray_manifest.defaults.get("pinned"), Some(&json!([])));
    assert_eq!(tray_manifest.defaults.get("hidden"), Some(&json!([])));
    assert_eq!(
        tray_manifest.defaults.get("hideOmarchyOwned"),
        Some(&json!(true))
    );
    assert_eq!(tray_manifest.settings_schema.len(), 3);
    assert_eq!(tray_manifest.settings_schema[0].key, "pinned");
    assert_eq!(
        tray_manifest.settings_schema[0].kind,
        SettingFieldKind::StringList
    );
    assert_eq!(tray_manifest.settings_schema[1].key, "hidden");
    assert_eq!(
        tray_manifest.settings_schema[1].kind,
        SettingFieldKind::StringList
    );
    assert_eq!(tray_manifest.settings_schema[2].key, "hideOmarchyOwned");
    assert_eq!(
        tray_manifest.settings_schema[2].kind,
        SettingFieldKind::Bool
    );

    let media_manifest = mgr
        .extension_manifest("omarchy.media")
        .expect("omarchy.media manifest");
    assert_eq!(
        media_manifest.defaults.get("marqueeEnabled"),
        Some(&json!(true))
    );
    assert_eq!(
        media_manifest.defaults.get("maxLabelWidth"),
        Some(&json!(180))
    );
    assert_eq!(media_manifest.settings_schema.len(), 2);
    assert_eq!(media_manifest.settings_schema[0].key, "marqueeEnabled");
    assert_eq!(
        media_manifest.settings_schema[0].kind,
        SettingFieldKind::Bool
    );
    assert_eq!(media_manifest.settings_schema[1].key, "maxLabelWidth");
    assert_eq!(
        media_manifest.settings_schema[1].kind,
        SettingFieldKind::Int {
            min: Some(80),
            max: Some(360),
            step: Some(10),
            unit: Some("px".to_owned()),
        }
    );
}

// ============================================================================
// 2. System Tray (`omarchy.tray`) Tests
// ============================================================================

fn sample_tray_items() -> Vec<Value> {
    vec![
        json!({
            "service_key": ":1.10/StatusNotifierItem",
            "id": "hokum",
            "title": "Hokum Notifications",
            "status": "active",
            "icon_path": "/usr/share/icons/hokum-symbolic.svg",
            "is_symbolic": true,
            "tooltip_title": "Hokum",
            "item_is_menu": false,
            "menu_path": "/MenuBar"
        }),
        json!({
            "service_key": ":1.11/StatusNotifierItem",
            "id": "steam",
            "title": "Steam",
            "status": "active",
            "icon_path": "/usr/share/icons/steam.png",
            "is_symbolic": false,
            "item_is_menu": true,
            "menu_path": "/MenuBar"
        }),
        json!({
            "service_key": ":1.12/StatusNotifierItem",
            "id": "wine-foobar",
            "title": "Foobar2000",
            "status": "active",
            "icon_name": "audio-x-generic",
            "is_symbolic": false,
            "item_is_menu": false,
            "menu_path": null
        }),
        json!({
            "service_key": ":1.13/StatusNotifierItem",
            "id": "passive-app",
            "title": "Passive App",
            "status": "passive",
            "is_symbolic": false,
            "item_is_menu": false
        }),
        json!({
            "service_key": ":1.14/StatusNotifierItem",
            "id": "localsend",
            "title": "LocalSend",
            "status": "active",
            "is_symbolic": false,
            "item_is_menu": false
        }),
        json!({
            "service_key": ":1.15/StatusNotifierItem",
            "id": "dropbox",
            "title": "Dropbox",
            "status": "active",
            "is_symbolic": false,
            "item_is_menu": false
        }),
        json!({
            "service_key": ":1.16/StatusNotifierItem",
            "id": "superwhisper",
            "title": "Superwhisper",
            "status": "active",
            "is_symbolic": false,
            "item_is_menu": false
        }),
    ]
}

#[test]
fn tray_filtering_pinning_drawer_slot_and_hover_reveal() {
    let host = ExtMockBridge::new();
    host.set_tray_items(sample_tray_items());
    let mut mgr = load_manager(Arc::clone(&host));
    let ctx = MonitorCtx::default();

    // Explicitly pin the mock `hokum` tray item so we verify pinned slot vs collapsed drawer.
    mgr.on_config_changed("omarchy.tray", json!({ "pinned": ["hokum"] }))
        .expect("pin mock tray item");

    // Collapsed by default: pinned `hokum` visible in 27px slot; drawer items hidden;
    // `tray-drawer-slot` container present inside collapsed drawer so LuauStatusBar can splice into it.
    let bar = mgr
        .render_bar("omarchy.tray", &ctx)
        .expect("tray bar ViewNode");

    assert!(
        find_by_key(&bar, "tray-drawer-slot").is_some(),
        "tray-drawer-slot must exist for LuauStatusBar splicing"
    );

    let drawer = find_by_key(&bar, "tray-drawer").expect("tray-drawer wrapper");
    match drawer {
        ViewNode::Row { props, .. } => {
            assert_eq!(props.style.width, Some(0.0));
            assert!(props.style.clip);
        }
        other => panic!("expected tray-drawer Row, got {other:?}"),
    }

    let chevron = find_by_key(&bar, "tray-chevron").expect("tray-chevron");
    match chevron {
        ViewNode::BarIconButton { glyph, .. } => assert_eq!(glyph.as_deref(), Some("<")),
        other => panic!("expected BarIconButton chevron, got {other:?}"),
    }

    // Pinned `hokum` is rendered with symbolic tint, tooltip, and 27px slot.
    let hokum = find_by_key(&bar, "tray-item:hokum").expect("pinned hokum slot");
    match hokum {
        ViewNode::Box { props, children } => {
            assert_eq!(props.style.width, Some(27.0));
            assert_eq!(props.events.tooltip.as_deref(), Some("Hokum"));
            assert!(props.events.on_double_press.is_none());
            match children.first() {
                Some(ViewNode::Image {
                    source,
                    symbolic_tint,
                    props: img_props,
                    ..
                }) => {
                    assert_eq!(source, "/usr/share/icons/hokum-symbolic.svg");
                    assert!(*symbolic_tint);
                    assert_eq!(img_props.style.width, Some(18.0));
                    assert_eq!(img_props.style.height, Some(18.0));
                }
                other => panic!("expected Image child for hokum, got {other:?}"),
            }
        }
        other => panic!("expected Box slot for hokum, got {other:?}"),
    }

    // Drawer items are NOT rendered while collapsed.
    assert!(find_by_key(&bar, "tray-item:steam").is_none());
    assert!(find_by_key(&bar, "tray-item:wine-foobar").is_none());

    // Hover expands drawer: chevron flips to `>`, `steam` and `wine-foobar` appear,
    // while passive + localsend + dropbox + superwhisper stay filtered out.
    mgr.on_action("omarchy.tray", "hover_change", json!({ "hovered": true }))
        .expect("hover open");
    let expanded = mgr
        .render_bar("omarchy.tray", &ctx)
        .expect("expanded tray bar");

    match find_by_key(&expanded, "tray-chevron").expect("chevron") {
        ViewNode::BarIconButton { glyph, .. } => assert_eq!(glyph.as_deref(), Some(">")),
        other => panic!("expected chevron, got {other:?}"),
    }
    assert!(find_by_key(&expanded, "tray-item:steam").is_some());
    let wine = find_by_key(&expanded, "tray-item:wine-foobar").expect("wine item in drawer");
    match wine {
        ViewNode::Box { props, .. } => {
            assert!(
                props.events.on_double_press.is_some(),
                "wine-* items must support double-click activation"
            );
        }
        other => panic!("expected wine Box, got {other:?}"),
    }
    assert!(find_by_key(&expanded, "tray-item:passive-app").is_none());
    assert!(find_by_key(&expanded, "tray-item:localsend").is_none());
    assert!(find_by_key(&expanded, "tray-item:dropbox").is_none());
    assert!(find_by_key(&expanded, "tray-item:superwhisper").is_none());

    // Disabling `hideOmarchyOwned` reveals `dropbox` and `superwhisper` while keeping `localsend` and passive filtered.
    mgr.on_config_changed("omarchy.tray", json!({ "hideOmarchyOwned": false }))
        .expect("config update");
    let with_optional = mgr
        .render_bar("omarchy.tray", &ctx)
        .expect("tray bar with hideOmarchyOwned=false");
    assert!(find_by_key(&with_optional, "tray-item:dropbox").is_some());
    assert!(find_by_key(&with_optional, "tray-item:superwhisper").is_some());
    assert!(find_by_key(&with_optional, "tray-item:localsend").is_none());
    assert!(find_by_key(&with_optional, "tray-item:passive-app").is_none());
}

#[test]
fn tray_icon_sizing_scales_with_bar_thickness_and_renders_cached_pixmap_paths() {
    let host = ExtMockBridge::new();
    host.set_tray_items(vec![
        json!({
            "service_key": ":1.20/StatusNotifierItem",
            "id": "hokum",
            "title": "Steam (Pixmap)",
            "status": "active",
            "icon_path": "/tmp/cache/runeshell/tray-icons/deadbeef.png",
            "is_symbolic": false,
            "item_is_menu": true,
            "menu_path": "/MenuBar"
        }),
        json!({
            "service_key": ":1.21/StatusNotifierItem",
            "id": "fallback-app",
            "title": "Fallback App",
            "status": "active",
            "icon_name": "applications-games",
            "is_symbolic": false,
            "item_is_menu": false
        }),
    ]);

    let mut mgr = load_manager(Arc::clone(&host));
    mgr.on_action("omarchy.tray", "hover_change", json!({ "hovered": true }))
        .expect("expand drawer");

    // Standard 26px bar -> icon is at least 18x18 inside a >= 26px slot.
    let bar_26 = mgr
        .render_bar("omarchy.tray", &MonitorCtx::default())
        .expect("bar at 26px");
    match find_by_key(&bar_26, "tray-item:hokum").expect("pixmap item") {
        ViewNode::Box { props, children } => {
            assert_eq!(props.style.width, Some(27.0));
            assert_eq!(props.style.height, Some(26.0));
            match children.first() {
                Some(ViewNode::Image {
                    source,
                    symbolic_tint,
                    props: img_props,
                    ..
                }) => {
                    assert_eq!(source, "/tmp/cache/runeshell/tray-icons/deadbeef.png");
                    assert!(!*symbolic_tint);
                    assert_eq!(img_props.style.width, Some(18.0));
                    assert_eq!(img_props.style.height, Some(18.0));
                }
                other => panic!("expected Image child, got {other:?}"),
            }
        }
        other => panic!("expected Box slot, got {other:?}"),
    }
    match find_by_key(&bar_26, "tray-item:fallback-app").expect("fallback icon item") {
        ViewNode::Box { children, .. } => match children.first() {
            Some(ViewNode::Icon { source, size, .. }) => {
                assert_eq!(*source, IconSource::Named("applications-games".to_owned()));
                assert_eq!(*size, Some(18.0));
            }
            other => panic!("expected Icon child, got {other:?}"),
        },
        other => panic!("expected Box slot, got {other:?}"),
    }

    // Thicker 36px horizontal bar -> icon scales to floor(36 * 0.65) = 23px, slot = 31px.
    let thick_ctx = MonitorCtx {
        bar_thickness: 36.0,
        ..MonitorCtx::default()
    };
    let bar_36 = mgr
        .render_bar("omarchy.tray", &thick_ctx)
        .expect("bar at 36px");
    match find_by_key(&bar_36, "tray-item:hokum").expect("thick bar item") {
        ViewNode::Box { props, children } => {
            assert_eq!(props.style.width, Some(31.0));
            assert_eq!(props.style.height, Some(36.0));
            match children.first() {
                Some(ViewNode::Image {
                    props: img_props, ..
                }) => {
                    assert_eq!(img_props.style.width, Some(23.0));
                    assert_eq!(img_props.style.height, Some(23.0));
                }
                other => panic!("expected Image child, got {other:?}"),
            }
        }
        other => panic!("expected Box slot, got {other:?}"),
    }

    // Vertical 36px bar -> slot flips width/height (36x31) while keeping 23x23 icon.
    let vert_ctx = MonitorCtx {
        bar_thickness: 36.0,
        vertical: true,
        ..MonitorCtx::default()
    };
    let bar_vert = mgr
        .render_bar("omarchy.tray", &vert_ctx)
        .expect("vertical bar");
    match find_by_key(&bar_vert, "tray-item:hokum").expect("vertical bar item") {
        ViewNode::Box { props, .. } => {
            assert_eq!(props.style.width, Some(36.0));
            assert_eq!(props.style.height, Some(31.0));
        }
        other => panic!("expected vertical Box slot, got {other:?}"),
    }

    // Manage Tray popup renders cached PNG icon_path at 18x18.
    mgr.on_action("omarchy.tray", "toggle_manage", Value::Null)
        .expect("open manage tray");
    let manage = mgr
        .render_panel("omarchy.tray", &PanelCtx::default())
        .expect("manage tray popup");
    match find_by_key(&manage, "tray-manage-row:hokum").expect("manage row") {
        ViewNode::Row { children, .. } => match children.first() {
            Some(ViewNode::Image {
                source,
                symbolic_tint,
                props: img_props,
                ..
            }) => {
                assert_eq!(source, "/tmp/cache/runeshell/tray-icons/deadbeef.png");
                assert!(!*symbolic_tint);
                assert_eq!(img_props.style.width, Some(18.0));
                assert_eq!(img_props.style.height, Some(18.0));
            }
            other => panic!("expected 18x18 Image in manage row, got {other:?}"),
        },
        other => panic!("expected manage Row, got {other:?}"),
    }
}

#[test]
fn tray_item_interactions_dbusmenu_submenu_drilldown_and_manage_persistence() {
    let host = ExtMockBridge::new();
    host.set_tray_items(sample_tray_items());
    host.set_dbusmenu(
        ":1.11/StatusNotifierItem",
        json!({
            "id": 0,
            "label": "",
            "enabled": true,
            "visible": true,
            "is_separator": false,
            "children": [
                {
                    "id": 10,
                    "label": "_Library",
                    "enabled": true,
                    "visible": true,
                    "toggle_type": "checkmark",
                    "toggle_state": 1,
                    "is_separator": false,
                    "children": []
                },
                {
                    "id": 11,
                    "label": "",
                    "enabled": true,
                    "visible": true,
                    "is_separator": true,
                    "children": []
                },
                {
                    "id": 12,
                    "label": "Status",
                    "enabled": true,
                    "visible": true,
                    "is_separator": false,
                    "children": [
                        {
                            "id": 21,
                            "label": "Online",
                            "enabled": true,
                            "visible": true,
                            "toggle_type": "radio",
                            "toggle_state": 1,
                            "is_separator": false,
                            "children": []
                        },
                        {
                            "id": 22,
                            "label": "Invisible",
                            "enabled": true,
                            "visible": true,
                            "is_separator": false,
                            "children": []
                        }
                    ]
                },
                {
                    "id": 13,
                    "label": "Disabled Option",
                    "enabled": false,
                    "visible": true,
                    "is_separator": false,
                    "children": []
                }
            ]
        }),
    );

    let mut mgr = load_manager(Arc::clone(&host));
    let _ = host.take_service_calls();
    let _ = host.take_ui_commands();

    // Left click on normal item (`hokum`) -> activate
    mgr.on_action(
        "omarchy.tray",
        "item_activate",
        json!({ "id": ":1.10/StatusNotifierItem", "only_menu": false, "has_menu": true }),
    )
    .expect("activate hokum");

    // Double click on wine item -> activate
    mgr.on_action(
        "omarchy.tray",
        "item_double_activate",
        json!({ "id": ":1.12/StatusNotifierItem" }),
    )
    .expect("double activate wine");

    // Middle click -> secondary_activate
    mgr.on_action(
        "omarchy.tray",
        "item_secondary_activate",
        json!({ "id": ":1.10/StatusNotifierItem" }),
    )
    .expect("secondary activate");

    // Wheel -> scroll
    mgr.on_action(
        "omarchy.tray",
        "item_scroll",
        json!({ "id": ":1.10/StatusNotifierItem", "step_y": -1, "direction": "up" }),
    )
    .expect("scroll tray item");

    // Right click on item without DBusMenu -> context_menu_fallback
    mgr.on_action(
        "omarchy.tray",
        "item_context_menu",
        json!({ "id": ":1.12/StatusNotifierItem", "has_menu": false }),
    )
    .expect("context menu fallback");

    let calls = host.take_service_calls();
    assert!(calls.iter().any(|(_, d, m, p)| {
        *d == ServiceDomain::Tray
            && m == "activate"
            && p == &json!([":1.10/StatusNotifierItem", 0, 0])
    }));
    assert!(calls.iter().any(|(_, d, m, p)| {
        *d == ServiceDomain::Tray
            && m == "activate"
            && p == &json!([":1.12/StatusNotifierItem", 0, 0])
    }));
    assert!(calls.iter().any(|(_, d, m, p)| {
        *d == ServiceDomain::Tray
            && m == "secondary_activate"
            && p == &json!([":1.10/StatusNotifierItem", 0, 0])
    }));
    assert!(calls.iter().any(|(_, d, m, p)| {
        *d == ServiceDomain::Tray
            && m == "scroll"
            && p == &json!([":1.10/StatusNotifierItem", -1, "vertical"])
    }));
    assert!(calls.iter().any(|(_, d, m, p)| {
        *d == ServiceDomain::Tray
            && m == "context_menu_fallback"
            && p == &json!([":1.12/StatusNotifierItem", 0, 0])
    }));

    // Left click on `only_menu` item (`steam`) opens DBusMenu PopupCard body sized to inner card bounds (202px, max 390px).
    mgr.on_action(
        "omarchy.tray",
        "item_activate",
        json!({
            "id": ":1.11/StatusNotifierItem",
            "title": "Steam",
            "only_menu": true,
            "has_menu": true
        }),
    )
    .expect("open steam menu");

    let ui_cmds = host.take_ui_commands();
    assert!(ui_cmds.iter().any(|(_, c)| matches!(
        c,
        UiCommand::OpenPopup { popup_id: Some(id), .. } if id == "dbusmenu"
    )));

    let dbusmenu_ctx = PanelCtx {
        width: 202.0,
        max_height: 390.0,
        ..PanelCtx::default()
    };
    let menu_panel = mgr
        .render_panel("omarchy.tray", &dbusmenu_ctx)
        .expect("dbusmenu popup");
    match &menu_panel {
        ViewNode::Col { props, .. } => {
            assert_eq!(props.style.width, Some(202.0));
            assert_eq!(props.style.max_height, Some(390.0));
            assert_eq!(props.style.bg, None);
            assert_eq!(props.style.border_width, None);
            assert_eq!(props.style.padding, None);
        }
        other => panic!("expected dbusmenu Col, got {other:?}"),
    }

    // Checkmark item strips `_` mnemonic and carries `✓` + `checked = true`.
    match find_by_key(&menu_panel, "tray-menu-item:10").expect("library row") {
        ViewNode::MenuRow {
            label,
            icon,
            checked,
            ..
        } => {
            assert_eq!(label, "Library");
            assert_eq!(icon.as_deref(), Some("✓"));
            assert!(*checked);
        }
        other => panic!("expected MenuRow, got {other:?}"),
    }

    // Disabled item is dimmed and has no `on_press`.
    match find_by_key(&menu_panel, "tray-menu-item:13").expect("disabled row") {
        ViewNode::MenuRow {
            disabled, props, ..
        } => {
            assert!(*disabled);
            assert!(props.style.opacity.is_some_and(|op| op < 0.8));
            assert!(props.events.on_press.is_none());
        }
        other => panic!("expected disabled MenuRow, got {other:?}"),
    }

    // Submenu drill-down: push submenu 12 ("Status") -> shows `‹ Back` header and child items.
    mgr.on_action(
        "omarchy.tray",
        "menu_push_submenu",
        json!({ "menu_id": 12, "label": "Status" }),
    )
    .expect("push submenu");

    let sub_panel = mgr
        .render_panel("omarchy.tray", &PanelCtx::default())
        .expect("submenu popup");
    match find_by_key(&sub_panel, "tray-menu-back").expect("back header") {
        ViewNode::MenuRow {
            label,
            trailing_text,
            ..
        } => {
            assert_eq!(label, "‹ Back");
            assert_eq!(trailing_text.as_deref(), Some("Status"));
        }
        other => panic!("expected back MenuRow, got {other:?}"),
    }
    assert!(find_by_key(&sub_panel, "tray-menu-item:21").is_some());
    assert!(find_by_key(&sub_panel, "tray-menu-item:22").is_some());

    // Pop back to root menu.
    mgr.on_action("omarchy.tray", "menu_back", Value::Null)
        .expect("pop submenu");
    let popped = mgr
        .render_panel("omarchy.tray", &PanelCtx::default())
        .expect("root menu again");
    assert!(find_by_key(&popped, "tray-menu-back").is_none());
    assert!(find_by_key(&popped, "tray-menu-item:10").is_some());

    // Clicking leaf item invokes `tray.click_menu_item` and closes popup.
    let _ = host.take_service_calls();
    let _ = host.take_ui_commands();
    mgr.on_action("omarchy.tray", "menu_click_item", json!({ "menu_id": 10 }))
        .expect("click menu item");
    assert!(host.take_service_calls().iter().any(|(_, d, m, p)| {
        *d == ServiceDomain::Tray
            && m == "click_menu_item"
            && p == &json!([":1.11/StatusNotifierItem", 10])
    }));
    assert!(host.take_ui_commands().iter().any(|(_, c)| matches!(
        c,
        UiCommand::ClosePopup { popup_id: Some(id) } if id == "dbusmenu"
    )));

    // Chevron opens Manage Tray PopupCard body sized to inner card bounds (270px, max 390px) with Hide/Show (\u{f06e}) and Pin/Unpin (\u{f08d}).
    mgr.on_action("omarchy.tray", "toggle_manage", Value::Null)
        .expect("open manage tray");
    let manage_ctx = PanelCtx {
        width: 270.0,
        max_height: 390.0,
        ..PanelCtx::default()
    };
    let manage = mgr
        .render_panel("omarchy.tray", &manage_ctx)
        .expect("manage tray popup");
    match &manage {
        ViewNode::Col { props, .. } => {
            assert_eq!(props.style.width, Some(270.0));
            assert_eq!(props.style.max_height, Some(390.0));
            assert_eq!(props.style.bg, None);
            assert_eq!(props.style.border_width, None);
            assert_eq!(props.style.padding, None);
        }
        other => panic!("expected manage Col, got {other:?}"),
    }
    match find_by_key(&manage, "tray-manage-hide:steam").expect("hide btn") {
        ViewNode::Button { icon, .. } => assert_eq!(icon.as_deref(), Some("\u{f06e}")),
        other => panic!("expected hide button, got {other:?}"),
    }
    match find_by_key(&manage, "tray-manage-pin:steam").expect("pin btn") {
        ViewNode::Button { icon, .. } => assert_eq!(icon.as_deref(), Some("\u{f08d}")),
        other => panic!("expected pin button, got {other:?}"),
    }

    // Pinning `steam` and hiding `wine-foobar` persists via `shell.config.update_self`.
    mgr.on_action(
        "omarchy.tray",
        "manage_toggle_pin",
        json!({ "id": "steam" }),
    )
    .expect("pin steam");
    mgr.on_action(
        "omarchy.tray",
        "manage_toggle_hide",
        json!({ "id": "wine-foobar" }),
    )
    .expect("hide wine");

    let patches = host.config_patches();
    assert_eq!(patches.len(), 2);
    assert_eq!(patches[0].0, "omarchy.tray");
    assert_eq!(
        patches[1].1,
        json!({ "pinned": ["steam"], "hidden": ["wine-foobar"] })
    );

    // After closing manage popup, `steam` is now pinned (visible collapsed) and `wine-foobar` stays hidden even on hover.
    mgr.on_action("omarchy.tray", "toggle_manage", Value::Null)
        .expect("close manage");
    let bar_collapsed = mgr
        .render_bar("omarchy.tray", &MonitorCtx::default())
        .expect("collapsed bar after pin");
    assert!(find_by_key(&bar_collapsed, "tray-item:steam").is_some());

    mgr.on_action("omarchy.tray", "hover_change", json!({ "hovered": true }))
        .expect("hover");
    let bar_hovered = mgr
        .render_bar("omarchy.tray", &MonitorCtx::default())
        .expect("hovered bar after hide");
    assert!(find_by_key(&bar_hovered, "tray-item:wine-foobar").is_none());
}

// ============================================================================
// 3. Media Player (`omarchy.media`) Tests
// ============================================================================

fn sample_players() -> Vec<Value> {
    vec![
        json!({
            "bus_name": "org.mpris.MediaPlayer2.spotify",
            "key": "spotify",
            "identity": "Spotify",
            "playback_status": "playing",
            "title": "Lunares",
            "artist": "Atmolifter",
            "album": "Nocturne",
            "art_url": "file:///tmp/lunares.jpg",
            "can_play": true,
            "can_pause": true,
            "can_go_next": true,
            "can_go_previous": false,
            "can_control": true
        }),
        json!({
            "bus_name": "org.mpris.MediaPlayer2.mpv",
            "key": "mpv",
            "identity": "mpv",
            "playback_status": "paused",
            "title": "Demo Reel",
            "artist": "Studio",
            "album": "",
            "art_url": null,
            "can_play": true,
            "can_pause": true,
            "can_go_next": true,
            "can_go_previous": true,
            "can_control": true
        }),
    ]
}

#[test]
fn media_hides_without_metadata_and_controls_marquee_running_state() {
    let host = ExtMockBridge::new();
    let mut mgr = load_manager(Arc::clone(&host));
    let base_ctx = MonitorCtx::default();

    // No players -> returns None (hidden).
    assert!(mgr.render_bar("omarchy.media", &base_ctx).is_none());

    // Player with empty title and artist -> still hidden.
    host.set_mpris(
        vec![json!({
            "key": "empty",
            "identity": "Empty",
            "playback_status": "stopped",
            "title": "   ",
            "artist": ""
        })],
        Some("empty"),
    );
    mgr.on_event("mpris.changed", json!({}));
    assert!(mgr.render_bar("omarchy.media", &base_ctx).is_none());

    // Active playing track -> visible with `󰏤`, marquee `<title>  ·  <artist>`, tooltip `<title> — <artist>`, running (paused=false).
    host.set_mpris(sample_players(), Some("spotify"));
    mgr.on_event("mpris.changed", json!({}));

    let bar = mgr
        .render_bar("omarchy.media", &base_ctx)
        .expect("playing media bar");
    match &bar {
        ViewNode::Row { props, .. } => {
            assert_eq!(
                props.events.tooltip.as_deref(),
                Some("Lunares — Atmolifter")
            );
        }
        other => panic!("expected media Row, got {other:?}"),
    }
    match find_by_key(&bar, "media-status-icon").expect("status icon") {
        ViewNode::Icon {
            source: IconSource::Glyph(g),
            props,
            ..
        } => {
            assert_eq!(g, "󰏤");
            assert_eq!(props.style.opacity, Some(1.0));
        }
        other => panic!("expected playing Icon, got {other:?}"),
    }
    match find_by_key(&bar, "media-marquee").expect("marquee") {
        ViewNode::Marquee {
            text,
            max_width,
            paused,
            ..
        } => {
            assert_eq!(text, "Lunares  ·  Atmolifter");
            assert_eq!(*max_width, Some(180.0));
            assert!(
                !*paused,
                "marquee should run while playing on horizontal visible bar"
            );
        }
        other => panic!("expected Marquee, got {other:?}"),
    }

    // Marquee pauses when vertical, panel_open, fullscreen, marqueeEnabled=false, bar_hidden, or paused player.
    let vertical_bar = mgr
        .render_bar(
            "omarchy.media",
            &MonitorCtx {
                vertical: true,
                ..base_ctx.clone()
            },
        )
        .expect("vertical media");
    match find_by_key(&vertical_bar, "media-marquee").expect("marquee") {
        ViewNode::Marquee { paused, .. } => assert!(*paused, "vertical must pause marquee"),
        other => panic!("expected Marquee, got {other:?}"),
    }

    let panel_open_bar = mgr
        .render_bar(
            "omarchy.media",
            &MonitorCtx {
                panel_open: true,
                ..base_ctx.clone()
            },
        )
        .expect("panel_open media");
    match find_by_key(&panel_open_bar, "media-marquee").expect("marquee") {
        ViewNode::Marquee { paused, .. } => assert!(*paused, "panel_open must pause marquee"),
        other => panic!("expected Marquee, got {other:?}"),
    }

    let fullscreen_bar = mgr
        .render_bar(
            "omarchy.media",
            &MonitorCtx {
                fullscreen: true,
                ..base_ctx.clone()
            },
        )
        .expect("fullscreen media");
    match find_by_key(&fullscreen_bar, "media-marquee").expect("marquee") {
        ViewNode::Marquee { paused, .. } => assert!(*paused, "fullscreen must pause marquee"),
        other => panic!("expected Marquee, got {other:?}"),
    }

    mgr.on_event("bar.visibility", json!({ "hidden": true }));
    let hidden_bar = mgr
        .render_bar("omarchy.media", &base_ctx)
        .expect("bar_hidden media");
    match find_by_key(&hidden_bar, "media-marquee").expect("marquee") {
        ViewNode::Marquee { paused, .. } => assert!(*paused, "bar_hidden must pause marquee"),
        other => panic!("expected Marquee, got {other:?}"),
    }
    mgr.on_event("bar.visibility", json!({ "hidden": false }));

    mgr.on_config_changed(
        "omarchy.media",
        json!({ "marqueeEnabled": false, "maxLabelWidth": 240 }),
    )
    .expect("disable marquee");
    let disabled_bar = mgr
        .render_bar("omarchy.media", &base_ctx)
        .expect("marquee disabled");
    match find_by_key(&disabled_bar, "media-marquee").expect("marquee") {
        ViewNode::Marquee {
            max_width, paused, ..
        } => {
            assert_eq!(*max_width, Some(240.0));
            assert!(*paused, "marqueeEnabled=false must pause marquee");
        }
        other => panic!("expected Marquee, got {other:?}"),
    }

    // Switch to paused player -> icon switches to `󰐊` dimmed and marquee pauses even when marqueeEnabled=true.
    mgr.on_config_changed("omarchy.media", json!({ "marqueeEnabled": true }))
        .expect("enable marquee");
    host.set_mpris(sample_players(), Some("mpv"));
    mgr.on_event("mpris.changed", json!({}));
    let paused_bar = mgr
        .render_bar("omarchy.media", &base_ctx)
        .expect("paused media bar");
    match find_by_key(&paused_bar, "media-status-icon").expect("paused icon") {
        ViewNode::Icon {
            source: IconSource::Glyph(g),
            props,
            ..
        } => {
            assert_eq!(g, "󰐊");
            assert!(props.style.opacity.is_some_and(|op| op < 0.8));
        }
        other => panic!("expected paused Icon, got {other:?}"),
    }
    match find_by_key(&paused_bar, "media-marquee").expect("marquee") {
        ViewNode::Marquee { paused, .. } => assert!(*paused, "paused player must pause marquee"),
        other => panic!("expected Marquee, got {other:?}"),
    }
}

#[test]
fn media_panel_transport_source_switcher_and_ipc_commands() {
    let host = ExtMockBridge::new();
    host.set_mpris(sample_players(), Some("spotify"));
    let mut mgr = load_manager(Arc::clone(&host));

    // Verify `media` IPC target was registered on init.
    assert!(
        host.ipc_registered()
            .iter()
            .any(|(ext, target)| ext == "omarchy.media" && target == "media")
    );

    // Panel fills `panel_ctx.width` cleanly with no duplicate outer card chrome, 64x64 album art,
    // metadata, LTR transport respecting capabilities, and aligned source switcher.
    let media_panel_ctx = PanelCtx {
        width: 290.0,
        ..PanelCtx::default()
    };
    let panel = mgr
        .render_panel("omarchy.media", &media_panel_ctx)
        .expect("media popup panel");
    match &panel {
        ViewNode::Col { props, .. } => {
            assert_eq!(props.style.width, Some(290.0));
            assert_eq!(
                props.style.bg, None,
                "outer LuauPanelSurface provides card bg"
            );
            assert_eq!(
                props.style.border_width, None,
                "outer LuauPanelSurface provides card border"
            );
            assert_eq!(
                props.style.padding, None,
                "outer LuauPanelSurface provides card padding"
            );
        }
        other => panic!("expected media Col, got {other:?}"),
    }
    match find_by_key(&panel, "media-album-art").expect("album art") {
        ViewNode::Image {
            source,
            width,
            height,
            ..
        } => {
            assert_eq!(source, "file:///tmp/lunares.jpg");
            assert_eq!(*width, Some(64.0));
            assert_eq!(*height, Some(64.0));
        }
        other => panic!("expected Image album art, got {other:?}"),
    }
    // `spotify` has `can_go_previous: false` -> Previous button disabled.
    match find_by_key(&panel, "media-btn-previous").expect("prev btn") {
        ViewNode::Button { disabled, icon, .. } => {
            assert!(*disabled);
            assert_eq!(icon.as_deref(), Some("󰒮"));
        }
        other => panic!("expected prev Button, got {other:?}"),
    }
    match find_by_key(&panel, "media-btn-next").expect("next btn") {
        ViewNode::Button { disabled, icon, .. } => {
            assert!(!*disabled);
            assert_eq!(icon.as_deref(), Some("󰒭"));
        }
        other => panic!("expected next Button, got {other:?}"),
    }
    assert!(find_by_key(&panel, "media-sources").is_some());
    assert!(find_by_key(&panel, "media-source:spotify").is_some());
    assert!(find_by_key(&panel, "media-source:mpv").is_some());

    // Clicking source `mpv` switches active player; `mpv` has no `art_url` -> renders 64x64 fallback `󰝚`.
    mgr.on_action("omarchy.media", "select_source", json!({ "key": "mpv" }))
        .expect("select mpv");
    let mpv_panel = mgr
        .render_panel("omarchy.media", &PanelCtx::default())
        .expect("mpv panel");
    assert!(find_by_key(&mpv_panel, "media-album-art-fallback").is_some());

    // Single player hides the source switcher.
    host.set_mpris(vec![sample_players()[0].clone()], Some("spotify"));
    mgr.on_event("mpris.changed", json!({}));
    let single_panel = mgr
        .render_panel("omarchy.media", &PanelCtx::default())
        .expect("single player panel");
    assert!(find_by_key(&single_panel, "media-sources").is_none());

    // Restore two players and test bar interactions + all IPC commands.
    host.set_mpris(sample_players(), Some("spotify"));
    mgr.on_event("mpris.changed", json!({}));
    let _ = host.take_service_calls();
    let _ = host.take_ui_commands();

    mgr.on_action("omarchy.media", "play_pause", Value::Null)
        .expect("bar left click");
    mgr.on_action("omarchy.media", "toggle_panel", Value::Null)
        .expect("bar right click");
    mgr.on_action("omarchy.media", "next", Value::Null)
        .expect("bar middle click");
    mgr.on_action(
        "omarchy.media",
        "wheel",
        json!({ "direction": "up", "step_y": -1 }),
    )
    .expect("wheel up");
    mgr.on_action(
        "omarchy.media",
        "wheel",
        json!({ "direction": "down", "step_y": 1 }),
    )
    .expect("wheel down");

    let bar_calls = host.take_service_calls();
    assert!(
        bar_calls
            .iter()
            .any(|(_, d, m, _)| *d == ServiceDomain::Mpris && m == "play_pause")
    );
    assert!(
        bar_calls
            .iter()
            .any(|(_, d, m, _)| *d == ServiceDomain::Mpris && m == "previous")
    );
    assert!(
        bar_calls
            .iter()
            .filter(|(_, d, m, _)| *d == ServiceDomain::Mpris && m == "next")
            .count()
            >= 2
    );
    assert!(host.take_ui_commands().iter().any(|(_, c)| matches!(
        c,
        UiCommand::TogglePopup { popup_id: Some(id), .. } if id == "media"
    )));

    // Exercise every required `media` IPC action.
    let ping = mgr.on_ipc("media", "ping", vec![]).expect("media ping");
    assert_eq!(ping.get("ok"), Some(&json!(true)));

    let status = mgr.on_ipc("media", "status", vec![]).expect("media status");
    assert_eq!(status.get("active_key"), Some(&json!("spotify")));
    assert_eq!(status.get("title"), Some(&json!("Lunares")));
    assert_eq!(status.get("player_count"), Some(&json!(2)));

    let _ = host.take_service_calls();
    for ipc_action in ["playPause", "next", "previous", "play", "pause"] {
        let resp = mgr
            .on_ipc("media", ipc_action, vec![])
            .expect("media transport ipc");
        assert_eq!(resp.get("ok"), Some(&json!(true)));
    }
    let ipc_calls = host.take_service_calls();
    for expected_method in ["play_pause", "next", "previous", "play", "pause"] {
        assert!(
            ipc_calls
                .iter()
                .any(|(_, d, m, _)| *d == ServiceDomain::Mpris && m == expected_method),
            "missing mpris.{expected_method} from IPC"
        );
    }

    let next_src = mgr
        .on_ipc("media", "sourceNext", vec![])
        .expect("sourceNext");
    assert_eq!(next_src.pointer("/status/active_key"), Some(&json!("mpv")));

    let prev_src = mgr
        .on_ipc("media", "sourcePrevious", vec![])
        .expect("sourcePrevious");
    assert_eq!(
        prev_src.pointer("/status/active_key"),
        Some(&json!("spotify"))
    );

    let explicit_switch = mgr
        .on_ipc("media", "sourceSwitch", vec![json!("mpv")])
        .expect("sourceSwitch explicit");
    assert_eq!(
        explicit_switch.pointer("/status/active_key"),
        Some(&json!("mpv"))
    );

    let switch_prev = mgr
        .on_ipc("media", "sourceSwitchPrevious", vec![])
        .expect("sourceSwitchPrevious");
    assert_eq!(
        switch_prev.pointer("/status/active_key"),
        Some(&json!("spotify"))
    );
}

// ============================================================================
// 4. Keyboard Layout & Fcitx5 (`omarchy.keyboard-layout`) Tests
// ============================================================================

#[test]
fn keyboard_layout_auto_hides_on_single_layout_and_filters_virtual_keyboards() {
    let host = ExtMockBridge::new();
    host.set_hyprland_devices(json!({
        "keyboards": [
            {
                "name": "hl-virtual-keyboard",
                "layout": "us,de,fr",
                "active_keymap": "French",
                "main": false
            },
            {
                "name": "power-button",
                "layout": "us,de",
                "active_keymap": "German",
                "main": false
            },
            {
                "name": "asus-wmi-hotkeys",
                "layout": "us,de",
                "active_keymap": "German",
                "main": false
            },
            {
                "name": "video-bus",
                "layout": "us,de",
                "active_keymap": "German",
                "main": false
            },
            {
                "name": "sleep-button",
                "layout": "us,de",
                "active_keymap": "German",
                "main": false
            },
            {
                "name": "at-translated-set-2-keyboard",
                "layout": "us",
                "active_keymap": "English (US)",
                "main": true
            }
        ],
        "mice": []
    }));

    let mut mgr = load_manager(Arc::clone(&host));
    let ctx = MonitorCtx::default();

    // Only real keyboard has single layout `"us"` and Fcitx5 is unavailable -> auto-hidden (`None`).
    assert!(
        mgr.render_bar("omarchy.keyboard-layout", &ctx).is_none(),
        "must auto-hide when only virtual keyboards have multiple layouts"
    );
    // Built-in layouts must not spawn xkbcli eagerly.
    assert!(host.process_runs().is_empty());
}

#[test]
fn keyboard_layout_multi_xkb_cycling_events_and_lazy_xkbcli_fallback() {
    let host = ExtMockBridge::new();
    host.set_hyprland_devices(json!({
        "keyboards": [
            {
                "name": "hl-virtual-keyboard",
                "layout": "us,de",
                "active_keymap": "English (US)",
                "main": false
            },
            {
                "name": "at-translated-set-2-keyboard",
                "layout": "us,de",
                "active_keymap": "English (US)",
                "main": true
            },
            {
                "name": "keychron-q1-keyboard",
                "layout": "us,de",
                "active_keymap": "English (US)",
                "main": false
            }
        ],
        "mice": []
    }));
    host.set_xkbcli_stdout("layouts:\n  - layout: 'epo'\n    description: 'Esperanto'\n");

    let mut mgr = load_manager(Arc::clone(&host));
    let ctx = MonitorCtx::default();

    let bar = mgr
        .render_bar("omarchy.keyboard-layout", &ctx)
        .expect("multi-layout chip");
    match &bar {
        ViewNode::BarIconButton { label, props, .. } => {
            assert_eq!(label.as_deref(), Some("EN"));
            assert_eq!(
                props.events.tooltip.as_deref(),
                Some("English (US) · Super + I")
            );
        }
        other => panic!("expected BarIconButton, got {other:?}"),
    }
    assert!(
        host.process_runs().is_empty(),
        "xkbcli must not run when built-in map matches"
    );

    // Left click cycles XKB layout across BOTH real keyboards and skips `hl-virtual-keyboard`.
    let _ = host.take_service_calls();
    mgr.on_action("omarchy.keyboard-layout", "cycle_primary", Value::Null)
        .expect("cycle xkb");
    let switches: Vec<Value> = host
        .take_service_calls()
        .into_iter()
        .filter(|(_, d, m, _)| *d == ServiceDomain::Hyprland && m == "switch_xkb_layout")
        .map(|(_, _, _, p)| p)
        .collect();
    assert_eq!(
        switches,
        vec![
            json!(["at-translated-set-2-keyboard", "next"]),
            json!(["keychron-q1-keyboard", "next"]),
        ]
    );

    // `hyprland.activelayout` updates rendered chip to `"DE"` with `"German · Super + I"`.
    mgr.on_event(
        "hyprland.activelayout",
        json!({ "keyboard": "at-translated-set-2-keyboard", "layout": "German" }),
    );
    let german = mgr
        .render_bar("omarchy.keyboard-layout", &ctx)
        .expect("german chip");
    match &german {
        ViewNode::BarIconButton { label, props, .. } => {
            assert_eq!(label.as_deref(), Some("DE"));
            assert_eq!(props.events.tooltip.as_deref(), Some("German · Super + I"));
        }
        other => panic!("expected BarIconButton, got {other:?}"),
    }

    // Exotic layout triggers lazy one-shot `xkbcli list --load-exotic` lookup.
    mgr.on_event(
        "hyprland.activelayout",
        json!({ "keyboard": "at-translated-set-2-keyboard", "layout": "Esperanto" }),
    );
    let epo = mgr
        .render_bar("omarchy.keyboard-layout", &ctx)
        .expect("esperanto chip");
    match &epo {
        ViewNode::BarIconButton { label, props, .. } => {
            assert_eq!(label.as_deref(), Some("EPO"));
            assert_eq!(
                props.events.tooltip.as_deref(),
                Some("Esperanto · Super + I")
            );
        }
        other => panic!("expected BarIconButton, got {other:?}"),
    }
    let runs = host.process_runs();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].program, "xkbcli");
    assert_eq!(runs[0].args, vec!["list", "--load-exotic"]);

    // `hyprland.configreloaded` refreshes devices cleanly.
    host.set_hyprland_devices(json!({
        "keyboards": [
            {
                "name": "at-translated-set-2-keyboard",
                "layout": "us",
                "active_keymap": "English (US)",
                "main": true
            }
        ],
        "mice": []
    }));
    mgr.on_event("hyprland.configreloaded", json!({}));
    assert!(mgr.render_bar("omarchy.keyboard-layout", &ctx).is_none());
}

#[test]
fn keyboard_layout_fcitx5_ime_glyphs_and_left_vs_right_click_cycling() {
    let host = ExtMockBridge::new();
    host.set_hyprland_devices(json!({
        "keyboards": [
            {
                "name": "at-translated-set-2-keyboard",
                "layout": "us",
                "active_keymap": "English (US)",
                "main": true
            }
        ],
        "mice": []
    }));
    host.set_fcitx5(json!({
        "available": true,
        "active_im": "keyboard-us",
        "short_label": "US",
        "is_ime_active": false,
        "groups": [],
        "input_methods": [
            { "name": "keyboard-us", "layout": "", "short_label": "US", "is_keyboard": true },
            { "name": "mozc", "layout": "", "short_label": "あ", "is_keyboard": false },
            { "name": "hangul", "layout": "", "short_label": "한", "is_keyboard": false },
            { "name": "pinyin", "layout": "", "short_label": "拼", "is_keyboard": false },
            { "name": "chewing", "layout": "", "short_label": "注", "is_keyboard": false },
            { "name": "cangjie5", "layout": "", "short_label": "倉", "is_keyboard": false }
        ]
    }));

    let mut mgr = load_manager(Arc::clone(&host));
    let ctx = MonitorCtx::default();

    // Visible even with single XKB layout because Fcitx5 has multiple IMs.
    let initial = mgr
        .render_bar("omarchy.keyboard-layout", &ctx)
        .expect("fcitx5 chip");
    match &initial {
        ViewNode::BarIconButton { label, .. } => assert_eq!(label.as_deref(), Some("EN")),
        other => panic!("expected BarIconButton, got {other:?}"),
    }

    // Left click cycles through all 5 IMEs via `shell.fcitx5.cycle()`.
    let expected_glyphs = [
        ("あ", "Mozc · Super + I"),
        ("한", "Hangul · Super + I"),
        ("拼", "Pinyin · Super + I"),
        ("注", "Chewing · Super + I"),
        ("倉", "Cangjie5 · Super + I"),
    ];
    for (glyph, tooltip) in expected_glyphs {
        mgr.on_action("omarchy.keyboard-layout", "cycle_primary", Value::Null)
            .expect("cycle fcitx5 im");
        let node = mgr
            .render_bar("omarchy.keyboard-layout", &ctx)
            .expect("ime chip");
        match &node {
            ViewNode::BarIconButton { label, props, .. } => {
                assert_eq!(label.as_deref(), Some(glyph));
                assert_eq!(props.events.tooltip.as_deref(), Some(tooltip));
            }
            other => panic!("expected BarIconButton, got {other:?}"),
        }
    }

    // Right/Middle click (`cycle_xkb`) cycles XKB layout even while multi-IM is active.
    let _ = host.take_service_calls();
    mgr.on_action("omarchy.keyboard-layout", "cycle_xkb", Value::Null)
        .expect("right click cycles xkb");
    let calls = host.take_service_calls();
    assert!(calls.iter().any(|(_, d, m, p)| {
        *d == ServiceDomain::Hyprland
            && m == "switch_xkb_layout"
            && p == &json!(["at-translated-set-2-keyboard", "next"])
    }));

    // `fcitx5.changed` event updates glyph immediately.
    mgr.on_event(
        "fcitx5.changed",
        json!({
            "available": true,
            "active_im": "mozc",
            "short_label": "あ",
            "is_ime_active": true,
            "input_methods": [
                { "name": "keyboard-us", "layout": "", "short_label": "US", "is_keyboard": true },
                { "name": "mozc", "layout": "", "short_label": "あ", "is_keyboard": false }
            ]
        }),
    );
    let updated = mgr
        .render_bar("omarchy.keyboard-layout", &ctx)
        .expect("updated mozc chip");
    match &updated {
        ViewNode::BarIconButton { label, .. } => assert_eq!(label.as_deref(), Some("あ")),
        other => panic!("expected BarIconButton, got {other:?}"),
    }

    // Partial `fcitx5.changed` payload without `input_methods` must merge onto existing snapshot
    // rather than wiping `input_methods` and hiding the widget.
    mgr.on_event("fcitx5.changed", json!({ "active_im": "hangul" }));
    let merged = mgr
        .render_bar("omarchy.keyboard-layout", &ctx)
        .expect("partial fcitx5 event must preserve input_methods");
    match &merged {
        ViewNode::BarIconButton { label, props, .. } => {
            assert_eq!(label.as_deref(), Some("한"));
            assert_eq!(props.events.tooltip.as_deref(), Some("Hangul · Super + I"));
        }
        other => panic!("expected BarIconButton, got {other:?}"),
    }
}

// ============================================================================
// 5. Regression Tests (Panel ID Preservation, Compact Widths, Host Dismiss Sync,
//    can_control Gating, Double-Quoted / Multi-Section xkbcli Parsing)
// ============================================================================

#[test]
fn tray_panel_id_preservation_compact_buttons_and_host_dismiss_sync() {
    let host = ExtMockBridge::new();
    host.set_tray_items(sample_tray_items());
    host.set_dbusmenu(
        ":1.11/StatusNotifierItem",
        json!({
            "id": 0,
            "children": [
                { "id": 10, "label": "Open", "enabled": true, "visible": true, "is_separator": false, "children": [] }
            ]
        }),
    );

    let mut mgr = load_manager(Arc::clone(&host));
    let host_panel_ctx = PanelCtx {
        panel_id: Some("omarchy.tray".to_owned()),
        ..PanelCtx::default()
    };

    // Opening Manage Tray must render when host passes `panel_id = Some("omarchy.tray")`.
    mgr.on_action("omarchy.tray", "toggle_manage", Value::Null)
        .expect("open manage");
    let manage = mgr
        .render_panel("omarchy.tray", &host_panel_ctx)
        .expect("manage panel must render for panel_id = 'omarchy.tray'");
    assert_eq!(node_key(&manage), Some("tray-manage-popup"));

    // Manage Tray icon-only buttons must carry symmetric 28x28 dimensions so icons stay centered and siblings aren't crushed.
    match find_by_key(&manage, "tray-manage-hide:steam").expect("hide btn") {
        ViewNode::Button { props, .. } => {
            assert_eq!(props.style.width, Some(28.0));
            assert_eq!(props.style.height, Some(28.0));
        }
        other => panic!("expected Button, got {other:?}"),
    }
    match find_by_key(&manage, "tray-manage-pin:steam").expect("pin btn") {
        ViewNode::Button { props, .. } => {
            assert_eq!(props.style.width, Some(28.0));
            assert_eq!(props.style.height, Some(28.0));
        }
        other => panic!("expected Button, got {other:?}"),
    }

    // Host marks `panel_open = true`, then switches directly to DBusMenu: `saw_host_panel_open`
    // must reset so rendering with `panel_open = false` before host catches up doesn't kill the new popup.
    let bar_open = mgr
        .render_bar(
            "omarchy.tray",
            &MonitorCtx {
                panel_open: true,
                ..MonitorCtx::default()
            },
        )
        .expect("bar while host panel_open=true");
    match find_by_key(&bar_open, "tray-chevron").expect("chevron") {
        ViewNode::BarIconButton { glyph, .. } => assert_eq!(glyph.as_deref(), Some(">")),
        other => panic!("expected chevron, got {other:?}"),
    }

    mgr.on_action(
        "omarchy.tray",
        "item_context_menu",
        json!({ "id": ":1.11/StatusNotifierItem", "title": "Steam", "has_menu": true }),
    )
    .expect("switch to dbusmenu");
    let dbusmenu = mgr
        .render_panel("omarchy.tray", &host_panel_ctx)
        .expect("dbusmenu must render for panel_id = 'omarchy.tray'");
    assert_eq!(node_key(&dbusmenu), Some("tray-dbusmenu-popup"));

    // Because `saw_host_panel_open` was reset on open, a transient `panel_open = false` bar render keeps popup alive.
    let bar_before_host_ack = mgr
        .render_bar("omarchy.tray", &MonitorCtx::default())
        .expect("bar before host ack");
    match find_by_key(&bar_before_host_ack, "tray-chevron").expect("chevron") {
        ViewNode::BarIconButton { glyph, .. } => assert_eq!(glyph.as_deref(), Some(">")),
        other => panic!("expected expanded chevron, got {other:?}"),
    }

    // Once host observes `panel_open = true` and then `panel_open = false` (outside-click dismiss),
    // `popup_mode` clears and drawer collapses cleanly.
    let _ = mgr.render_bar(
        "omarchy.tray",
        &MonitorCtx {
            panel_open: true,
            ..MonitorCtx::default()
        },
    );
    let bar_after_dismiss = mgr
        .render_bar("omarchy.tray", &MonitorCtx::default())
        .expect("bar after host dismiss");
    match find_by_key(&bar_after_dismiss, "tray-chevron").expect("chevron") {
        ViewNode::BarIconButton { glyph, .. } => assert_eq!(glyph.as_deref(), Some("<")),
        other => panic!("expected collapsed chevron after dismiss, got {other:?}"),
    }
    assert!(mgr.render_panel("omarchy.tray", &host_panel_ctx).is_none());
}

#[test]
fn media_surface_token_compact_transport_can_control_and_host_dismiss_sync() {
    let host = ExtMockBridge::new();
    host.set_mpris(
        vec![json!({
            "bus_name": "org.mpris.MediaPlayer2.readonly",
            "key": "readonly",
            "identity": "ReadOnly",
            "playback_status": "playing",
            "title": "Ambient Stream",
            "artist": "Radio",
            "album": "",
            "art_url": null,
            "can_play": true,
            "can_pause": true,
            "can_go_next": true,
            "can_go_previous": true,
            "can_control": false
        })],
        Some("readonly"),
    );

    let mut mgr = load_manager(Arc::clone(&host));
    let panel = mgr
        .render_panel("omarchy.media", &PanelCtx::default())
        .expect("readonly media panel");

    // Fallback art uses valid `"surface.raised"` token (never `"popup.surface"`).
    match find_by_key(&panel, "media-album-art-fallback").expect("art fallback") {
        ViewNode::Box { props, .. } => {
            assert_eq!(props.style.bg.as_deref(), Some("surface.raised"));
        }
        other => panic!("expected fallback Box, got {other:?}"),
    }

    // All transport buttons respect `can_control == false` and carry explicit compact widths.
    for (key, expected_w) in [
        ("media-btn-previous", 36.0),
        ("media-btn-play-pause", 40.0),
        ("media-btn-next", 36.0),
    ] {
        match find_by_key(&panel, key).expect(key) {
            ViewNode::Button {
                disabled, props, ..
            } => {
                assert!(
                    *disabled,
                    "{key} must be disabled when can_control is false"
                );
                assert!(props.events.on_press.is_none());
                assert_eq!(props.style.width, Some(expected_w));
            }
            other => panic!("expected Button for {key}, got {other:?}"),
        }
    }

    // Toggle popup open -> marquee pauses -> host `panel_open = true -> false` dismisses -> marquee resumes!
    mgr.on_action("omarchy.media", "toggle_panel", Value::Null)
        .expect("open media popup");
    let paused_while_open = mgr
        .render_bar(
            "omarchy.media",
            &MonitorCtx {
                panel_open: true,
                ..MonitorCtx::default()
            },
        )
        .expect("bar while media popup open");
    match find_by_key(&paused_while_open, "media-marquee").expect("marquee") {
        ViewNode::Marquee { paused, .. } => assert!(*paused),
        other => panic!("expected Marquee, got {other:?}"),
    }

    let resumed_after_dismiss = mgr
        .render_bar("omarchy.media", &MonitorCtx::default())
        .expect("bar after media popup dismissed");
    match find_by_key(&resumed_after_dismiss, "media-marquee").expect("marquee") {
        ViewNode::Marquee { paused, .. } => {
            assert!(!*paused, "marquee must resume after host dismisses popup");
        }
        other => panic!("expected Marquee, got {other:?}"),
    }
}

#[test]
fn keyboard_layout_xkbcli_handles_double_quotes_and_yaml_section_boundaries() {
    let host = ExtMockBridge::new();
    host.set_hyprland_devices(json!({
        "keyboards": [
            {
                "name": "at-translated-set-2-keyboard",
                "layout": "us,epo",
                "active_keymap": "Esperanto",
                "main": true
            }
        ],
        "mice": []
    }));
    host.set_xkbcli_stdout(
        "models:\n  - model: \"pc105\"\n    description: \"Esperanto\"\nlayouts:\n  - layout: \"epo\"\n    description: \"Esperanto\"\noptions:\n  - option: \"caps:escape\"\n    description: \"Weird Option\"\n",
    );

    let mut mgr = load_manager(Arc::clone(&host));
    let ctx = MonitorCtx::default();

    let epo = mgr
        .render_bar("omarchy.keyboard-layout", &ctx)
        .expect("double-quoted xkbcli layout");
    match &epo {
        ViewNode::BarIconButton { label, .. } => assert_eq!(label.as_deref(), Some("EPO")),
        other => panic!("expected BarIconButton, got {other:?}"),
    }

    // A description from the `options:` section after `layouts:` must NOT inherit `"EPO"`.
    mgr.on_event(
        "hyprland.activelayout",
        json!({ "keyboard": "at-translated-set-2-keyboard", "layout": "Weird Option" }),
    );
    let weird = mgr
        .render_bar("omarchy.keyboard-layout", &ctx)
        .expect("non-layout description falls back to name letters");
    match &weird {
        ViewNode::BarIconButton { label, .. } => assert_eq!(label.as_deref(), Some("WEI")),
        other => panic!("expected BarIconButton, got {other:?}"),
    }
}

#[test]
fn tray_manage_panel_has_no_double_card_frame_centers_icon_buttons_and_prefers_human_names() {
    let host = ExtMockBridge::new();
    host.set_tray_items(vec![
        json!({
            "service_key": ":1.30/StatusNotifierItem",
            "id": "Cider_status_icon_1",
            "title": "",
            "tooltip_title": "Cider",
            "status": "active"
        }),
        json!({
            "service_key": ":1.31/StatusNotifierItem",
            "id": "discord_status_icon_1",
            "title": "discord_status_icon_1",
            "tooltip_title": "Discord",
            "status": "active"
        }),
        json!({
            "service_key": ":1.32/StatusNotifierItem",
            "id": "Cider_status_icon_2",
            "title": "",
            "tooltip_title": null,
            "status": "active"
        }),
        json!({
            "service_key": ":1.33/StatusNotifierItem",
            "id": "slack_status_icon_1",
            "title": null,
            "tooltip_title": null,
            "status": "active"
        }),
        json!({
            "service_key": ":1.34/StatusNotifierItem",
            "id": "hokum",
            "title": "Hokum Notifications",
            "tooltip_title": "Hokum",
            "status": "active"
        }),
        json!({
            "service_key": ":1.35/StatusNotifierItem",
            "id": "custom-daemon",
            "title": "   ",
            "tooltip_title": "",
            "status": "active"
        }),
    ]);

    let mut mgr = load_manager(Arc::clone(&host));
    mgr.on_action("omarchy.tray", "toggle_manage", Value::Null)
        .expect("open manage tray");

    let manage_ctx = PanelCtx {
        width: 270.0,
        max_height: 390.0,
        ..PanelCtx::default()
    };
    let manage = mgr
        .render_panel("omarchy.tray", &manage_ctx)
        .expect("manage tray panel");

    // 1. Root column has no redundant outer card bg/border/padding and fits inner width (270px).
    match &manage {
        ViewNode::Col { props, .. } => {
            assert_eq!(props.events.key.as_deref(), Some("tray-manage-popup"));
            assert_eq!(props.style.width, Some(270.0));
            assert_eq!(props.style.max_height, Some(390.0));
            assert_eq!(
                props.style.bg, None,
                "panel_card_frame already paints outer card background"
            );
            assert_eq!(
                props.style.border_width, None,
                "panel_card_frame already paints outer card border"
            );
            assert_eq!(
                props.style.border_color, None,
                "panel_card_frame already paints outer card border color"
            );
            assert_eq!(
                props.style.padding, None,
                "panel_card_frame already supplies outer 14px card padding"
            );
        }
        other => panic!("expected root Col, got {other:?}"),
    }

    match find_by_key(&manage, "tray-manage-scroll").expect("manage scroll") {
        ViewNode::Scroll { props, .. } => {
            assert_eq!(props.style.width, Some(270.0));
            assert!(props.style.clip);
        }
        other => panic!("expected Scroll, got {other:?}"),
    }

    // 2. Display names prefer human-readable title/tooltip_title over raw `*_status_icon_*` IDs
    //    and clean fallback `*_status_icon_*` IDs; labels flex cleanly with min_width = 0 & ellipsize.
    let expected_names = [
        ("Cider_status_icon_1", "Cider"),
        ("discord_status_icon_1", "Discord"),
        ("Cider_status_icon_2", "Cider"),
        ("slack_status_icon_1", "Slack"),
        ("hokum", "Hokum Notifications"),
        ("custom-daemon", "custom-daemon"),
    ];
    for (id, expected_label) in expected_names {
        let row_key = format!("tray-manage-row:{id}");
        match find_by_key(&manage, &row_key).expect(&row_key) {
            ViewNode::Row { props, .. } => {
                assert_eq!(props.style.width, Some(270.0));
                assert_eq!(props.style.align, Some(Align::Center));
            }
            other => panic!("expected Row for {row_key}, got {other:?}"),
        }

        let label_key = format!("tray-manage-label:{id}");
        match find_by_key(&manage, &label_key).expect(&label_key) {
            ViewNode::Text { text, props, .. } => {
                assert_eq!(text, expected_label, "unexpected display label for {id}");
                assert_eq!(props.style.flex, Some(1.0));
                assert_eq!(props.style.min_width, Some(0.0));
                assert!(props.style.ellipsize);
            }
            other => panic!("expected Text for {label_key}, got {other:?}"),
        }
    }

    // 3. Eye and pin action buttons use symmetric 28x28 dimensions, gap=0, compact padding, and centered alignment.
    let compact_pad = Some(EdgeInsets {
        top: 2.0,
        right: 2.0,
        bottom: 2.0,
        left: 2.0,
    });
    for btn_key in [
        "tray-manage-hide:Cider_status_icon_1",
        "tray-manage-pin:Cider_status_icon_1",
        "tray-manage-hide:hokum",
        "tray-manage-pin:hokum",
    ] {
        match find_by_key(&manage, btn_key).expect(btn_key) {
            ViewNode::Button { label, props, .. } => {
                assert!(label.is_empty(), "{btn_key} should be icon-only");
                assert_eq!(props.style.width, Some(28.0), "{btn_key} width");
                assert_eq!(props.style.height, Some(28.0), "{btn_key} height");
                assert_eq!(props.style.gap, Some(0.0), "{btn_key} gap");
                assert_eq!(props.style.padding, compact_pad, "{btn_key} padding");
                assert_eq!(
                    props.style.justify,
                    Some(Justify::Center),
                    "{btn_key} justify"
                );
                assert_eq!(props.style.align, Some(Align::Center), "{btn_key} align");
            }
            other => panic!("expected Button for {btn_key}, got {other:?}"),
        }
    }
}

#[test]
fn tray_panel_ctx_forwarding_clamped_bounds_fallbacks_and_cleaned_titles_tooltips() {
    let host = ExtMockBridge::new();
    host.set_tray_items(vec![
        json!({
            "service_key": ":1.40/StatusNotifierItem",
            "id": "hokum",
            "title": "Hokum Notifications",
            "tooltip_title": "Hokum",
            "status": "active",
            "menu_path": "/MenuBar"
        }),
        json!({
            "service_key": ":1.41/StatusNotifierItem",
            "id": "discord_status_icon_1",
            "title": "Discord",
            "tooltip_title": "discord_status_icon_1",
            "status": "active",
            "menu_path": "/MenuBar"
        }),
        json!({
            "service_key": ":1.42/StatusNotifierItem",
            "id": "Cider_status_icon_1",
            "title": "",
            "tooltip_title": null,
            "status": "active",
            "menu_path": "/MenuBar"
        }),
    ]);
    host.set_dbusmenu(
        ":1.41/StatusNotifierItem",
        json!({
            "id": 0,
            "children": [
                { "id": 1, "label": "_Open Discord", "enabled": true, "visible": true }
            ]
        }),
    );
    host.set_dbusmenu(
        ":1.42/StatusNotifierItem",
        json!({
            "id": 0,
            "children": [
                { "id": 2, "label": "_Show Cider", "enabled": true, "visible": true }
            ]
        }),
    );

    let mut mgr = load_manager(Arc::clone(&host));

    // 1. Bar tooltips preserve human-readable `tooltip_title` first, and fall back to cleaned
    //    `Menu.display_name(item)` when `tooltip_title` is empty or a raw `*_status_icon_*` ID.
    mgr.on_action("omarchy.tray", "hover_change", json!({ "hovered": true }))
        .expect("expand drawer");
    let bar = mgr
        .render_bar("omarchy.tray", &MonitorCtx::default())
        .expect("tray bar");

    match find_by_key(&bar, "tray-item:hokum").expect("hokum slot") {
        ViewNode::Box { props, .. } => {
            assert_eq!(props.events.tooltip.as_deref(), Some("Hokum"));
        }
        other => panic!("expected hokum Box, got {other:?}"),
    }

    let discord_ctx_payload =
        match find_by_key(&bar, "tray-item:discord_status_icon_1").expect("discord slot") {
            ViewNode::Box { props, .. } => {
                assert_eq!(
                    props.events.tooltip.as_deref(),
                    Some("Discord"),
                    "raw *_status_icon_* tooltip_title must fall back to cleaned display_name"
                );
                props
                    .events
                    .on_secondary_press
                    .as_ref()
                    .and_then(|act| act.payload.clone())
                    .expect("discord context menu payload")
            }
            other => panic!("expected discord Box, got {other:?}"),
        };
    assert_eq!(
        discord_ctx_payload.get("title").and_then(Value::as_str),
        Some("Discord")
    );

    let cider_ctx_payload =
        match find_by_key(&bar, "tray-item:Cider_status_icon_1").expect("cider slot") {
            ViewNode::Box { props, .. } => {
                assert_eq!(
                    props.events.tooltip.as_deref(),
                    Some("Cider"),
                    "empty title/tooltip_title must fall back to cleaned display_name"
                );
                props
                    .events
                    .on_secondary_press
                    .as_ref()
                    .and_then(|act| act.payload.clone())
                    .expect("cider context menu payload")
            }
            other => panic!("expected cider Box, got {other:?}"),
        };
    assert_eq!(
        cider_ctx_payload.get("title").and_then(Value::as_str),
        Some("Cider")
    );

    // 2. DBusMenu popup header uses cleaned display title and forwards `panel_ctx` directly:
    //    realistic (202x390), narrow/clamped (198x280), and zero-width fallback (0x0 -> 202x390).
    mgr.on_action("omarchy.tray", "item_context_menu", discord_ctx_payload)
        .expect("open discord dbusmenu");

    for (ctx, expected_w, expected_h) in [
        (
            PanelCtx {
                panel_id: Some("omarchy.tray".to_owned()),
                width: 202.0,
                max_height: 390.0,
                ..PanelCtx::default()
            },
            202.0,
            390.0,
        ),
        (
            PanelCtx {
                panel_id: Some("omarchy.tray".to_owned()),
                width: 198.0,
                max_height: 280.0,
                ..PanelCtx::default()
            },
            198.0,
            280.0,
        ),
        (
            PanelCtx {
                panel_id: Some("omarchy.tray".to_owned()),
                width: 0.0,
                max_height: 0.0,
                ..PanelCtx::default()
            },
            202.0,
            390.0,
        ),
    ] {
        let panel = mgr
            .render_panel("omarchy.tray", &ctx)
            .expect("dbusmenu panel");
        match &panel {
            ViewNode::Col { props, .. } => {
                assert_eq!(props.style.width, Some(expected_w));
                assert_eq!(props.style.max_height, Some(expected_h));
                assert_eq!(props.style.bg, None);
                assert_eq!(props.style.border_width, None);
                assert_eq!(props.style.padding, None);
            }
            other => panic!("expected dbusmenu Col, got {other:?}"),
        }
        match find_by_key(&panel, "tray-dbusmenu-scroll").expect("dbusmenu scroll") {
            ViewNode::Scroll { props, .. } => {
                assert_eq!(props.style.width, Some(expected_w));
                assert_eq!(props.style.max_height, Some(expected_h));
            }
            other => panic!("expected dbusmenu Scroll, got {other:?}"),
        }
        match find_by_key(&panel, "tray-menu-title").expect("dbusmenu title") {
            ViewNode::SectionHeader { title, .. } => assert_eq!(title, "Discord"),
            other => panic!("expected SectionHeader title, got {other:?}"),
        }
    }

    // Also verify Cider's cleaned DBusMenu header when title/tooltip_title were empty.
    mgr.on_action("omarchy.tray", "item_context_menu", cider_ctx_payload)
        .expect("open cider dbusmenu");
    let cider_menu = mgr
        .render_panel(
            "omarchy.tray",
            &PanelCtx {
                width: 202.0,
                max_height: 390.0,
                ..PanelCtx::default()
            },
        )
        .expect("cider dbusmenu");
    match find_by_key(&cider_menu, "tray-menu-title").expect("cider menu title") {
        ViewNode::SectionHeader { title, .. } => assert_eq!(title, "Cider"),
        other => panic!("expected SectionHeader title, got {other:?}"),
    }

    // 3. Manage Tray forwards `panel_ctx` directly across realistic (270x390), narrow/clamped
    //    (266x260), extreme-clamped (266x120 -> scroll max_height=76 <= 120-44), and zero fallback.
    mgr.on_action("omarchy.tray", "toggle_manage", Value::Null)
        .expect("open manage tray");

    for (ctx, expected_w, expected_h, expected_scroll_h) in [
        (
            PanelCtx {
                panel_id: Some("omarchy.tray".to_owned()),
                width: 270.0,
                max_height: 390.0,
                ..PanelCtx::default()
            },
            270.0,
            390.0,
            346.0,
        ),
        (
            PanelCtx {
                panel_id: Some("omarchy.tray".to_owned()),
                width: 266.0,
                max_height: 260.0,
                ..PanelCtx::default()
            },
            266.0,
            260.0,
            216.0,
        ),
        (
            PanelCtx {
                panel_id: Some("omarchy.tray".to_owned()),
                width: 266.0,
                max_height: 120.0,
                ..PanelCtx::default()
            },
            266.0,
            120.0,
            76.0,
        ),
        (
            PanelCtx {
                panel_id: Some("omarchy.tray".to_owned()),
                width: 0.0,
                max_height: 0.0,
                ..PanelCtx::default()
            },
            270.0,
            390.0,
            346.0,
        ),
    ] {
        let manage = mgr
            .render_panel("omarchy.tray", &ctx)
            .expect("manage tray panel");
        match &manage {
            ViewNode::Col { props, .. } => {
                assert_eq!(props.style.width, Some(expected_w));
                assert_eq!(props.style.max_height, Some(expected_h));
                assert_eq!(props.style.bg, None);
                assert_eq!(props.style.border_width, None);
                assert_eq!(props.style.padding, None);
            }
            other => panic!("expected manage Col, got {other:?}"),
        }
        match find_by_key(&manage, "tray-manage-scroll").expect("manage scroll") {
            ViewNode::Scroll { props, .. } => {
                assert_eq!(props.style.width, Some(expected_w));
                assert_eq!(props.style.max_height, Some(expected_scroll_h));
            }
            other => panic!("expected manage Scroll, got {other:?}"),
        }
        match find_by_key(&manage, "tray-manage-row:Cider_status_icon_1").expect("cider row") {
            ViewNode::Row { props, .. } => assert_eq!(props.style.width, Some(expected_w)),
            other => panic!("expected manage Row, got {other:?}"),
        }
    }
}
