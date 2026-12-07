use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use runeshell_components::{
    LuauActionSink, LuauHudSurface, NoopActionSink, RenderViewCtx, render_view_node,
};
use runeshell_core::{ShellPrefs, SurfaceContext};
use runeshell_luau::{
    ExtensionManager, ExtensionStatus, HostBridge, HostError, HostResult, ManifestSource,
    OverlayCtx, XdgPaths,
};
use runeshell_services::{ServiceHub, ThemeSource};
use serde_json::json;

#[derive(Default)]
struct InMemoryHostBridge {
    files: Mutex<HashMap<String, String>>,
}

impl InMemoryHostBridge {
    fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn set_file(&self, path: &str, content: &str) {
        self.files
            .lock()
            .expect("lock files")
            .insert(path.to_owned(), content.to_owned());
    }
}

impl HostBridge for InMemoryHostBridge {
    fn fs_read(&self, _ext_id: &str, path: &str) -> HostResult<String> {
        self.files
            .lock()
            .expect("lock files")
            .get(path)
            .cloned()
            .ok_or_else(|| HostError::NotFound(format!("not found: {path}")))
    }

    fn fs_write_atomic(&self, _ext_id: &str, path: &str, data: &[u8]) -> HostResult<()> {
        let text = String::from_utf8_lossy(data).into_owned();
        self.files
            .lock()
            .expect("lock files")
            .insert(path.to_owned(), text);
        Ok(())
    }

    fn fs_watch(&self, _ext_id: &str, _path: &str, _topic: &str) -> HostResult<String> {
        Ok("watch-1".to_owned())
    }

    fn xdg_paths(&self) -> HostResult<XdgPaths> {
        Ok(XdgPaths {
            home: "/home/tester".to_owned(),
            config_home: "/home/tester/.config".to_owned(),
            data_home: "/home/tester/.local/share".to_owned(),
            cache_home: "/home/tester/.cache".to_owned(),
            state_home: "/home/tester/.local/state".to_owned(),
            runtime_dir: Some("/run/user/1000".to_owned()),
        })
    }
}

fn kv_extension_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions/felixzsh.key-visualizer")
}

fn surface_context(monitor_size: (f32, f32)) -> SurfaceContext {
    let dir = tempfile::tempdir().expect("tempdir");
    let hub = ServiceHub::with_explicit_paths(
        ThemeSource::Bundled {
            id: "tokyo-night".to_owned(),
        },
        false,
        dir.path().join("shell.json"),
        dir.path().join("shell.toml"),
        dir.path().join("theme"),
    );
    let snapshot = hub.snapshot();
    hub.stop();
    SurfaceContext {
        surface_id: "luau-hud",
        snapshot,
        prefs: ShellPrefs::default(),
        visible_surfaces: BTreeSet::new(),
        preview_mode: true,
        socket_label: "test.sock".to_owned(),
        monitor_name: Some("DP-1".to_owned()),
        monitor_global_id: Some(1),
        monitor_size,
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

fn find_rect(elements: &[rune::ElementInfo], suffix: &str) -> [f32; 4] {
    elements
        .iter()
        .find(|e| e.key.as_deref().is_some_and(|k| k.ends_with(suffix)))
        .unwrap_or_else(|| {
            let keys: Vec<_> = elements.iter().filter_map(|e| e.key.as_deref()).collect();
            panic!("missing element ending with `{suffix}`; available keys: {keys:?}")
        })
        .rect
}

fn load_kv_with_active_chord() -> (Arc<InMemoryHostBridge>, ExtensionManager, String) {
    let host = InMemoryHostBridge::new();
    let mut mgr = ExtensionManager::new(host.clone());
    let id = mgr
        .load_extension_dir(&kv_extension_dir(), ManifestSource::Bundled)
        .expect("load felixzsh.key-visualizer");
    assert_eq!(mgr.extension_status(&id), Some(&ExtensionStatus::Active));

    let state_path = "/run/user/1000/omarchy-key-visualizer.json";
    let t = 1_700_000_000i64;
    host.set_file(
        state_path,
        &format!(r#"{{"keys":["Super","Shift","S"],"t":{t}}}"#),
    );
    mgr.on_event("kv.state", json!({ "now_ms": 1000, "now_sec": t }));
    (host, mgr, id)
}

#[test]
fn key_visualizer_hud_positions_all_six_presets_on_1080p_and_4k() {
    let (_host, mgr, id) = load_kv_with_active_chord();
    let mgr_arc = Arc::new(Mutex::new(mgr));
    let sink: Arc<dyn LuauActionSink> = Arc::new(NoopActionSink);
    let hud = LuauHudSurface::new(Arc::clone(&mgr_arc), sink);

    const DEFAULT_MARGIN: f32 = 67.0;

    for viewport in [(1920.0_f32, 1080.0_f32), (3840.0_f32, 2160.0_f32)] {
        let (vw, vh) = viewport;
        let sctx = surface_context(viewport);

        for pos in [
            "bottom-center",
            "bottom-left",
            "bottom-right",
            "top-center",
            "top-left",
            "top-right",
        ] {
            mgr_arc
                .lock()
                .expect("lock")
                .on_action(&id, "set_position", json!({ "value": pos }))
                .expect("set position");
            let tree = hud.compose_hud_el(&sctx);
            let elements = layout_elements(tree, viewport);
            let card = find_rect(&elements, "kv-card");
            let [cx, cy, cw, ch] = card;
            assert!(
                cw > 50.0 && ch > 20.0,
                "card must have non-zero size for {pos} on {viewport:?}, got {card:?}"
            );

            // Vertical positioning checks
            if pos.starts_with("bottom-") {
                let expected_bottom = vh - DEFAULT_MARGIN;
                let actual_bottom = cy + ch;
                assert!(
                    (actual_bottom - expected_bottom).abs() <= 2.0,
                    "bottom preset `{pos}` on {viewport:?} must sit at bottom (expected bottom ~{expected_bottom}, got y={cy}, h={ch}, bottom={actual_bottom})"
                );
                assert!(
                    cy > vh * 0.75,
                    "bottom preset `{pos}` on {viewport:?} must never render near top; got y={cy}"
                );
            } else {
                assert!(
                    (cy - DEFAULT_MARGIN).abs() <= 2.0,
                    "top preset `{pos}` on {viewport:?} must sit at margin={DEFAULT_MARGIN} below top bar; got y={cy}"
                );
                assert!(
                    cy >= 48.0,
                    "top preset `{pos}` on {viewport:?} must clear the top bar; got y={cy}"
                );
            }

            // Horizontal positioning checks
            if pos.ends_with("-left") {
                assert!(
                    (cx - DEFAULT_MARGIN).abs() <= 2.0,
                    "`{pos}` on {viewport:?} expected x~{DEFAULT_MARGIN}, got {cx}"
                );
            } else if pos.ends_with("-right") {
                let expected_right = vw - DEFAULT_MARGIN;
                let actual_right = cx + cw;
                assert!(
                    (actual_right - expected_right).abs() <= 2.0,
                    "`{pos}` on {viewport:?} expected right~{expected_right}, got {actual_right}"
                );
            } else {
                let center_x = cx + cw * 0.5;
                assert!(
                    (center_x - vw * 0.5).abs() <= 2.0,
                    "`{pos}` on {viewport:?} expected center_x~{}, got {center_x}",
                    vw * 0.5
                );
            }
        }
    }
}

#[test]
fn key_visualizer_top_half_always_clears_bar_even_with_zero_margin_negative_offset_or_hidpi_font() {
    let (host, mgr, _id) = load_kv_with_active_chord();
    let config_path = "/home/tester/.config/omarchy/key-visualizer.json";
    let mgr_arc = Arc::new(Mutex::new(mgr));
    let sink: Arc<dyn LuauActionSink> = Arc::new(NoopActionSink);
    let hud = LuauHudSurface::new(Arc::clone(&mgr_arc), sink);

    let viewport = (1920.0_f32, 1080.0_f32);
    let cases = [
        ("top-center", 0, 0, 12.0_f32, 48.0_f32),
        ("top-left", 12, 0, 12.0_f32, 48.0_f32),
        ("top-right", 67, -67, 12.0_f32, 48.0_f32),
        ("top-center", 67, -200, 12.0_f32, 48.0_f32),
        ("bottom-center", 67, -1200, 12.0_f32, 48.0_f32),
        ("top-center", 0, 0, 18.0_f32, 61.0_f32),
    ];

    for (pos, margin, offset_y, base_font, expected_min_y) in cases {
        host.set_file(
            config_path,
            &json!({
                "position": pos,
                "margin": margin,
                "offsetX": 0,
                "offsetY": offset_y
            })
            .to_string(),
        );
        mgr_arc
            .lock()
            .expect("lock")
            .on_event("kv.config", json!({}));

        let mut sctx = surface_context(viewport);
        sctx.snapshot.style.font.base_size = base_font;

        let tree = hud.compose_hud_el(&sctx);
        let elements = layout_elements(tree, viewport);
        let card = find_rect(&elements, "kv-card");
        assert!(
            card[1] >= expected_min_y - 0.5,
            "case (pos={pos}, margin={margin}, offsetY={offset_y}, font={base_font}) overlaid top bar: card={card:?}, expected y >= {expected_min_y}"
        );
    }
}

#[test]
fn key_visualizer_falls_back_cleanly_when_overlay_ctx_dimensions_are_zero() {
    let (_host, mut mgr, id) = load_kv_with_active_chord();
    let sctx = surface_context((1920.0, 1080.0));
    let look = &sctx.snapshot.theme.look;
    let sink: Arc<dyn LuauActionSink> = Arc::new(NoopActionSink);

    let zero_ctx = OverlayCtx {
        monitor_name: "DP-1".to_owned(),
        width: 0,
        height: 0,
        scale: 1.0,
        font_scale: 1.0,
        reduce_motion: false,
    };
    let node = mgr
        .render_overlay(&id, &zero_ctx)
        .expect("overlay should render even with zero OverlayCtx dimensions");
    let lowered = render_view_node(&node, &id, &RenderViewCtx::default(), look, &sink);
    let elements = layout_elements(lowered, (1920.0, 1080.0));
    let card = find_rect(&elements, "kv-card");
    let actual_bottom = card[1] + card[3];
    assert!(
        (actual_bottom - (1080.0 - 67.0)).abs() <= 2.0,
        "zero-dimension OverlayCtx must fall back to 1920x1080 and keep bottom-center at bottom, got card={card:?}"
    );
}

#[test]
fn luau_hud_surface_renders_runeshell_owned_plugins_when_suppressed_for_quickshell() {
    let (_host, mgr, id) = load_kv_with_active_chord();
    let mgr_arc = Arc::new(Mutex::new(mgr));
    let sink: Arc<dyn LuauActionSink> = Arc::new(NoopActionSink);
    let hud = LuauHudSurface::new(Arc::clone(&mgr_arc), sink);

    // 1. Listed in BOTH `disabledPlugins` (to stop Quickshell's KeyVisualizer.qml) AND
    //    `runeshellOwnedPlugins` -> RuneShell MUST render the HUD.
    let mut sctx_owned = surface_context((1920.0, 1080.0));
    sctx_owned.snapshot.config.disabled_plugins.push(id.clone());
    sctx_owned
        .snapshot
        .config
        .runeshell_owned_plugins
        .push(id.clone());
    let owned_nodes = hud.collect_overlay_nodes(&sctx_owned);
    assert_eq!(owned_nodes.len(), 1);
    assert_eq!(owned_nodes[0].0, id);

    // 2. Listed ONLY in `disabledPlugins` (explicitly user-disabled) -> RuneShell MUST NOT render.
    let mut sctx_disabled = surface_context((1920.0, 1080.0));
    sctx_disabled.snapshot.config.disabled_plugins.push(id);
    assert!(hud.collect_overlay_nodes(&sctx_disabled).is_empty());
}
