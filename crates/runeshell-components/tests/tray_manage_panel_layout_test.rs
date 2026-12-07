use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use runeshell_components::{LUAU_PANEL_ID, LuauActionSink, LuauPanelSurface, NoopActionSink};
use runeshell_core::{
    BarEdge, BarSection, LogicalRect, PopoutKind, PopupCardSpec, PopupCoordinator, ShellPrefs,
    SurfaceContext,
};
use runeshell_luau::{
    ExtensionManager, HostBridge, HostError, HostResult, ManifestSource, ServiceDomain, UiCommand,
};
use runeshell_services::{
    ClockSnapshot, HokumSnapshot, HyprlandGeometry, HyprlandMonitor, HyprlandSnapshot,
    LauncherSnapshot, ShellConfig, ShellSnapshot, ShellStyleConfig, ShellTheme, SliceRevisions,
    ThemeSource,
};
use serde_json::{Value, json};

struct TrayLayoutMockBridge {
    items: Mutex<Vec<Value>>,
    dbusmenu: Mutex<Value>,
}

impl TrayLayoutMockBridge {
    fn new(items: Vec<Value>, dbusmenu: Value) -> Arc<Self> {
        Arc::new(Self {
            items: Mutex::new(items),
            dbusmenu: Mutex::new(dbusmenu),
        })
    }
}

impl HostBridge for TrayLayoutMockBridge {
    fn config_get(&self, _ext_id: &str) -> HostResult<Value> {
        Ok(json!({}))
    }

    fn config_update_self(&self, _ext_id: &str, patch: Value) -> HostResult<Value> {
        Ok(patch)
    }

    fn ui_command(&self, _ext_id: &str, _command: UiCommand) -> HostResult<Value> {
        Ok(json!({ "ok": true }))
    }

    fn service_call(
        &self,
        _ext_id: &str,
        domain: ServiceDomain,
        method: &str,
        _params: Value,
    ) -> HostResult<Value> {
        match (domain, method) {
            (ServiceDomain::Tray, "items") => {
                let items = self
                    .items
                    .lock()
                    .map_err(|e| HostError::OperationFailed(e.to_string()))?;
                Ok(Value::Array(items.clone()))
            }
            (ServiceDomain::Tray, "open_dbusmenu") => {
                let tree = self
                    .dbusmenu
                    .lock()
                    .map_err(|e| HostError::OperationFailed(e.to_string()))?;
                Ok(tree.clone())
            }
            _ => Err(HostError::Unsupported(format!(
                "{}.{method}",
                domain.as_str()
            ))),
        }
    }
}

fn make_surface_ctx(border_width: u32) -> SurfaceContext {
    let theme = ShellTheme::load(&ThemeSource::Bundled {
        id: "catppuccin-mocha".to_owned(),
    });
    let mut hypr = HyprlandSnapshot::disconnected();
    hypr.monitors.push(HyprlandMonitor {
        id: 0,
        name: "DP-1".to_owned(),
        width: 1920,
        height: 1080,
        scale: 1.0,
        active_workspace_id: 1,
        focused: true,
    });
    let mut style = ShellStyleConfig::default();
    style.popups.border_width = Some(border_width);

    let snapshot = ShellSnapshot {
        hyprland: hypr,
        clock: ClockSnapshot::now(),
        launcher: LauncherSnapshot::unavailable(),
        hokum: HokumSnapshot::unavailable(),
        theme,
        theme_source: ThemeSource::Bundled {
            id: "catppuccin-mocha".to_owned(),
        },
        config: ShellConfig::default(),
        style,
        geometry: HyprlandGeometry::default(),
        tray: Default::default(),
        media: Default::default(),
        network: Default::default(),
        power: Default::default(),
        pipewire: Default::default(),
        idle: Default::default(),
        fcitx5: Default::default(),
        bluetooth: Default::default(),
        clipboard: Default::default(),
        polkit: Default::default(),
        background: Default::default(),
        notifications: Default::default(),
        slices: SliceRevisions::initial(),
        revision: 1,
    };

    SurfaceContext {
        surface_id: LUAU_PANEL_ID,
        snapshot,
        prefs: ShellPrefs::default(),
        visible_surfaces: BTreeSet::new(),
        preview_mode: true,
        socket_label: "test.sock".to_owned(),
        monitor_name: Some("DP-1".to_owned()),
        monitor_global_id: Some(7),
        monitor_size: (1920.0, 1080.0),
        floating_margins: (10.0, 8.0),
        bar_hidden: false,
        under_fullscreen: false,
        active_popout_owner: None,
        elapsed_secs: 0.0,
    }
}

fn layout_elements(tree: rune::El, viewport: (f32, f32)) -> Vec<rune::ElementInfo> {
    fn view(tree: &rune::El, _cx: &mut rune::Cx<rune::El>) -> rune::El {
        tree.clone()
    }
    let mut rt = rune::Runtime::new(tree, view, viewport, rune::Env::new(true, 1.0));
    rt.frame(0.0);
    rt.elements()
}

fn find_rect(elements: &[rune::ElementInfo], key: &str) -> [f32; 4] {
    elements
        .iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| {
            let keys: Vec<_> = elements.iter().filter_map(|e| e.key.as_deref()).collect();
            panic!("missing laid-out element with key `{key}`; available keys: {keys:?}")
        })
        .rect
}

fn load_tray_manager(host: Arc<TrayLayoutMockBridge>) -> ExtensionManager {
    let ext_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions/omarchy.tray");
    let mut mgr = ExtensionManager::with_dirs(host, None, None);
    mgr.load_extension_dir(&ext_dir, ManifestSource::Bundled)
        .expect("load bundled omarchy.tray extension");
    mgr
}

fn open_tray_card(popups: &Arc<Mutex<PopupCoordinator>>, size: (f32, f32)) {
    popups.lock().expect("lock popups").request_popout(
        PopoutKind::Card(PopupCardSpec {
            owner_id: "omarchy.tray".to_owned(),
            namespace: "runeshell-popup-tray".to_owned(),
            section: BarSection::Right,
            anchor_rect: LogicalRect {
                x: 1760.0,
                y: 0.0,
                width: 40.0,
                height: 26.0,
            },
            size,
            max_height: Some(size.1),
            bar_edge: BarEdge::Top,
            bar_thickness: 26.0,
            gaps_out: 8.0,
            monitor_size: (1920.0, 1080.0),
            monitor_global_id: Some(7),
            fit_height: true,
            outside_click_dismiss: true,
        }),
        false,
        Instant::now(),
    );
}

#[test]
fn tray_manage_and_dbusmenu_panels_fit_panel_card_frame_without_overflow_and_center_buttons() {
    let host = TrayLayoutMockBridge::new(
        vec![
            json!({
                "service_key": ":1.50/StatusNotifierItem",
                "id": "hokum",
                "title": "Hokum",
                "status": "active",
                "menu_path": "/MenuBar"
            }),
            json!({
                "service_key": ":1.51/StatusNotifierItem",
                "id": "discord_status_icon_1",
                "title": "discord_status_icon_1",
                "tooltip_title": "Discord Very Long Workspace Notification Status Application Name",
                "status": "active",
                "menu_path": "/MenuBar"
            }),
            json!({
                "service_key": ":1.52/StatusNotifierItem",
                "id": "Cider_status_icon_1",
                "title": "",
                "tooltip_title": "Cider",
                "status": "active",
                "menu_path": "/MenuBar"
            }),
        ],
        json!({
            "id": 0,
            "children": [
                {
                    "id": 10,
                    "label": "_Open Application With A Long Menu Entry Label",
                    "enabled": true,
                    "visible": true
                },
                {
                    "id": 11,
                    "label": "_Quit",
                    "enabled": true,
                    "visible": true
                }
            ]
        }),
    );

    let mut mgr = load_tray_manager(Arc::clone(&host));
    // Hide `Cider_status_icon_1` so we exercise all button variants in Manage Tray:
    // - `hokum`: hide=default(active), pin=primary(active)
    // - `discord_status_icon_1`: hide=default(active), pin=ghost
    // - `Cider_status_icon_1`: hide=ghost, pin=ghost
    mgr.on_action(
        "omarchy.tray",
        "manage_toggle_hide",
        json!({ "id": "Cider_status_icon_1" }),
    )
    .expect("hide cider");
    mgr.on_action("omarchy.tray", "toggle_manage", Value::Null)
        .expect("open manage tray");

    let extensions = Arc::new(Mutex::new(mgr));
    let sink: Arc<dyn LuauActionSink> = Arc::new(NoopActionSink);

    // 1. Manage Tray (300x420) at border_width = 1.0 and 3.0.
    for border_width in [1_u32, 3_u32] {
        let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
        open_tray_card(&popups, (300.0, 420.0));
        let surface = LuauPanelSurface::new(
            Arc::clone(&extensions),
            Arc::clone(&sink),
            Arc::clone(&popups),
        );
        let ctx = make_surface_ctx(border_width);
        let panel_el = surface.compose_panel_el(&ctx);
        let elements = layout_elements(panel_el, (1920.0, 1080.0));

        let card = find_rect(&elements, "luau-panel-card-omarchy.tray");
        let root = find_rect(&elements, "omarchy.tray:tray-manage-popup");
        let scroll = find_rect(&elements, "omarchy.tray:tray-manage-scroll");

        let card_inner_left = card[0] + 14.0;
        let card_inner_right = card[0] + card[2] - 14.0;
        let expected_inner_w = 300.0 - 28.0 - 2.0 * (border_width as f32);

        assert!(
            (card[2] - 300.0).abs() < 0.5,
            "manage outer card width expected 300.0 at bw={border_width}, got {card:?}"
        );
        assert!(
            (root[2] - expected_inner_w).abs() < 0.5,
            "manage root width expected {expected_inner_w} at bw={border_width}, got {root:?}"
        );
        assert!(
            root[0] >= card_inner_left - 0.5 && (root[0] + root[2]) <= card_inner_right + 0.5,
            "manage root must not overflow panel_card_frame at bw={border_width}: card={card:?}, root={root:?}"
        );
        assert!(
            scroll[0] >= card_inner_left - 0.5 && (scroll[0] + scroll[2]) <= card_inner_right + 0.5,
            "manage scroll must not overflow panel_card_frame at bw={border_width}: card={card:?}, scroll={scroll:?}"
        );

        for item_id in ["hokum", "discord_status_icon_1", "Cider_status_icon_1"] {
            let row = find_rect(
                &elements,
                &format!("omarchy.tray:tray-manage-row:{item_id}"),
            );
            let label = find_rect(
                &elements,
                &format!("omarchy.tray:tray-manage-label:{item_id}"),
            );
            let hide_btn = find_rect(
                &elements,
                &format!("omarchy.tray:tray-manage-hide:{item_id}"),
            );
            let pin_btn = find_rect(
                &elements,
                &format!("omarchy.tray:tray-manage-pin:{item_id}"),
            );

            // Row fits strictly inside panel_card_frame inner bounds with zero overflow.
            assert!(
                row[0] >= card_inner_left - 0.5 && (row[0] + row[2]) <= card_inner_right + 0.5,
                "row `{item_id}` overflows card at bw={border_width}: card={card:?}, row={row:?}"
            );

            // Label truncates cleanly before the eye button without crushing or overlapping buttons.
            assert!(
                label[2] > 40.0,
                "label `{item_id}` should retain readable width at bw={border_width}: {label:?}"
            );
            assert!(
                (label[0] + label[2]) <= hide_btn[0] + 0.5,
                "label `{item_id}` overlaps hide button at bw={border_width}: label={label:?}, hide={hide_btn:?}"
            );

            // Eye and pin buttons are symmetric 28x28, vertically centered, and never clipped.
            for (kind, btn) in [("hide", hide_btn), ("pin", pin_btn)] {
                assert!(
                    (btn[2] - 28.0).abs() < 0.5 && (btn[3] - 28.0).abs() < 0.5,
                    "{kind} button for `{item_id}` must be 28x28 at bw={border_width}, got {btn:?}"
                );
                assert!(
                    btn[0] >= row[0] - 0.5 && (btn[0] + btn[2]) <= (row[0] + row[2]) + 0.5,
                    "{kind} button for `{item_id}` overflows row at bw={border_width}: row={row:?}, btn={btn:?}"
                );
                assert!(
                    (btn[0] + btn[2]) <= card_inner_right + 0.5,
                    "{kind} button for `{item_id}` overflows card at bw={border_width}: card={card:?}, btn={btn:?}"
                );
                let row_cy = row[1] + row[3] * 0.5;
                let btn_cy = btn[1] + btn[3] * 0.5;
                assert!(
                    (row_cy - btn_cy).abs() < 1.0,
                    "{kind} button for `{item_id}` should be vertically centered in row at bw={border_width}: row={row:?}, btn={btn:?}"
                );
            }
            assert!(
                (hide_btn[0] + hide_btn[2]) <= pin_btn[0] + 0.5,
                "hide and pin buttons must not overlap for `{item_id}` at bw={border_width}: hide={hide_btn:?}, pin={pin_btn:?}"
            );
            assert!(
                (hide_btn[1] - pin_btn[1]).abs() < 0.5,
                "hide and pin buttons must align vertically for `{item_id}` at bw={border_width}: hide={hide_btn:?}, pin={pin_btn:?}"
            );
        }
    }

    // 2. DBusMenu (232x420) at border_width = 1.0 and 3.0.
    extensions
        .lock()
        .expect("lock mgr")
        .on_action(
            "omarchy.tray",
            "item_context_menu",
            json!({
                "id": ":1.51/StatusNotifierItem",
                "title": "Discord",
                "has_menu": true
            }),
        )
        .expect("open dbusmenu");

    for border_width in [1_u32, 3_u32] {
        let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
        open_tray_card(&popups, (232.0, 420.0));
        let surface = LuauPanelSurface::new(
            Arc::clone(&extensions),
            Arc::clone(&sink),
            Arc::clone(&popups),
        );
        let ctx = make_surface_ctx(border_width);
        let panel_el = surface.compose_panel_el(&ctx);
        let elements = layout_elements(panel_el, (1920.0, 1080.0));

        let card = find_rect(&elements, "luau-panel-card-omarchy.tray");
        let root = find_rect(&elements, "omarchy.tray:tray-dbusmenu-popup");
        let scroll = find_rect(&elements, "omarchy.tray:tray-dbusmenu-scroll");
        let title = find_rect(&elements, "omarchy.tray:tray-menu-title");
        let item = find_rect(&elements, "omarchy.tray:tray-menu-item:10");

        let card_inner_left = card[0] + 14.0;
        let card_inner_right = card[0] + card[2] - 14.0;
        let expected_inner_w = 232.0 - 28.0 - 2.0 * (border_width as f32);

        assert!(
            (card[2] - 232.0).abs() < 0.5,
            "dbusmenu outer card width expected 232.0 at bw={border_width}, got {card:?}"
        );
        assert!(
            (root[2] - expected_inner_w).abs() < 0.5,
            "dbusmenu root width expected {expected_inner_w} at bw={border_width}, got {root:?}"
        );
        for (name, rect) in [
            ("root", root),
            ("scroll", scroll),
            ("title", title),
            ("item:10", item),
        ] {
            assert!(
                rect[0] >= card_inner_left - 0.5 && (rect[0] + rect[2]) <= card_inner_right + 0.5,
                "dbusmenu {name} must not overflow panel_card_frame at bw={border_width}: card={card:?}, {name}={rect:?}"
            );
        }
    }
}
