use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use rune::{GesturePhase, Key, KeyEvent, KeyPolicy, Mods, OverlayInput, WheelEvent};
use runeshell_core::{
    BarEdge, BarHitTarget, BarSection, DisplayCutouts, FOCUS_PRIME_DURATION, KeyboardPanelSpec,
    LogicalRect, NotchSpec, PopoutKind, PopupCoordinator, ShellAction, ShellComponent,
    ShellDispatcher, ShellPrefs, SurfaceContext, SurfacePlacement,
};
use runeshell_luau::{
    ActionBinding, ActionRef, Align, BarSlotKind as LuauBarSlotKind, ButtonVariant, CanvasOp,
    CanvasPoint, ChoiceOption, EdgeInsets, EffectSequencePreset, EffectSequenceSpec,
    ExtensionManager, FontWeight, IconSource, ImageFit, Justify, LoopOpacitySpec, LoopRotateSpec,
    NodeProps, NodeStyle, NoopHostBridge, ScrollAxis, SliderTick, TextAlign, ViewNode,
};
use runeshell_services::{
    BarBackground, BarConfig, BarLayout, BarPosition, ClockSnapshot, HyprlandGeometry,
    HyprlandMonitor, HyprlandSnapshot, LauncherSnapshot, ShellConfig, ShellSnapshot,
    ShellStyleConfig, ShellTheme, SliceRevisions, ThemeSource, WidgetEntry,
};
use serde_json::json;
use tempfile::TempDir;

use crate::{
    BarBackgroundMode, CanvasLayerKind, ExtensionActionSink, LUAU_HUD_ID, LUAU_PANEL_ID,
    LUAU_STATUS_BAR_ID, LuauActionSink, LuauHudSurface, LuauPanelSurface, LuauStatusBar,
    NoopActionSink, RenderViewCtx, TRAY_DRAWER_SLOT_KEY, WheelAccumulator, build_canvas_shape,
    build_marquee_loop_spec, merge_event_payload, parse_hex_color, partition_canvas_layers,
    render_view_node, resolve_color, resolve_font_family, resolve_named_icon,
    select_marquee_dwell_curve, snap_slider_value,
};

fn test_look() -> strata_kit::look::Look {
    ShellTheme::load_from_dir(
        &ThemeSource::Bundled {
            id: "catppuccin-mocha".to_owned(),
        },
        std::path::Path::new("/nonexistent-omarchy-theme-dir"),
    )
    .look
}

fn make_surface_ctx(config: ShellConfig, style: ShellStyleConfig) -> SurfaceContext {
    let theme = ShellTheme::load_from_dir(
        &ThemeSource::Bundled {
            id: "catppuccin-mocha".to_owned(),
        },
        std::path::Path::new("/nonexistent-omarchy-theme-dir"),
    );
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
    let snapshot = ShellSnapshot {
        hyprland: hypr,
        clock: ClockSnapshot::now(),
        launcher: LauncherSnapshot::unavailable(),
        theme,
        theme_source: ThemeSource::Bundled {
            id: "catppuccin-mocha".to_owned(),
        },
        config,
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
        surface_id: LUAU_STATUS_BAR_ID,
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
    }
}

fn write_ext(root: &Path, dir_name: &str, manifest: &str, script: &str) {
    let dir = root.join(dir_name);
    fs::create_dir_all(&dir).expect("create extension dir");
    fs::write(dir.join("manifest.toml"), manifest).expect("write manifest");
    fs::write(dir.join("init.luau"), script).expect("write init.luau");
}

#[derive(Default)]
struct RecordingSink {
    actions: Mutex<Vec<(String, String, serde_json::Value)>>,
    inner: Option<Arc<ExtensionActionSink>>,
}

impl RecordingSink {
    fn wrapping(inner: Arc<ExtensionActionSink>) -> Self {
        Self {
            actions: Mutex::new(Vec::new()),
            inner: Some(inner),
        }
    }

    fn snapshot(&self) -> Vec<(String, String, serde_json::Value)> {
        self.actions.lock().expect("lock").clone()
    }
}

impl LuauActionSink for RecordingSink {
    fn dispatch_action(&self, ext_id: &str, handler: &str, payload: serde_json::Value) {
        self.actions.lock().expect("lock").push((
            ext_id.to_owned(),
            handler.to_owned(),
            payload.clone(),
        ));
        if let Some(inner) = &self.inner {
            inner.dispatch_action(ext_id, handler, payload);
        }
    }
}

#[test]
fn color_tokens_and_hex_formats_resolve_accurately() {
    let look = test_look();

    // All required semantic tokens (including accent.bg and raised surface aliases) must resolve.
    let semantic_tokens = [
        "bar.bg",
        "bar.fg",
        "bar.active",
        "popup.bg",
        "popup.fg",
        "popup.border",
        "tooltip.bg",
        "tooltip.fg",
        "accent",
        "accent.bg",
        "accent.fg",
        "urgent",
        "muted",
        "subtle",
        "surface",
        "surface.raised",
        "surface.card",
        "surface.tile",
        "surface.deep",
        "border",
        "transparent",
    ];
    for tok in semantic_tokens {
        assert!(
            resolve_color(tok, &look).is_some(),
            "semantic token `{tok}` must resolve"
        );
    }
    assert_eq!(resolve_color("surface", &look), Some(look.kit.c.layer_01));
    assert_eq!(
        resolve_color("surface.deep", &look),
        Some(look.kit.c.bg_deep)
    );
    assert_eq!(
        resolve_color("surface.raised", &look),
        Some(look.fill.muted)
    );
    assert_eq!(resolve_color("surface.card", &look), Some(look.fill.muted));
    assert_eq!(resolve_color("surface.tile", &look), Some(look.fill.muted));

    // Everforest dark theme regression: "surface.raised" must resolve to cool slate
    // `lighter_background` (#343f44 = look.fill.muted), NOT olive-tinted `kit.c.layer_02`.
    let ef_dir = TempDir::new().expect("everforest tempdir");
    let ef_theme_dir = ef_dir.path().join("theme");
    fs::create_dir_all(&ef_theme_dir).expect("mkdir theme");
    fs::write(ef_dir.path().join("theme.name"), "everforest\n").expect("write slug");
    fs::write(
        ef_theme_dir.join("colors.toml"),
        "mode = \"dark\"\nbackground = \"#2d353b\"\ndark_background = \"#21272c\"\nlighter_background = \"#343f44\"\nforeground = \"#d3c6aa\"\naccent = \"#a7c080\"\n",
    )
    .expect("write everforest colors");
    let ef_look = ShellTheme::load_from_dir(&ThemeSource::OmarchyLive, ef_dir.path()).look;
    let ef_raised = resolve_color("surface.raised", &ef_look).expect("everforest surface.raised");
    let srgb8_to_linear = |v: u8| {
        let c = f32::from(v) / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    let expected_slate = rune::Color {
        r: srgb8_to_linear(0x34),
        g: srgb8_to_linear(0x3f),
        b: srgb8_to_linear(0x44),
        a: 1.0,
    };
    assert_eq!(ef_raised, ef_look.fill.muted);
    assert!(
        (ef_raised.r - expected_slate.r).abs() < 1e-4
            && (ef_raised.g - expected_slate.g).abs() < 1e-4
            && (ef_raised.b - expected_slate.b).abs() < 1e-4,
        "Everforest surface.raised must match cool slate #343f44, got {ef_raised:?} vs {expected_slate:?}"
    );
    assert!(
        ef_raised.b > ef_raised.r,
        "Everforest surface.raised must remain cool slate (b > r), got {ef_raised:?}"
    );
    assert_ne!(
        ef_raised, ef_look.kit.c.layer_02,
        "surface.raised must NOT fall back to olive-tinted kit.c.layer_02"
    );
    let transparent = resolve_color("transparent", &look).expect("transparent");
    assert_eq!(transparent.a, 0.0);

    // Case-insensitive semantic lookup
    assert_eq!(
        resolve_color("BAR.BG", &look),
        resolve_color("bar.bg", &look)
    );

    // #rgb
    let rgb = parse_hex_color("#f0a").expect("#f0a");
    assert!((rgb.r - 1.0).abs() < 1e-4);
    assert!((rgb.g - 0.0).abs() < 1e-4);
    assert!((rgb.b - (170.0 / 255.0)).abs() < 1e-4);
    assert!((rgb.a - 1.0).abs() < 1e-4);

    // #rgba
    let rgba4 = parse_hex_color("#0f08").expect("#0f08");
    assert!((rgba4.g - 1.0).abs() < 1e-4);
    assert!((rgba4.a - (136.0 / 255.0)).abs() < 1e-4);

    // #rrggbb
    let rrggbb = resolve_color("#89b4fa", &look).expect("#89b4fa");
    assert!((rrggbb.r - (0x89 as f32 / 255.0)).abs() < 1e-4);
    assert!((rrggbb.g - (0xb4 as f32 / 255.0)).abs() < 1e-4);
    assert!((rrggbb.b - (0xfa as f32 / 255.0)).abs() < 1e-4);
    assert!((rrggbb.a - 1.0).abs() < 1e-4);

    // #rrggbbaa
    let rrggbbaa = resolve_color("  #1e1e2e80 ", &look).expect("#1e1e2e80");
    assert!((rrggbbaa.r - (0x1e as f32 / 255.0)).abs() < 1e-4);
    assert!((rrggbbaa.b - (0x2e as f32 / 255.0)).abs() < 1e-4);
    assert!((rrggbbaa.a - (0x80 as f32 / 255.0)).abs() < 1e-4);

    // rgb() / rgba()
    let fn_col = resolve_color("rgba(255, 128, 0, 0.5)", &look).expect("rgba()");
    assert!((fn_col.r - 1.0).abs() < 1e-4);
    assert!((fn_col.a - 0.5).abs() < 1e-4);

    // Invalid colors return None
    assert!(parse_hex_color("#12").is_none());
    assert!(parse_hex_color("#zzzzzz").is_none());
    assert!(resolve_color("not-a-token", &look).is_none());
}

#[test]
fn icons_fonts_marquee_slider_and_wheel_accumulator_behave_deterministically() {
    let look = test_look();

    assert!(resolve_named_icon("settings", &look).is_some());
    assert!(resolve_named_icon("lucide:globe", &look).is_some());
    assert!(resolve_named_icon("catppuccin:folder", &look).is_some());
    assert!(resolve_named_icon("nonexistent-xyz-icon", &look).is_none());

    assert_eq!(
        resolve_font_family("omarchy"),
        rune::Family::Named("omarchy")
    );
    assert_eq!(
        resolve_font_family("nerd"),
        rune::Family::Named(crate::bar_chrome::nerd_font_family())
    );
    assert_eq!(
        resolve_font_family("JetBrainsMono Nerd Font"),
        rune::Family::Named(crate::bar_chrome::nerd_font_family())
    );
    assert_eq!(resolve_font_family("mono"), rune::Family::Mono);
    assert_eq!(
        resolve_font_family("Custom Test Font"),
        resolve_font_family("Custom Test Font")
    );

    // Marquee native LoopSpec::slide builder: fits -> None, paused -> None, reduce_motion -> None,
    // overflowing & active -> Some(LoopSpec::slide) with quantized dwell curve and exact end_frac.
    assert!(build_marquee_loop_spec(100.0, 180.0, 30.0, false, 24.0, false).is_none());
    assert!(build_marquee_loop_spec(260.0, 120.0, 30.0, true, 24.0, false).is_none());
    assert!(build_marquee_loop_spec(260.0, 120.0, 30.0, false, 24.0, true).is_none());
    let active_spec = build_marquee_loop_spec(260.0, 120.0, 30.0, false, 24.0, false)
        .expect("overflowing unpaused marquee must produce LoopSpec");
    let expected_period = 1.5 + (260.0 + 24.0) / 30.0;
    assert!((active_spec.period - expected_period).abs() < 1e-4);
    assert_eq!(select_marquee_dwell_curve(0.01)[1][0], 0.05);
    assert_eq!(select_marquee_dwell_curve(0.21)[1][0], 0.20);
    assert_eq!(select_marquee_dwell_curve(0.95)[1][0], 0.40);

    // Slider snapping
    assert_eq!(snap_slider_value(0.5, 0.0, 100.0, Some(5.0)), 50.0);
    assert_eq!(snap_slider_value(0.23, 0.0, 100.0, Some(10.0)), 20.0);
    assert_eq!(snap_slider_value(1.5, 10.0, 20.0, Some(2.0)), 20.0);

    // Wheel accumulator: discrete mouse notch emits immediate step
    let mut accum = WheelAccumulator::new(24.0);
    let notch_ev = WheelEvent::new(0.0, 15.0).notch(true);
    assert_eq!(accum.push(&notch_ev), (0, 1));

    // High-res touchpad accumulates across small deltas until crossing 24px
    let tp1 = WheelEvent::new(0.0, 10.0)
        .precise(true)
        .phase(GesturePhase::Moved);
    assert_eq!(accum.push(&tp1), (0, 0));
    let tp2 = WheelEvent::new(0.0, 10.0)
        .precise(true)
        .phase(GesturePhase::Moved);
    assert_eq!(accum.push(&tp2), (0, 0));
    let tp3 = WheelEvent::new(0.0, 10.0)
        .precise(true)
        .phase(GesturePhase::Moved);
    assert_eq!(accum.push(&tp3), (0, 1));
    // Residual is 6.0; Ended resets accumulator so next gesture starts fresh
    let tp_end = WheelEvent::new(0.0, 4.0)
        .precise(true)
        .phase(GesturePhase::Ended);
    assert_eq!(accum.push(&tp_end), (0, 0));
    assert_eq!(accum.push(&tp1), (0, 0));

    // Payload merging preserves static keys + adds event keys
    let merged = merge_event_payload(Some(&json!({ "slot": 3 })), json!({ "hovered": true }));
    assert_eq!(merged["slot"], json!(3));
    assert_eq!(merged["hovered"], json!(true));
}

#[test]
fn lowers_all_26_view_node_variants_and_all_8_canvas_ops_headless() {
    let look = test_look();
    let sink: Arc<dyn LuauActionSink> = Arc::new(NoopActionSink);
    let ctx = RenderViewCtx {
        active_popout_owner: Some("test.all".to_owned()),
        ..RenderViewCtx::default()
    };

    let full_props = || NodeProps {
        style: NodeStyle {
            width: Some(120.0),
            height: Some(32.0),
            min_width: Some(16.0),
            max_width: Some(300.0),
            min_height: Some(12.0),
            max_height: Some(200.0),
            flex: Some(1.0),
            padding: Some(EdgeInsets::symmetric(4.0, 6.0)),
            margin: Some(EdgeInsets::all(2.0)),
            gap: Some(4.0),
            align: Some(Align::Center),
            justify: Some(Justify::SpaceBetween),
            clip: true,
            opacity: Some(0.95),
            bg: Some("surface".to_owned()),
            border_color: Some("border".to_owned()),
            border_width: Some(1.0),
            radius: Some(4.0),
            color: Some("bar.fg".to_owned()),
            font_family: Some("JetBrainsMono Nerd Font".to_owned()),
            font_size: Some(12.0),
            font_weight: Some(FontWeight::SemiBold),
            italic: false,
            wrap: false,
            ellipsize: true,
            z_index: Some(1),
            ..NodeStyle::default()
        },
        events: ActionBinding {
            key: Some("k".to_owned()),
            tooltip: Some("Tooltip text".to_owned()),
            hit_region: true,
            on_press: Some(ActionRef::new("press")),
            on_secondary_press: Some(ActionRef::new("secondary")),
            on_middle_press: Some(ActionRef::new("middle")),
            on_double_press: Some(ActionRef::new("double")),
            on_wheel: Some(ActionRef::new("wheel")),
            on_hover_change: Some(ActionRef::new("hover")),
            on_drag: Some(ActionRef::new("drag")),
            on_key: Some(ActionRef::new("key")),
        },
    };

    let all_canvas_ops = vec![
        CanvasOp::Rect {
            x: 2.0,
            y: 2.0,
            width: 40.0,
            height: 20.0,
            fill: Some("accent".to_owned()),
            stroke: Some("#ffffff".to_owned()),
            stroke_width: Some(1.5),
            radius: Some(4.0),
        },
        CanvasOp::Circle {
            cx: 60.0,
            cy: 30.0,
            radius: 14.0,
            fill: Some("#89b4fa80".to_owned()),
            stroke: Some("bar.fg".to_owned()),
            stroke_width: Some(1.0),
        },
        CanvasOp::Arc {
            cx: 100.0,
            cy: 30.0,
            radius: 18.0,
            start_angle: 0.0,
            end_angle: std::f32::consts::PI,
            fill: Some("surface.raised".to_owned()),
            stroke: Some("accent".to_owned()),
            stroke_width: Some(2.0),
        },
        CanvasOp::Line {
            x1: 0.0,
            y1: 50.0,
            x2: 120.0,
            y2: 50.0,
            stroke: "muted".to_owned(),
            stroke_width: Some(1.0),
        },
        CanvasOp::Polyline {
            points: vec![
                CanvasPoint { x: 10.0, y: 60.0 },
                CanvasPoint { x: 40.0, y: 72.0 },
                CanvasPoint { x: 80.0, y: 58.0 },
            ],
            stroke: "#a6e3a1".to_owned(),
            stroke_width: Some(2.0),
            closed: false,
        },
        CanvasOp::Polygon {
            points: vec![
                CanvasPoint { x: 90.0, y: 60.0 },
                CanvasPoint { x: 115.0, y: 65.0 },
                CanvasPoint { x: 102.0, y: 85.0 },
            ],
            fill: Some("urgent".to_owned()),
            stroke: Some("border".to_owned()),
            stroke_width: Some(1.0),
        },
        CanvasOp::Text {
            x: 60.0,
            y: 90.0,
            text: "Globe 24h".to_owned(),
            color: Some("bar.fg".to_owned()),
            font_size: Some(10.0),
            font_family: Some("mono".to_owned()),
            align: TextAlign::Center,
        },
        CanvasOp::Pixels {
            x: 4.0,
            y: 96.0,
            width: 2,
            height: 2,
            draw_width: Some(16.0),
            draw_height: Some(16.0),
            rgba: vec![
                255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 0, 255,
            ],
        },
    ];

    let shape = build_canvas_shape(140.0, 120.0, &all_canvas_ops, &look);
    assert!(!shape.is_empty(), "vector canvas shape must not be empty");

    let all_26_nodes: Vec<ViewNode> = vec![
        // 1. Row
        ViewNode::Row {
            props: full_props(),
            children: vec![ViewNode::Text {
                props: NodeProps::default(),
                text: "row-child".to_owned(),
                align: TextAlign::Left,
            }],
        },
        // 2. Col
        ViewNode::Col {
            props: full_props(),
            children: vec![],
        },
        // 3. Stack
        ViewNode::Stack {
            props: full_props(),
            children: vec![
                ViewNode::Dot {
                    props: NodeProps::default(),
                    diameter: 8.0,
                    fill: Some("accent".to_owned()),
                    border_color: None,
                    border_width: None,
                },
                ViewNode::Text {
                    props: NodeProps::default(),
                    text: "overlay".to_owned(),
                    align: TextAlign::Center,
                },
            ],
        },
        // 4. Spacer
        ViewNode::Spacer {
            props: NodeProps::default(),
            flex: 2.0,
        },
        // 5. Scroll
        ViewNode::Scroll {
            props: full_props(),
            axis: ScrollAxis::Both,
            children: vec![],
        },
        // 6. Grid
        ViewNode::Grid {
            props: full_props(),
            columns: 3,
            row_gap: Some(4.0),
            col_gap: Some(6.0),
            children: (0..5)
                .map(|i| ViewNode::Text {
                    props: NodeProps::default(),
                    text: format!("cell-{i}"),
                    align: TextAlign::Center,
                })
                .collect(),
        },
        // 7. Box
        ViewNode::Box {
            props: full_props(),
            children: vec![],
        },
        // 8. BarIconButton
        ViewNode::BarIconButton {
            props: full_props(),
            glyph: Some("\u{e900}".to_owned()),
            svg: None,
            font_family: Some("omarchy".to_owned()),
            slot: LuauBarSlotKind::Icon,
            active: true,
            opacity: Some(0.9),
            color: Some("accent".to_owned()),
            label: Some("Start".to_owned()),
        },
        // 9. Text
        ViewNode::Text {
            props: full_props(),
            text: "Hello RuneShell".to_owned(),
            align: TextAlign::Right,
        },
        // 10. Icon (Named + Glyph + SVG variants)
        ViewNode::Icon {
            props: full_props(),
            source: IconSource::Named("lucide:globe".to_owned()),
            size: Some(14.0),
            font_family: None,
            color: Some("bar.fg".to_owned()),
        },
        // 11. Marquee
        ViewNode::Marquee {
            props: full_props(),
            text: "Lunares · Atmolifter — Long Track Title".to_owned(),
            max_width: Some(120.0),
            speed_px_per_sec: Some(30.0),
            paused: false,
            gap: Some(24.0),
        },
        // 12. Image
        ViewNode::Image {
            props: full_props(),
            source: "settings".to_owned(),
            width: Some(24.0),
            height: Some(24.0),
            symbolic_tint: true,
            fit: ImageFit::Cover,
            decode_width: None,
            decode_height: None,
            placeholder_bg: None,
            anchor: None,
        },
        // 13. Dot
        ViewNode::Dot {
            props: full_props(),
            diameter: 10.0,
            fill: Some("#f38ba8".to_owned()),
            border_color: Some("border".to_owned()),
            border_width: Some(1.0),
        },
        // 14. Button
        ViewNode::Button {
            props: full_props(),
            label: "Apply".to_owned(),
            icon: Some("check".to_owned()),
            variant: ButtonVariant::Primary,
            disabled: false,
            active: true,
        },
        // 15. Toggle
        ViewNode::Toggle {
            props: full_props(),
            label: "Follow Theme".to_owned(),
            description: Some("Sync accent color".to_owned()),
            checked: true,
            disabled: false,
            on_change: Some(ActionRef::new("toggle_theme")),
        },
        // 16. Slider
        ViewNode::Slider {
            props: full_props(),
            label: Some("Brightness".to_owned()),
            min: 0.0,
            max: 100.0,
            step: Some(5.0),
            value: 65.0,
            unit: Some("%".to_owned()),
            ticks: vec![
                SliderTick {
                    value: 0.0,
                    label: None,
                },
                SliderTick {
                    value: 50.0,
                    label: Some("Mid".to_owned()),
                },
                SliderTick {
                    value: 100.0,
                    label: None,
                },
            ],
            disabled: false,
            on_change: Some(ActionRef::new("slide_change")),
            on_commit: Some(ActionRef::new("slide_commit")),
        },
        // 17. Dropdown
        ViewNode::Dropdown {
            props: full_props(),
            label: Some("Units".to_owned()),
            selected: Some("metric".to_owned()),
            options: vec![
                ChoiceOption {
                    value: "metric".to_owned(),
                    label: "Metric (°C)".to_owned(),
                    icon: None,
                    disabled: false,
                },
                ChoiceOption {
                    value: "imperial".to_owned(),
                    label: "Imperial (°F)".to_owned(),
                    icon: None,
                    disabled: false,
                },
            ],
            placeholder: Some("Choose…".to_owned()),
            disabled: false,
            on_change: Some(ActionRef::new("units_change")),
        },
        // 18. Segmented
        ViewNode::Segmented {
            props: full_props(),
            selected: Some("b".to_owned()),
            options: vec![
                ChoiceOption {
                    value: "a".to_owned(),
                    label: "Balanced".to_owned(),
                    icon: None,
                    disabled: false,
                },
                ChoiceOption {
                    value: "b".to_owned(),
                    label: "Performance".to_owned(),
                    icon: None,
                    disabled: false,
                },
            ],
            disabled: false,
            on_change: Some(ActionRef::new("profile_change")),
        },
        // 19. TextField
        ViewNode::TextField {
            props: full_props(),
            value: "hunter2".to_owned(),
            placeholder: Some("Wi-Fi password".to_owned()),
            secret: true,
            autofocus: true,
            disabled: false,
            on_change: Some(ActionRef::new("pw_change")),
            on_submit: Some(ActionRef::new("pw_submit")),
        },
        // 20. NumberField
        ViewNode::NumberField {
            props: full_props(),
            label: Some("Linger".to_owned()),
            value: 1500.0,
            min: Some(100.0),
            max: Some(5000.0),
            step: Some(100.0),
            unit: Some("ms".to_owned()),
            disabled: false,
            on_change: Some(ActionRef::new("linger_change")),
            on_commit: Some(ActionRef::new("linger_commit")),
        },
        // 21. Progress
        ViewNode::Progress {
            props: full_props(),
            fraction: 0.42,
            tick: Some(0.8),
            pulsing: true,
            height: Some(8.0),
            color: Some("accent".to_owned()),
            track_color: Some("surface.raised".to_owned()),
        },
        // 22. PanelHero
        ViewNode::PanelHero {
            props: full_props(),
            icon: Some("󰃭".to_owned()),
            icon_font_family: None,
            icon_size: Some(32.0),
            title: "Sunday".to_owned(),
            subtitle: Some("Week 49 · 2026".to_owned()),
            trailing: Some(Box::new(ViewNode::Dot {
                props: NodeProps::default(),
                diameter: 8.0,
                fill: Some("accent".to_owned()),
                border_color: None,
                border_width: None,
            })),
        },
        // 23. SectionHeader
        ViewNode::SectionHeader {
            props: full_props(),
            title: "Displays".to_owned(),
            trailing: Some(Box::new(ViewNode::Text {
                props: NodeProps::default(),
                text: "2 active".to_owned(),
                align: TextAlign::Right,
            })),
        },
        // 24. Separator
        ViewNode::Separator {
            props: full_props(),
            vertical: false,
        },
        // 25. MenuRow
        ViewNode::MenuRow {
            props: full_props(),
            label: "Quit Application".to_owned(),
            subtitle: Some("Close tray item".to_owned()),
            icon: Some("close".to_owned()),
            trailing_text: Some("Ctrl+Q".to_owned()),
            checked: true,
            has_submenu: true,
            disabled: false,
            danger: true,
        },
        // 26. Canvas (with all 8 CanvasOp primitives)
        ViewNode::Canvas {
            props: full_props(),
            width: 140.0,
            height: 120.0,
            ops: all_canvas_ops,
        },
    ];

    assert_eq!(all_26_nodes.len(), 26);

    for (idx, node) in all_26_nodes.iter().enumerate() {
        let el = render_view_node(node, "test.all", &ctx, &look, &sink);
        assert!(
            el.key_ref().is_some(),
            "variant index {idx} should carry a stable key"
        );
    }

    // Also cover extra sub-variants (raw SVG icon, vertical separator, Ghost/Pill/Disabled buttons).
    let extras = [
        ViewNode::Icon {
            props: NodeProps::default(),
            source: IconSource::Svg(
                r#"<svg viewBox="0 0 24 24"><path d="M2 2 L22 2 L12 22 Z"/></svg>"#.to_owned(),
            ),
            size: Some(16.0),
            font_family: None,
            color: Some("accent".to_owned()),
        },
        ViewNode::Separator {
            props: NodeProps::default(),
            vertical: true,
        },
        ViewNode::Button {
            props: NodeProps::default(),
            label: "Ghost".to_owned(),
            icon: None,
            variant: ButtonVariant::Ghost,
            disabled: false,
            active: true,
        },
        ViewNode::Button {
            props: NodeProps::default(),
            label: "Pill".to_owned(),
            icon: None,
            variant: ButtonVariant::Pill,
            disabled: true,
            active: false,
        },
    ];
    for extra in &extras {
        let _ = render_view_node(extra, "test.extras", &ctx, &look, &sink);
    }
}

#[test]
fn end_to_end_luau_bar_panel_and_hud_surfaces_with_real_luau_extensions() {
    let tmp = TempDir::new().expect("tempdir");

    // 1. Start Menu trigger (left)
    write_ext(
        tmp.path(),
        "startmenu",
        r#"
id = "local.startmenu"
name = "Start Menu"
version = "0.1.0"
kinds = ["bar-widget"]
"#,
        r#"
local M = {}
function M.init(_ctx) return { clicks = 0 } end
function M.render_bar(state, _mon)
    return ui.bar_icon_button({
        key = "start-btn",
        glyph = "\u{e900}",
        font_family = "omarchy",
        tooltip = "Clicks: " .. tostring(state.clicks),
        on_press = "toggle_menu",
    })
end
function M.on_action(state, action_id, _payload)
    if action_id == "toggle_menu" then
        state.clicks += 1
    end
end
return M
"#,
    );

    // 2. Conditional widget returning `nil` until enabled via on_action (center_begin)
    write_ext(
        tmp.path(),
        "conditional",
        r#"
id = "omarchy.hidden"
name = "Conditional Update"
version = "0.1.0"
kinds = ["bar-widget"]
"#,
        r#"
local M = {}
function M.init(_ctx) return { visible = false } end
function M.render_bar(state, _mon)
    if not state.visible then
        return nil
    end
    return ui.text("Updates ready", { color = "accent" })
end
function M.on_action(state, action_id, _payload)
    if action_id == "reveal" then
        state.visible = true
    end
end
return M
"#,
    );

    // 3. Faulty extension throwing runtime error in render_bar (center_begin)
    write_ext(
        tmp.path(),
        "broken",
        r#"
id = "omarchy.broken"
name = "Broken Widget"
version = "0.1.0"
kinds = ["bar-widget"]
"#,
        r#"
local M = {}
function M.init(_ctx) return {} end
function M.render_bar(_state, _mon)
    error("boom in broken widget")
end
return M
"#,
    );

    // 4. Clock bar widget + KeyboardPanel with key tracking (center)
    write_ext(
        tmp.path(),
        "clock",
        r#"
id = "omarchy.clock"
name = "Clock"
version = "0.1.0"
kinds = ["bar-widget", "panel"]
"#,
        r#"
local M = {}
function M.init(_ctx) return { keys = {} } end
function M.render_bar(state, mon)
    return ui.text("Sunday 14:54 (" .. mon.monitor_name .. ")", {
        key = "clock-label",
        color = if mon.panel_open then "accent" else "bar.fg",
    })
end
function M.render_panel(state, panel)
    return ui.col({ gap = 8 }, {
        ui.panel_hero({ title = "Calendar", subtitle = "Keys: " .. tostring(#state.keys) }),
        ui.progress({ fraction = 0.75, tick = 0.5 }),
        ui.canvas({
            width = 120,
            height = 40,
            ops = {
                ui.draw.rect({ x = 0, y = 0, width = 120, height = 40, fill = "surface" }),
                ui.draw.line({ x1 = 4, y1 = 20, x2 = 116, y2 = 20, stroke = "accent" }),
                ui.draw.pixels({
                    x = 2, y = 2, width = 1, height = 1,
                    draw_width = 4, draw_height = 4,
                    rgba = { 255, 100, 50, 255 },
                }),
            },
        }),
    })
end
function M.on_action(state, action_id, payload)
    if action_id == "key" and payload and payload.key then
        table.insert(state.keys, payload.key)
    end
end
return M
"#,
    );

    // 5. Weather bar widget + KeyboardPanel in same Center section for Tab cycling (center)
    write_ext(
        tmp.path(),
        "weather",
        r#"
id = "omarchy.weather"
name = "Weather"
version = "0.1.0"
kinds = ["bar-widget", "panel"]
"#,
        r#"
local M = {}
function M.init(_ctx) return {} end
function M.render_bar(_state, _mon)
    return ui.bar_icon_button({ glyph = "󰖙", slot = "icon" })
end
function M.render_panel(_state, _panel)
    return ui.panel_hero({ title = "Weather Forecast", subtitle = "Clear 21°C" })
end
return M
"#,
    );

    // 6. System Tray container with explicit `"tray-drawer-slot"` (right)
    write_ext(
        tmp.path(),
        "tray",
        r#"
id = "omarchy.tray"
name = "Tray"
version = "0.1.0"
kinds = ["bar-widget"]
"#,
        r#"
local M = {}
function M.init(_ctx) return {} end
function M.render_bar(_state, _mon)
    return ui.row({ gap = 2 }, {
        ui.row({ key = "tray-drawer-slot", gap = 2 }, {}),
        ui.bar_icon_button({ glyph = "<", slot = "status" }),
    })
end
return M
"#,
    );

    // 7. Embedded tray drawer widget (tray)
    write_ext(
        tmp.path(),
        "tray_chip",
        r#"
id = "omarchy.tray-chip"
name = "Tray Chip"
version = "0.1.0"
kinds = ["bar-widget"]
"#,
        r#"
local M = {}
function M.init(_ctx) return {} end
function M.render_bar(_state, _mon)
    return ui.dot({ diameter = 8, fill = "accent" })
end
return M
"#,
    );

    // 8. Fullscreen HUD overlay (key-visualizer)
    write_ext(
        tmp.path(),
        "key_visualizer",
        r#"
id = "felixzsh.key-visualizer"
name = "Key Visualizer"
version = "0.1.0"
kinds = ["overlay"]
"#,
        r#"
local M = {}
function M.init(_ctx) return { label = "Ctrl+Space" } end
function M.render_overlay(state, ov)
    return ui.box({
        key = "hud-pill",
        hit_region = true,
        bg = "popup.bg",
        border_color = "popup.border",
        border_width = 1,
        padding = 8,
    }, {
        ui.text(state.label .. " @ " .. tostring(ov.width)),
    })
end
return M
"#,
    );

    let mut manager = ExtensionManager::with_dirs(
        Arc::new(NoopHostBridge),
        Some(tmp.path().to_path_buf()),
        None,
    );
    let load_errors = manager.discover_and_load();
    assert!(
        load_errors.is_empty(),
        "all extensions should load cleanly before render_bar: {load_errors:?}"
    );
    let extensions = Arc::new(Mutex::new(manager));
    let ext_sink = Arc::new(ExtensionActionSink::new(Arc::clone(&extensions)));
    let recording_sink = Arc::new(RecordingSink::wrapping(Arc::clone(&ext_sink)));
    let sink: Arc<dyn LuauActionSink> = recording_sink.clone();

    let config = ShellConfig {
        bar: BarConfig {
            position: BarPosition::Top,
            background: BarBackground::Glassy,
            layout: BarLayout {
                left: vec![WidgetEntry::new("local.startmenu")],
                center_begin: vec![
                    WidgetEntry::new("omarchy.hidden"),
                    WidgetEntry::new("omarchy.broken"),
                ],
                center: vec![
                    WidgetEntry::new("omarchy.clock"),
                    WidgetEntry::new("omarchy.weather"),
                ],
                center_end: vec![],
                right: vec![WidgetEntry::new("omarchy.tray")],
                tray: vec![WidgetEntry::new("omarchy.tray-chip")],
                extra: serde_json::Map::new(),
            },
            extra: serde_json::Map::new(),
        },
        ..ShellConfig::default()
    };
    let mut style = ShellStyleConfig::default();
    style.font.base_size = 14.0;
    let ctx = make_surface_ctx(config, style);

    // --- LuauStatusBar ---
    let mut cutouts = DisplayCutouts::empty();
    cutouts.insert(NotchSpec {
        connector: "DP-1".to_owned(),
        height: 36.0,
        width: 200.0,
        edge: BarEdge::Top,
        notch_floor: Some(36.0),
    });

    let bar = LuauStatusBar::new(Arc::clone(&extensions), Arc::clone(&sink)).with_cutouts(cutouts);
    assert_eq!(bar.spec().id, LUAU_STATUS_BAR_ID);

    let zones = bar.collect_zone_nodes(&ctx);
    assert_eq!(zones.background, BarBackgroundMode::Glassy);
    assert!(zones.center_beside_right);
    assert_eq!(zones.notch_floor, Some(36.0));
    assert!((zones.metrics.base_size - 14.0).abs() < f32::EPSILON);

    // Verify 5-zone ordering, `nil` widget hiding, error-badge isolation, and `tray` slot collection
    assert_eq!(
        zones
            .left
            .iter()
            .map(|(id, _)| id.as_str())
            .collect::<Vec<_>>(),
        vec!["local.startmenu"]
    );
    // `omarchy.hidden` returned nil -> omitted; `omarchy.broken` threw error -> isolated error badge
    assert_eq!(
        zones
            .center_begin
            .iter()
            .map(|(id, _)| id.as_str())
            .collect::<Vec<_>>(),
        vec!["omarchy.broken"]
    );
    assert!(matches!(
        &zones.center_begin[0].1,
        ViewNode::BarIconButton { props, color: Some(c), .. }
            if props.events.key.as_deref() == Some("error:omarchy.broken") && c == "urgent"
    ));
    assert_eq!(
        zones
            .center
            .iter()
            .map(|(id, _)| id.as_str())
            .collect::<Vec<_>>(),
        vec!["omarchy.clock", "omarchy.weather"]
    );
    assert_eq!(
        zones
            .right
            .iter()
            .map(|(id, _)| id.as_str())
            .collect::<Vec<_>>(),
        vec!["omarchy.tray"]
    );
    assert_eq!(
        zones
            .tray
            .iter()
            .map(|(id, _)| id.as_str())
            .collect::<Vec<_>>(),
        vec!["omarchy.tray-chip"]
    );

    // Compose the full 5-zone Rune El tree headlessly (also exercises bar render caching!)
    let _bar_el = bar.compose_bar_el(&ctx);
    {
        let mgr = extensions.lock().expect("lock");
        let diag = mgr
            .extension_diagnostics("local.startmenu")
            .expect("diagnostics");
        assert_eq!(diag.bar_renders, 1);
        assert_eq!(diag.bar_cache_hits, 1);
    }

    // Action dispatch round-trip: trigger `toggle_menu` & `reveal` via LuauActionSink
    sink.dispatch_action("local.startmenu", "toggle_menu", serde_json::Value::Null);
    sink.dispatch_action("omarchy.hidden", "reveal", serde_json::Value::Null);

    let zones_after = bar.collect_zone_nodes(&ctx);
    assert_eq!(
        zones_after
            .center_begin
            .iter()
            .map(|(id, _)| id.as_str())
            .collect::<Vec<_>>(),
        vec!["omarchy.hidden", "omarchy.broken"]
    );
    assert!(matches!(
        &zones_after.left[0].1,
        ViewNode::BarIconButton { props, .. }
            if props.events.tooltip.as_deref() == Some("Clicks: 1")
    ));

    // --- LuauPanelSurface ---
    let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
    {
        let mut coord = popups.lock().expect("lock");
        coord.register_bar_target(BarHitTarget {
            owner_id: "omarchy.clock".to_owned(),
            section: BarSection::Center,
            order: 0,
            rect: LogicalRect {
                x: 860.0,
                y: 0.0,
                width: 120.0,
                height: 26.0,
            },
            monitor_global_id: Some(7),
            has_panel: true,
        });
        coord.register_bar_target(BarHitTarget {
            owner_id: "omarchy.weather".to_owned(),
            section: BarSection::Center,
            order: 1,
            rect: LogicalRect {
                x: 990.0,
                y: 0.0,
                width: 27.0,
                height: 26.0,
            },
            monitor_global_id: Some(7),
            has_panel: true,
        });
        coord.request_popout(
            PopoutKind::KeyboardPanel(KeyboardPanelSpec {
                owner_id: "omarchy.clock".to_owned(),
                namespace: "runeshell-panel-clock".to_owned(),
                section: BarSection::Center,
                anchor_rect: LogicalRect {
                    x: 860.0,
                    y: 0.0,
                    width: 120.0,
                    height: 26.0,
                },
                card_size: (560.0, 420.0),
                bar_edge: BarEdge::Top,
                bar_thickness: 26.0,
                gaps_out: 8.0,
                monitor_size: (1920.0, 1080.0),
                monitor_global_id: Some(7),
                focus_prime_duration: FOCUS_PRIME_DURATION,
            }),
            false,
            Instant::now(),
        );
    }

    let mut panel_surface = LuauPanelSurface::new(
        Arc::clone(&extensions),
        Arc::clone(&sink),
        Arc::clone(&popups),
    );
    assert_eq!(panel_surface.spec().id, LUAU_PANEL_ID);
    assert_eq!(panel_surface.spec().placement, SurfacePlacement::FullScreen);

    let (active_owner, _) = panel_surface
        .render_active_panel_node(&ctx)
        .expect("active panel node");
    assert_eq!(active_owner, "omarchy.clock");
    let _panel_el = panel_surface.compose_panel_el(&ctx);

    let dispatched = Arc::new(Mutex::new(Vec::new()));
    let dispatched_clone = Arc::clone(&dispatched);
    let dispatcher = ShellDispatcher::new(move |act| {
        dispatched_clone.lock().expect("lock").push(act);
    });

    // Forward j / k / h / l / Enter / Space into omarchy.clock's Luau `on_action`
    let no_mods = Mods {
        shift: false,
        cmd: false,
        alt: false,
        ctrl: false,
        logo: false,
    };
    for key in [
        Key::Text("j".to_owned()),
        Key::Text("k".to_owned()),
        Key::Text("h".to_owned()),
        Key::Text("l".to_owned()),
        Key::Enter,
        Key::Text(" ".to_owned()),
    ] {
        assert!(panel_surface.handle_key_event(
            &ctx,
            &KeyEvent { key, mods: no_mods },
            &dispatcher
        ));
    }

    // Re-render omarchy.clock panel and verify Luau state recorded all 6 keys!
    let (_, panel_after_keys) = panel_surface
        .render_active_panel_node(&ctx)
        .expect("panel after keys");
    let subtitle_found = match panel_after_keys {
        ViewNode::Col { children, .. } => match children.first() {
            Some(ViewNode::PanelHero { subtitle, .. }) => subtitle.as_deref() == Some("Keys: 6"),
            _ => false,
        },
        _ => false,
    };
    assert!(
        subtitle_found,
        "omarchy.clock Luau state should have received all 6 forwarded keys"
    );

    // Tab cycles same-section panel from omarchy.clock -> omarchy.weather
    assert!(panel_surface.handle_key_event(
        &ctx,
        &KeyEvent {
            key: Key::Tab,
            mods: no_mods,
        },
        &dispatcher,
    ));
    assert_eq!(
        popups.lock().expect("lock").active_popout_owner(),
        Some("omarchy.weather")
    );
    let (cycled_owner, _) = panel_surface
        .render_active_panel_node(&ctx)
        .expect("weather panel");
    assert_eq!(cycled_owner, "omarchy.weather");

    // Shift+Tab cycles back to omarchy.clock
    let shift_mods = Mods {
        shift: true,
        ..no_mods
    };
    assert!(panel_surface.handle_key_event(
        &ctx,
        &KeyEvent {
            key: Key::Tab,
            mods: shift_mods,
        },
        &dispatcher,
    ));
    assert_eq!(
        popups.lock().expect("lock").active_popout_owner(),
        Some("omarchy.clock")
    );

    // Esc dismisses active panel and emits ShellAction::DismissPopout
    assert!(panel_surface.handle_key_event(
        &ctx,
        &KeyEvent {
            key: Key::Escape,
            mods: no_mods,
        },
        &dispatcher,
    ));
    assert!(popups.lock().expect("lock").active_popout_owner().is_none());
    let shell_actions = dispatched.lock().expect("lock");
    assert!(shell_actions.iter().any(|a| matches!(a, ShellAction::RequestPopout { owner_id, .. } if owner_id == "omarchy.weather")));
    assert_eq!(shell_actions.last(), Some(&ShellAction::DismissPopout));

    // Confirm RecordingSink saw all actions
    assert!(
        recording_sink
            .snapshot()
            .iter()
            .any(|(ext, handler, _)| ext == "omarchy.clock" && handler == "key")
    );

    // --- LuauHudSurface ---
    let hud = LuauHudSurface::new(Arc::clone(&extensions), Arc::clone(&sink));
    let hud_spec = hud.spec();
    assert_eq!(hud_spec.id, LUAU_HUD_ID);
    assert_eq!(hud_spec.placement, SurfacePlacement::FullScreen);
    assert_eq!(hud_spec.keys, KeyPolicy::None);
    assert_eq!(hud_spec.input, OverlayInput::Regions);

    let overlay_nodes = hud.collect_overlay_nodes(&ctx);
    assert_eq!(overlay_nodes.len(), 1);
    assert_eq!(overlay_nodes[0].0, "felixzsh.key-visualizer");
    assert!(matches!(
        &overlay_nodes[0].1,
        ViewNode::Box { props, .. } if props.events.hit_region
    ));
    let _hud_el = hud.compose_hud_el(&ctx);
}

#[test]
fn canvas_preserves_painters_order_across_interleaved_vector_text_and_pixels_ops() {
    let look = test_look();
    let sink: Arc<dyn LuauActionSink> = Arc::new(NoopActionSink);
    let ctx = RenderViewCtx::default();

    let ops = vec![
        CanvasOp::Rect {
            x: 0.0,
            y: 0.0,
            width: 80.0,
            height: 40.0,
            fill: Some("surface".to_owned()),
            stroke: None,
            stroke_width: None,
            radius: None,
        },
        CanvasOp::Pixels {
            x: 0.0,
            y: 0.0,
            width: 2,
            height: 2,
            draw_width: Some(40.0),
            draw_height: Some(40.0),
            rgba: vec![255; 16],
        },
        CanvasOp::Line {
            x1: 0.0,
            y1: 20.0,
            x2: 80.0,
            y2: 20.0,
            stroke: "accent".to_owned(),
            stroke_width: Some(2.0),
        },
        CanvasOp::Text {
            x: 10.0,
            y: 10.0,
            text: "Top".to_owned(),
            color: Some("bar.fg".to_owned()),
            font_size: Some(11.0),
            font_family: None,
            align: TextAlign::Left,
        },
        CanvasOp::Circle {
            cx: 40.0,
            cy: 20.0,
            radius: 6.0,
            fill: Some("urgent".to_owned()),
            stroke: None,
            stroke_width: None,
        },
    ];

    let layers = partition_canvas_layers(&ops);
    assert_eq!(
        layers,
        vec![
            CanvasLayerKind::VectorBatch { start: 0, end: 1 },
            CanvasLayerKind::Pixels(1),
            CanvasLayerKind::VectorBatch { start: 2, end: 3 },
            CanvasLayerKind::Text(3),
            CanvasLayerKind::VectorBatch { start: 4, end: 5 },
        ]
    );

    let canvas_node = ViewNode::Canvas {
        props: NodeProps::default(),
        width: 80.0,
        height: 40.0,
        ops,
    };
    let el = render_view_node(&canvas_node, "test.canvas", &ctx, &look, &sink);
    assert!(el.key_ref().is_some());
}

#[test]
fn guards_non_finite_floats_and_preserves_progress_and_separator_color_precedence() {
    let look = test_look();
    let sink: Arc<dyn LuauActionSink> = Arc::new(NoopActionSink);
    let ctx = RenderViewCtx::default();

    // Non-finite rgb()/rgba() must return None instead of producing NaN Color components.
    assert!(resolve_color("rgb(NaN, 0, 0)", &look).is_none());
    assert!(resolve_color("rgba(inf, 0, 0, 1)", &look).is_none());
    assert!(resolve_color("rgba(10, 20, 30, NaN)", &look).is_none());

    // Progress with NaN/Inf inputs AND both `track_color` and `props.style.bg`.
    let bad_progress = ViewNode::Progress {
        props: NodeProps {
            style: NodeStyle {
                bg: Some("urgent".to_owned()),
                border_color: Some("border".to_owned()),
                border_width: Some(1.0),
                ..NodeStyle::default()
            },
            events: ActionBinding::default(),
        },
        fraction: f32::NAN,
        tick: Some(f32::INFINITY),
        pulsing: true,
        height: Some(f32::NAN),
        color: Some("accent".to_owned()),
        track_color: Some("surface.raised".to_owned()),
    };
    let _ = render_view_node(&bad_progress, "test.nan", &ctx, &look, &sink);

    // Separator with both `style.color` and `style.bg` must not panic or overwrite color.
    let sep = ViewNode::Separator {
        props: NodeProps {
            style: NodeStyle {
                color: Some("accent".to_owned()),
                bg: Some("urgent".to_owned()),
                ..NodeStyle::default()
            },
            events: ActionBinding::default(),
        },
        vertical: false,
    };
    let _ = render_view_node(&sep, "test.sep", &ctx, &look, &sink);

    // Non-finite canvas ops must be skipped cleanly without panicking.
    let bad_ops = vec![
        CanvasOp::Arc {
            cx: 10.0,
            cy: 10.0,
            radius: f32::INFINITY,
            start_angle: 0.0,
            end_angle: f32::NAN,
            fill: Some("accent".to_owned()),
            stroke: Some("bar.fg".to_owned()),
            stroke_width: Some(f32::NAN),
        },
        CanvasOp::Circle {
            cx: f32::NAN,
            cy: 10.0,
            radius: 5.0,
            fill: Some("accent".to_owned()),
            stroke: None,
            stroke_width: None,
        },
        CanvasOp::Rect {
            x: f32::INFINITY,
            y: 0.0,
            width: 10.0,
            height: 10.0,
            fill: Some("accent".to_owned()),
            stroke: None,
            stroke_width: None,
            radius: None,
        },
        CanvasOp::Line {
            x1: 0.0,
            y1: 0.0,
            x2: f32::NAN,
            y2: 10.0,
            stroke: "accent".to_owned(),
            stroke_width: None,
        },
    ];
    let shape = build_canvas_shape(f32::NAN, f32::INFINITY, &bad_ops, &look);
    assert!(shape.is_empty());
}

#[test]
fn tray_drawer_slot_prevents_recursive_self_injection_and_supports_grid_and_leaf_fallback() {
    let look = test_look();
    let sink: Arc<dyn LuauActionSink> = Arc::new(NoopActionSink);

    // A tray widget itself carrying `key = "tray-drawer-slot"` must NOT cause stack overflow.
    let self_keyed_tray_widget = ViewNode::Row {
        props: NodeProps {
            events: ActionBinding {
                key: Some(TRAY_DRAWER_SLOT_KEY.to_owned()),
                ..ActionBinding::default()
            },
            ..NodeProps::default()
        },
        children: vec![ViewNode::Dot {
            props: NodeProps::default(),
            diameter: 6.0,
            fill: Some("accent".to_owned()),
            border_color: None,
            border_width: None,
        }],
    };

    let mut ctx = RenderViewCtx::default();
    ctx.slot_nodes.insert(
        TRAY_DRAWER_SLOT_KEY.to_owned(),
        vec![("omarchy.self-tray".to_owned(), self_keyed_tray_widget)],
    );

    // Splicing into a Grid container with `key = "tray-drawer-slot"` must also succeed cleanly.
    let grid_slot = ViewNode::Grid {
        props: NodeProps {
            events: ActionBinding {
                key: Some(TRAY_DRAWER_SLOT_KEY.to_owned()),
                ..ActionBinding::default()
            },
            ..NodeProps::default()
        },
        columns: 2,
        row_gap: Some(2.0),
        col_gap: Some(2.0),
        children: vec![],
    };
    let rendered = render_view_node(&grid_slot, "omarchy.tray", &ctx, &look, &sink);
    assert_eq!(rendered.key_ref(), Some("omarchy.tray:tray-drawer-slot"));

    // A leaf node carrying `key = "tray-drawer-slot"` inside `omarchy.tray` must still trigger
    // `LuauStatusBar`'s fallback drawer composition rather than dropping `bar.layout.tray`.
    let tmp = TempDir::new().expect("tempdir");
    write_ext(
        tmp.path(),
        "tray_leaf",
        r#"
id = "omarchy.tray"
name = "Tray Leaf"
version = "0.1.0"
kinds = ["bar-widget"]
"#,
        r#"
local M = {}
function M.render_bar(_state, _mon)
    return ui.text("tray", { key = "tray-drawer-slot" })
end
return M
"#,
    );
    write_ext(
        tmp.path(),
        "tray_item",
        r#"
id = "omarchy.tray-chip"
name = "Tray Chip"
version = "0.1.0"
kinds = ["bar-widget"]
"#,
        r#"
local M = {}
function M.render_bar(_state, _mon)
    return ui.dot({ diameter = 8, fill = "accent" })
end
return M
"#,
    );

    let mut mgr = ExtensionManager::with_dirs(
        Arc::new(NoopHostBridge),
        Some(tmp.path().to_path_buf()),
        None,
    );
    assert!(mgr.discover_and_load().is_empty());
    let bar = LuauStatusBar::new(Arc::new(Mutex::new(mgr)), sink);
    let config = ShellConfig {
        bar: BarConfig {
            layout: BarLayout {
                right: vec![WidgetEntry::new("omarchy.tray")],
                tray: vec![WidgetEntry::new("omarchy.tray-chip")],
                ..BarLayout::default()
            },
            ..BarConfig::default()
        },
        ..ShellConfig::default()
    };
    let sctx = make_surface_ctx(config, ShellStyleConfig::default());
    let _bar_el = bar.compose_bar_el(&sctx);
}

#[test]
fn textfield_numberfield_disabled_guards_custom_bar_font_and_panel_delete_key() {
    let look = test_look();
    let sink: Arc<dyn LuauActionSink> = Arc::new(NoopActionSink);

    // 1. TextField combining on_change + on_submit + props.events.on_key, and disabled variant
    for disabled in [false, true] {
        let tf = ViewNode::TextField {
            props: NodeProps {
                events: ActionBinding {
                    tooltip: Some("Field tip".to_owned()),
                    on_press: Some(ActionRef::new("press")),
                    on_key: Some(ActionRef::new("raw_key")),
                    ..ActionBinding::default()
                },
                ..NodeProps::default()
            },
            value: "abc".to_owned(),
            placeholder: Some("Type…".to_owned()),
            secret: false,
            autofocus: false,
            disabled,
            on_change: Some(ActionRef::new("change")),
            on_submit: Some(ActionRef::new("submit")),
        };
        let _ = render_view_node(&tf, "test.tf", &RenderViewCtx::default(), &look, &sink);

        let nf = ViewNode::NumberField {
            props: NodeProps {
                events: ActionBinding {
                    tooltip: Some("Num tip".to_owned()),
                    on_press: Some(ActionRef::new("press")),
                    on_wheel: Some(ActionRef::new("wheel")),
                    on_key: Some(ActionRef::new("raw_key")),
                    ..ActionBinding::default()
                },
                ..NodeProps::default()
            },
            label: Some("Timeout".to_owned()),
            value: 150.0,
            min: Some(10.0),
            max: Some(600.0),
            step: Some(10.0),
            unit: Some("s".to_owned()),
            disabled,
            on_change: Some(ActionRef::new("num_change")),
            on_commit: Some(ActionRef::new("num_commit")),
        };
        let _ = render_view_node(&nf, "test.nf", &RenderViewCtx::default(), &look, &sink);
    }

    // 2. BarIconButton with custom font_family on both horizontal and vertical bars
    for bar_edge in [BarEdge::Top, BarEdge::Left] {
        let ctx = RenderViewCtx {
            bar_edge,
            ..RenderViewCtx::default()
        };
        for slot in [LuauBarSlotKind::Icon, LuauBarSlotKind::Status] {
            let btn = ViewNode::BarIconButton {
                props: NodeProps::default(),
                glyph: Some("★".to_owned()),
                svg: None,
                font_family: Some("CustomSymbolFont".to_owned()),
                slot,
                active: true,
                opacity: None,
                color: None,
                label: None,
            };
            let el = render_view_node(&btn, "test.customfont", &ctx, &look, &sink);
            assert!(el.key_ref().is_some());
        }
    }

    // 3. LuauPanelSurface forwards Key::Delete alongside Key::Backspace
    let recording = Arc::new(RecordingSink::default());
    let rec_sink: Arc<dyn LuauActionSink> = recording.clone();
    let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
    let mut panel = LuauPanelSurface::new(
        Arc::new(Mutex::new(ExtensionManager::new(Arc::new(NoopHostBridge)))),
        rec_sink,
        popups,
    );
    let mut sctx = make_surface_ctx(ShellConfig::default(), ShellStyleConfig::default());
    sctx.active_popout_owner = Some("omarchy.test".to_owned());
    let no_mods = Mods {
        shift: false,
        cmd: false,
        alt: false,
        ctrl: false,
        logo: false,
    };
    assert!(panel.handle_key_event(
        &sctx,
        &KeyEvent {
            key: Key::Delete,
            mods: no_mods,
        },
        &ShellDispatcher::noop(),
    ));
    let events = recording.snapshot();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].0, "omarchy.test");
    assert_eq!(events[0].1, "key");
    assert_eq!(events[0].2["key"], json!("Delete"));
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

#[test]
fn grid_cells_have_equal_columns_and_space_between_row_fills_parent_width() {
    let look = test_look();
    let sink: Arc<dyn LuauActionSink> = Arc::new(NoopActionSink);
    let ctx = RenderViewCtx::default();

    let node = ViewNode::Col {
        props: NodeProps {
            style: NodeStyle {
                width: Some(400.0),
                padding: Some(EdgeInsets::all(10.0)),
                gap: Some(8.0),
                align: Some(Align::Center),
                ..NodeStyle::default()
            },
            events: ActionBinding {
                key: Some("root".to_owned()),
                ..ActionBinding::default()
            },
        },
        children: vec![
            ViewNode::Row {
                props: NodeProps {
                    style: NodeStyle {
                        justify: Some(Justify::SpaceBetween),
                        align: Some(Align::Center),
                        ..NodeStyle::default()
                    },
                    events: ActionBinding {
                        key: Some("header-row".to_owned()),
                        ..ActionBinding::default()
                    },
                },
                children: vec![
                    ViewNode::Text {
                        props: NodeProps {
                            events: ActionBinding {
                                key: Some("header-left".to_owned()),
                                ..ActionBinding::default()
                            },
                            ..NodeProps::default()
                        },
                        text: "Year 2026".to_owned(),
                        align: TextAlign::Left,
                    },
                    ViewNode::Text {
                        props: NodeProps {
                            events: ActionBinding {
                                key: Some("header-right".to_owned()),
                                ..ActionBinding::default()
                            },
                            ..NodeProps::default()
                        },
                        text: "93%".to_owned(),
                        align: TextAlign::Right,
                    },
                ],
            },
            ViewNode::Progress {
                props: NodeProps {
                    events: ActionBinding {
                        key: Some("progress".to_owned()),
                        ..ActionBinding::default()
                    },
                    ..NodeProps::default()
                },
                fraction: 0.93,
                tick: None,
                pulsing: false,
                height: Some(6.0),
                color: Some("accent".to_owned()),
                track_color: None,
            },
            ViewNode::Grid {
                props: NodeProps {
                    events: ActionBinding {
                        key: Some("grid".to_owned()),
                        ..ActionBinding::default()
                    },
                    ..NodeProps::default()
                },
                columns: 4,
                row_gap: Some(4.0),
                col_gap: Some(4.0),
                children: ["W", "Wednesday", "6", "31"]
                    .into_iter()
                    .enumerate()
                    .map(|(idx, label)| ViewNode::Box {
                        props: NodeProps {
                            style: NodeStyle {
                                height: Some(32.0),
                                align: Some(Align::Center),
                                justify: Some(Justify::Center),
                                border_width: (idx == 2).then_some(1.0),
                                border_color: (idx == 2).then(|| "accent".to_owned()),
                                radius: Some(6.0),
                                ..NodeStyle::default()
                            },
                            events: ActionBinding {
                                key: Some(format!("cell-{idx}")),
                                ..ActionBinding::default()
                            },
                        },
                        children: vec![ViewNode::Text {
                            props: NodeProps {
                                events: ActionBinding {
                                    key: Some(format!("cell-txt-{idx}")),
                                    ..ActionBinding::default()
                                },
                                ..NodeProps::default()
                            },
                            text: label.to_owned(),
                            align: TextAlign::Center,
                        }],
                    })
                    .collect(),
            },
        ],
    };

    let lowered = render_view_node(&node, "test.layout", &ctx, &look, &sink);
    let elements = layout_elements(rune::col().w(600.0).h(400.0).child(lowered), (600.0, 400.0));

    let root = find_rect(&elements, "test.layout:root");
    let inner_left = root[0] + 10.0;
    let inner_width = root[2] - 20.0;
    let inner_right = inner_left + inner_width;

    // Space-between row spans full inner width even inside a centered parent column, with no overflow.
    let header_row = find_rect(&elements, "test.layout:header-row");
    assert!(
        (header_row[0] - inner_left).abs() < 0.5,
        "header_row={header_row:?}"
    );
    assert!(
        (header_row[2] - inner_width).abs() < 0.5,
        "header_row={header_row:?}"
    );

    let header_left = find_rect(&elements, "test.layout:header-left");
    let header_right = find_rect(&elements, "test.layout:header-right");
    assert!((header_left[0] - inner_left).abs() < 0.5);
    assert!(((header_right[0] + header_right[2]) - inner_right).abs() < 0.5);

    // Progress bar spans full inner width cleanly.
    let progress = find_rect(&elements, "test.layout:progress");
    assert!(
        (progress[0] - inner_left).abs() < 0.5,
        "progress={progress:?}"
    );
    assert!(
        (progress[2] - inner_width).abs() < 0.5,
        "progress={progress:?}"
    );

    // Grid columns are strictly equal width (even with mixed 1-char "6" vs 9-char "Wednesday"),
    // span the full inner width with zero right gap, and center their child text.
    let expected_col_w = (inner_width - 3.0 * 4.0) / 4.0;
    for idx in 0..4 {
        let cell = find_rect(&elements, &format!("test.layout:cell-{idx}"));
        let expected_x = inner_left + idx as f32 * (expected_col_w + 4.0);
        assert!(
            (cell[0] - expected_x).abs() < 0.5,
            "cell {idx} x mismatch: got {}, expected {expected_x} (rect={cell:?})",
            cell[0]
        );
        assert!(
            (cell[2] - expected_col_w).abs() < 0.5,
            "cell {idx} width mismatch: got {}, expected {expected_col_w} (rect={cell:?})",
            cell[2]
        );
        assert!(
            (cell[3] - 32.0).abs() < 0.5,
            "cell {idx} height={}",
            cell[3]
        );

        let txt = find_rect(&elements, &format!("test.layout:cell-txt-{idx}"));
        let cell_cx = cell[0] + cell[2] * 0.5;
        let txt_cx = txt[0] + txt[2] * 0.5;
        assert!(
            (cell_cx - txt_cx).abs() < 1.0,
            "cell {idx} text must be centered: cell_cx={cell_cx}, txt_cx={txt_cx}"
        );
    }
    let last_cell = find_rect(&elements, "test.layout:cell-3");
    assert!(
        ((last_cell[0] + last_cell[2]) - inner_right).abs() < 0.5,
        "last grid column must reach inner_right={inner_right}, got {}",
        last_cell[0] + last_cell[2]
    );
}

#[test]
fn omarchy_clock_panel_layout_has_zero_overflow_centered_nav_and_equal_calendar_columns() {
    struct TimerHostBridge;
    impl runeshell_luau::HostBridge for TimerHostBridge {
        fn timer_schedule(
            &self,
            _ext_id: &str,
            _spec: runeshell_luau::TimerSpec,
        ) -> runeshell_luau::HostResult<String> {
            Ok("clock-timer-1".to_owned())
        }
    }

    let ext_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("extensions");
    let mut manager = ExtensionManager::with_dirs(Arc::new(TimerHostBridge), Some(ext_dir), None);
    let errs = manager.discover_and_load();
    assert!(errs.is_empty(), "extensions should load cleanly: {errs:?}");

    // Deterministic date: Sunday, 6 December 2026 12:00:00 UTC (same day as reported screenshot).
    let fixed_ts = 1_796_558_400_i64;
    let notified = manager.on_event("clock.tick", json!({ "timestamp": fixed_ts }));
    assert!(notified.contains(&"omarchy.clock".to_owned()));

    let extensions = Arc::new(Mutex::new(manager));
    let sink: Arc<dyn LuauActionSink> = Arc::new(NoopActionSink);

    for card_width in [380.0_f32, 560.0_f32] {
        let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
        popups.lock().expect("lock").request_popout(
            PopoutKind::KeyboardPanel(KeyboardPanelSpec {
                owner_id: "omarchy.clock".to_owned(),
                namespace: "runeshell-panel-clock".to_owned(),
                section: BarSection::Center,
                anchor_rect: LogicalRect {
                    x: 860.0,
                    y: 0.0,
                    width: 120.0,
                    height: 26.0,
                },
                card_size: (card_width, 460.0),
                bar_edge: BarEdge::Top,
                bar_thickness: 26.0,
                gaps_out: 8.0,
                monitor_size: (1920.0, 1080.0),
                monitor_global_id: Some(7),
                focus_prime_duration: FOCUS_PRIME_DURATION,
            }),
            false,
            Instant::now(),
        );

        let panel_surface = LuauPanelSurface::new(
            Arc::clone(&extensions),
            Arc::clone(&sink),
            Arc::clone(&popups),
        );
        let ctx = make_surface_ctx(ShellConfig::default(), ShellStyleConfig::default());
        let panel_el = panel_surface.compose_panel_el(&ctx);
        let elements = layout_elements(panel_el, (1920.0, 1080.0));

        let card = find_rect(&elements, "luau-panel-card-omarchy.clock");
        let panel_root = find_rect(&elements, "omarchy.clock:omarchy.clock.panel");
        let inner_left = card[0] + 14.0;
        let inner_width = card[2] - 28.0;
        let inner_right = inner_left + inner_width;

        // 1. Root column fits strictly inside card's symmetric 14px padding with zero overflow.
        assert!(
            (card[2] - card_width).abs() < 0.5,
            "card width expected {card_width}, got {}",
            card[2]
        );
        assert!(
            (panel_root[0] - inner_left).abs() < 0.5 && (panel_root[2] - inner_width).abs() < 0.5,
            "panel root must fit symmetric card padding at width {card_width}: card={card:?}, root={panel_root:?}"
        );

        // 2. Year progress header and bar span full inner width with zero right-edge overflow.
        let year_header = find_rect(&elements, "omarchy.clock:clock-year-progress-header");
        let year_bar = find_rect(&elements, "omarchy.clock:clock-year-progress");
        assert!(
            (year_header[0] - inner_left).abs() < 0.5
                && ((year_header[0] + year_header[2]) - inner_right).abs() < 0.5,
            "year header must span inner width without overflow at {card_width}: {year_header:?} vs [{inner_left}..{inner_right}]"
        );
        assert!(
            (year_bar[0] - inner_left).abs() < 0.5
                && ((year_bar[0] + year_bar[2]) - inner_right).abs() < 0.5,
            "year progress bar must span inner width without overflow at {card_width}: {year_bar:?} vs [{inner_left}..{inner_right}]"
        );

        // 3. Month navigation row: symmetric prev/next chevrons & centered month title.
        let prev_btn = find_rect(&elements, "omarchy.clock:clock-prev-month");
        let title_box = find_rect(&elements, "omarchy.clock:clock-month-title");
        let next_btn = find_rect(&elements, "omarchy.clock:clock-next-month");
        assert!((prev_btn[2] - 32.0).abs() < 0.5 && (prev_btn[3] - 32.0).abs() < 0.5);
        assert!((next_btn[2] - 32.0).abs() < 0.5 && (next_btn[3] - 32.0).abs() < 0.5);
        assert!((prev_btn[0] - inner_left).abs() < 0.5);
        assert!(((next_btn[0] + next_btn[2]) - inner_right).abs() < 0.5);
        let card_cx = card[0] + card[2] * 0.5;
        let title_cx = title_box[0] + title_box[2] * 0.5;
        assert!(
            (title_cx - card_cx).abs() < 1.0,
            "month title must be horizontally centered at {card_width}: title_cx={title_cx}, card_cx={card_cx}"
        );
        let prev_cy = prev_btn[1] + prev_btn[3] * 0.5;
        let title_cy = title_box[1] + title_box[3] * 0.5;
        let next_cy = next_btn[1] + next_btn[3] * 0.5;
        assert!(
            (prev_cy - title_cy).abs() < 1.0 && (next_cy - title_cy).abs() < 1.0,
            "nav row items must align vertically: prev_cy={prev_cy}, title_cy={title_cy}, next_cy={next_cy}"
        );

        // 4. Calendar grid: 8 strictly equal columns spanning [inner_left..inner_right].
        let grid = find_rect(&elements, "omarchy.clock:clock-calendar-grid");
        assert!(
            (grid[0] - inner_left).abs() < 0.5 && (grid[2] - inner_width).abs() < 0.5,
            "calendar grid must span inner width at {card_width}: grid={grid:?}"
        );
        let expected_col_w = (inner_width - 7.0 * 4.0) / 8.0;
        let header_keys = [
            "omarchy.clock:clock-week-header",
            "omarchy.clock:clock-dow-1",
            "omarchy.clock:clock-dow-2",
            "omarchy.clock:clock-dow-3",
            "omarchy.clock:clock-dow-4",
            "omarchy.clock:clock-dow-5",
            "omarchy.clock:clock-dow-6",
            "omarchy.clock:clock-dow-7",
        ];
        for (col_idx, key) in header_keys.iter().enumerate() {
            let hdr = find_rect(&elements, key);
            let expected_x = inner_left + col_idx as f32 * (expected_col_w + 4.0);
            assert!(
                (hdr[0] - expected_x).abs() < 0.5 && (hdr[2] - expected_col_w).abs() < 0.5,
                "header col {col_idx} ({key}) misaligned at {card_width}: got {hdr:?}, expected x={expected_x}, w={expected_col_w}"
            );
        }

        // 5. Today's highlighted cell (Sunday, 6 Dec 2026) fills its column evenly under `Su`.
        let su_hdr = find_rect(&elements, "omarchy.clock:clock-dow-7");
        let today_cell = find_rect(&elements, "omarchy.clock:clock-day-2026-12-06");
        assert!(
            (today_cell[0] - su_hdr[0]).abs() < 0.5 && (today_cell[2] - su_hdr[2]).abs() < 0.5,
            "today cell must align with and fill Su column at {card_width}: today={today_cell:?}, su={su_hdr:?}"
        );
        assert!(
            today_cell[2] > today_cell[3],
            "today cell should be balanced/wider than tall (not a skinny vertical box): {today_cell:?}"
        );
        assert!(
            ((today_cell[0] + today_cell[2]) - inner_right).abs() < 0.5,
            "Sunday column must reach inner_right={inner_right}, got {}",
            today_cell[0] + today_cell[2]
        );
    }
}

#[test]
fn nerd_font_glyphs_render_across_bar_panel_and_mixed_text_nodes() {
    let look = test_look();
    let sink: Arc<dyn LuauActionSink> = Arc::new(NoopActionSink);
    let ctx = RenderViewCtx::default();
    let active_nerd = crate::bar_chrome::nerd_font_family();

    // Font family aliases all resolve to the active registered Nerd Font family.
    for alias in [
        "nerd",
        "nerdfont",
        "nerd-font",
        crate::bar_chrome::NERD_FONT_FAMILY,
    ] {
        assert_eq!(
            resolve_font_family(alias),
            rune::Family::Named(active_nerd),
            "alias `{alias}` must resolve to active Nerd Font family"
        );
    }
    assert_eq!(
        resolve_font_family(crate::bar_chrome::OMARCHY_ICON_FONT_FAMILY),
        rune::Family::Named(crate::bar_chrome::OMARCHY_ICON_FONT_FAMILY)
    );

    let key_props = |k: &str| NodeProps {
        events: ActionBinding {
            key: Some(k.to_owned()),
            ..ActionBinding::default()
        },
        ..NodeProps::default()
    };

    // BarIconButton with default, explicit nerd, active nerd, and omarchy fonts
    for (key, glyph, font_family) in [
        ("bar-elsewhen", "\u{f01e7}", None),
        ("bar-kbd", "\u{f030c}", Some("nerd")),
        ("bar-weather", "\u{e30d}", Some(active_nerd)),
        (
            "bar-startmenu",
            "\u{e900}",
            Some(crate::bar_chrome::OMARCHY_ICON_FONT_FAMILY),
        ),
    ] {
        let node = ViewNode::BarIconButton {
            props: key_props(key),
            glyph: Some(glyph.to_owned()),
            svg: None,
            font_family: font_family.map(str::to_owned),
            slot: LuauBarSlotKind::Icon,
            active: false,
            opacity: None,
            color: None,
            label: None,
        };
        let el = render_view_node(&node, "omarchy.test", &ctx, &look, &sink);
        assert!(el.key_ref().is_some());
    }

    // PanelHero, Icon, and mixed PUA Text nodes (weather pin, world clock pin, workspace glyph)
    let panel = ViewNode::Col {
        props: key_props("pua-panel"),
        children: vec![
            ViewNode::PanelHero {
                props: key_props("weather-hero"),
                icon: Some("\u{e302}".to_owned()),
                icon_font_family: None,
                icon_size: Some(36.0),
                title: "11°C".to_owned(),
                subtitle: Some("\u{f041} PILOT POINT".to_owned()),
                trailing: None,
            },
            ViewNode::Icon {
                props: key_props("forecast-icon"),
                source: IconSource::Glyph("\u{e33d}".to_owned()),
                size: Some(20.0),
                font_family: None,
                color: None,
            },
            ViewNode::Text {
                props: key_props("clock-pin"),
                text: "\u{f041} Chicago".to_owned(),
                align: TextAlign::Center,
            },
            ViewNode::Text {
                props: key_props("ws-layout"),
                text: "󱓻".to_owned(),
                align: TextAlign::Center,
            },
        ],
    };
    let rendered = render_view_node(&panel, "omarchy.weather", &ctx, &look, &sink);
    assert!(rendered.key_ref().is_some());
}

const VALID_1X1_PNG: &[u8] = &[
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 6, 0,
    0, 0, 31, 21, 196, 137, 0, 0, 0, 13, 73, 68, 65, 84, 120, 156, 99, 248, 207, 192, 240, 31, 0,
    5, 0, 1, 255, 137, 153, 61, 29, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
];

#[test]
fn image_cache_is_populated_and_renders_local_png_and_svg_without_placeholder() {
    use std::sync::mpsc;
    use std::time::Duration;

    use crate::luau_renderer::{create_image_cache, default_image_cache, resolve_local_image_path};

    let look = test_look();
    let sink: Arc<dyn LuauActionSink> = Arc::new(NoopActionSink);

    // 1. Default, from_surface_context, and surface constructors all reuse the shared lazily
    //    initialized fallback ImageCache (zero extra thread pools per call).
    let shared_fallback = default_image_cache();
    assert!(
        Arc::ptr_eq(
            RenderViewCtx::default()
                .image_cache
                .as_ref()
                .expect("default image_cache"),
            &shared_fallback
        ),
        "RenderViewCtx::default() must reuse shared default_image_cache()"
    );
    let sctx = make_surface_ctx(ShellConfig::default(), ShellStyleConfig::default());
    let from_ctx = RenderViewCtx::from_surface_context(
        &sctx,
        BarEdge::Top,
        crate::BarMetrics::default(),
        Arc::new(Mutex::new(std::collections::HashMap::new())),
        Arc::new(Mutex::new(std::collections::HashMap::new())),
    );
    assert!(
        Arc::ptr_eq(
            from_ctx
                .image_cache
                .as_ref()
                .expect("from_surface_context image_cache"),
            &shared_fallback
        ),
        "RenderViewCtx::from_surface_context() must reuse shared default_image_cache()"
    );

    // 2. file:// URI normalization (empty authority, localhost authority, percent-encoding, query).
    let tmp = TempDir::new().expect("tempdir");
    let png_path = tmp.path().join("steam.png");
    let spaced_png_path = tmp.path().join("my album cover.png");
    let svg_path = tmp.path().join("badge.svg");
    let corrupt_path = tmp.path().join("corrupt.png");
    fs::write(&png_path, VALID_1X1_PNG).expect("write png");
    fs::write(&spaced_png_path, VALID_1X1_PNG).expect("write spaced png");
    fs::write(
        &svg_path,
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24"><rect width="24" height="24" fill="#ff0000"/></svg>"##,
    )
    .expect("write svg");
    fs::write(&corrupt_path, b"not a valid png file").expect("write corrupt png");

    let png_str = png_path.to_string_lossy().into_owned();
    let encoded_spaced_uri = format!(
        "file://{}",
        spaced_png_path.to_string_lossy().replace(' ', "%20")
    );
    let localhost_spaced_uri = format!(
        "file://localhost{}?v=2",
        spaced_png_path.to_string_lossy().replace(' ', "%20")
    );
    assert_eq!(
        resolve_local_image_path(&encoded_spaced_uri),
        Some(spaced_png_path.clone())
    );
    assert_eq!(
        resolve_local_image_path(&localhost_spaced_uri),
        Some(spaced_png_path.clone())
    );
    assert_eq!(
        resolve_local_image_path("file://LOCALHOST/tmp/caf%C3%A9%20art.png"),
        Some(std::path::PathBuf::from("/tmp/café art.png"))
    );
    assert_eq!(
        resolve_local_image_path("file://remote-host/share/cover.png"),
        None
    );
    // Multi-byte UTF-8 inputs straddling byte offsets 7 and 9 must never panic.
    assert_eq!(
        resolve_local_image_path("🎵🎶"),
        Some(std::path::PathBuf::from("🎵🎶"))
    );
    assert_eq!(resolve_local_image_path("file://höstnameé/a.png"), None);

    let svg_str = svg_path.to_string_lossy().into_owned();
    let corrupt_str = corrupt_path.to_string_lossy().into_owned();
    let missing_str = tmp
        .path()
        .join("does-not-exist.png")
        .to_string_lossy()
        .into_owned();

    // 3. Dedicated redraw-wired cache via create_image_cache: verify waker fires and valid local
    //    PNG, %20-encoded file:// & file://localhost/ URIs, and SVG render without placeholder.
    let (wake_tx, wake_rx) = mpsc::channel::<()>();
    let live_cache = create_image_cache(move || {
        let _ = wake_tx.send(());
    });
    let live_ctx = from_ctx.clone().with_image_cache(Arc::clone(&live_cache));

    let image_node = |key: &str, source: String| ViewNode::Image {
        props: NodeProps {
            events: ActionBinding {
                key: Some(key.to_owned()),
                ..ActionBinding::default()
            },
            ..NodeProps::default()
        },
        source,
        width: Some(18.0),
        height: Some(18.0),
        symbolic_tint: false,
        fit: ImageFit::Contain,
        decode_width: None,
        decode_height: None,
        placeholder_bg: None,
        anchor: None,
    };

    let valid_tree = ViewNode::Row {
        props: NodeProps::default(),
        children: vec![
            image_node("real-png", png_str.clone()),
            image_node("file-uri-png", format!("file://{png_str}")),
            image_node("percent-uri-png", encoded_spaced_uri),
            image_node("localhost-uri-png", localhost_spaced_uri),
            image_node("real-svg", svg_str),
            image_node("missing-png", missing_str),
        ],
    };
    let lowered_valid = render_view_node(&valid_tree, "omarchy.tray", &live_ctx, &look, &sink);
    let valid_elements = layout_elements(
        rune::col().w(300.0).h(60.0).child(lowered_valid),
        (300.0, 60.0),
    );
    fn find_in<'a>(elements: &'a [rune::ElementInfo], key: &str) -> (usize, &'a rune::ElementInfo) {
        elements
            .iter()
            .enumerate()
            .find(|(_, e)| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing element `{key}`"))
    }

    for key in [
        "omarchy.tray:real-png",
        "omarchy.tray:file-uri-png",
        "omarchy.tray:percent-uri-png",
        "omarchy.tray:localhost-uri-png",
        "omarchy.tray:real-svg",
    ] {
        let (idx, info) = find_in(&valid_elements, key);
        let child_count = valid_elements
            .iter()
            .filter(|e| e.parent == Some(idx))
            .count();
        assert!(
            info.border_color.is_none() && child_count == 0,
            "{key} should render decoded image pixels directly, not the bordered FileImage placeholder (border={:?}, children={child_count})",
            info.border_color
        );
    }

    let (missing_idx, missing_info) = find_in(&valid_elements, "omarchy.tray:missing-png");
    let missing_children = valid_elements
        .iter()
        .filter(|e| e.parent == Some(missing_idx))
        .count();
    assert!(
        missing_info.border_color.is_some() && missing_children == 1,
        "missing PNG should render bordered FileImage placeholder"
    );

    // 4. Corrupt-file lifecycle WITHOUT holding an external Image handle alive:
    //    Pass 1 queues decode -> waker fires on failure -> Pass 2 records failure and falls back ->
    //    Pass 1 El is dropped (evicting Weak<State>) -> Pass 3 STILL renders fallback immediately
    //    with zero blank flash and zero re-decode wake!
    while wake_rx.try_recv().is_ok() {}
    let corrupt_node = image_node("corrupt-png", corrupt_str);

    // Pass 1: mount initial element (keeps Weak<State> alive until Pass 2, matching Rune's runtime).
    let corrupt_el_pass1 = render_view_node(&corrupt_node, "omarchy.tray", &live_ctx, &look, &sink);
    wake_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("image cache waker must notify when corrupt file decode finishes");

    // Pass 2: rebuild while Pass 1 El is still alive -> records failed fingerprint & returns placeholder.
    let corrupt_el_pass2 = render_view_node(&corrupt_node, "omarchy.tray", &live_ctx, &look, &sink);
    drop(corrupt_el_pass1); // Evict Weak<State> from ImageCache::entries (no external Image handle!).
    let pass2_elements = layout_elements(
        rune::col().w(80.0).h(40.0).child(corrupt_el_pass2),
        (80.0, 40.0),
    );
    let (p2_idx, p2_info) = find_in(&pass2_elements, "omarchy.tray:corrupt-png");
    assert!(
        p2_info.border_color.is_some()
            && pass2_elements
                .iter()
                .filter(|e| e.parent == Some(p2_idx))
                .count()
                == 1,
        "pass 2 must fall back to bordered FileImage placeholder after async decode failure"
    );

    // Pass 3: with zero live Image handles, corrupt file stays on placeholder with NO re-decode!
    while wake_rx.try_recv().is_ok() {}
    let corrupt_el_pass3 = render_view_node(&corrupt_node, "omarchy.tray", &live_ctx, &look, &sink);
    let pass3_elements = layout_elements(
        rune::col().w(80.0).h(40.0).child(corrupt_el_pass3),
        (80.0, 40.0),
    );
    let (p3_idx, p3_info) = find_in(&pass3_elements, "omarchy.tray:corrupt-png");
    assert!(
        p3_info.border_color.is_some()
            && pass3_elements
                .iter()
                .filter(|e| e.parent == Some(p3_idx))
                .count()
                == 1,
        "pass 3 must stay on bordered FileImage placeholder without flashing blank or re-decoding"
    );
    assert!(
        wake_rx.recv_timeout(Duration::from_millis(80)).is_err(),
        "corrupt file must not trigger a re-decode wake loop on subsequent frames"
    );

    // Replacing the corrupt file with a valid PNG invalidates the cached failure fingerprint.
    fs::write(&corrupt_path, VALID_1X1_PNG).expect("overwrite with valid png");
    let recovered_el = render_view_node(&corrupt_node, "omarchy.tray", &live_ctx, &look, &sink);
    let recovered_elements = layout_elements(
        rune::col().w(80.0).h(40.0).child(recovered_el),
        (80.0, 40.0),
    );
    let (rec_idx, rec_info) = find_in(&recovered_elements, "omarchy.tray:corrupt-png");
    assert!(
        rec_info.border_color.is_none()
            && recovered_elements
                .iter()
                .filter(|e| e.parent == Some(rec_idx))
                .count()
                == 0,
        "replacing corrupt file on disk must invalidate failed-file cache and decode valid PNG"
    );

    // 5. End-to-end verification through LuauStatusBar, LuauPanelSurface, and LuauHudSurface
    //    sharing one ImageCache (and defaulting to the shared fallback cache).
    let ext_root = TempDir::new().expect("ext tempdir");
    let escaped_png = png_str.replace('\\', "\\\\").replace('"', "\\\"");
    write_ext(
        ext_root.path(),
        "tray_img",
        r#"
id = "test.tray_img"
name = "Tray Image"
version = "0.1.0"
kinds = ["bar-widget", "panel", "overlay"]
"#,
        &format!(
            r#"
local M = {{}}
function M.init(_ctx) return {{}} end
function M.render_bar(_state, _mon)
    return ui.image({{ key = "bar-steam", source = "{escaped_png}", width = 16, height = 16 }})
end
function M.render_panel(_state, _panel)
    return ui.image({{ key = "panel-art", source = "{escaped_png}", width = 32, height = 32 }})
end
function M.render_overlay(_state, _ov)
    return ui.image({{ key = "hud-img", source = "{escaped_png}", width = 20, height = 20 }})
end
return M
"#
        ),
    );
    let mut manager = ExtensionManager::with_dirs(
        Arc::new(NoopHostBridge),
        Some(ext_root.path().to_path_buf()),
        None,
    );
    assert!(manager.discover_and_load().is_empty());
    let extensions = Arc::new(Mutex::new(manager));

    let bar = LuauStatusBar::new(Arc::clone(&extensions), Arc::clone(&sink));
    let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
    let panel = LuauPanelSurface::new(Arc::clone(&extensions), Arc::clone(&sink), popups);
    let hud = LuauHudSurface::new(Arc::clone(&extensions), Arc::clone(&sink));
    assert!(Arc::ptr_eq(&bar.image_cache(), &shared_fallback));
    assert!(Arc::ptr_eq(&panel.image_cache(), &shared_fallback));
    assert!(Arc::ptr_eq(&hud.image_cache(), &shared_fallback));

    let bar = bar.with_image_cache(Arc::clone(&live_cache));
    let panel = panel.with_image_cache(Arc::clone(&live_cache));
    let hud = hud.with_image_cache(Arc::clone(&live_cache));
    assert!(Arc::ptr_eq(&bar.image_cache(), &live_cache));
    assert!(Arc::ptr_eq(&panel.image_cache(), &live_cache));
    assert!(Arc::ptr_eq(&hud.image_cache(), &live_cache));

    let mut cfg = ShellConfig::default();
    cfg.bar.layout.right.push(WidgetEntry::new("test.tray_img"));
    let mut bar_ctx = make_surface_ctx(cfg, ShellStyleConfig::default());
    bar_ctx.active_popout_owner = Some("test.tray_img".to_owned());

    let bar_elements = layout_elements(bar.compose_bar_el(&bar_ctx), (1280.0, 26.0));
    let (bar_img_idx, bar_img) = find_in(&bar_elements, "test.tray_img:bar-steam");
    assert!(
        bar_img.border_color.is_none()
            && bar_elements
                .iter()
                .filter(|e| e.parent == Some(bar_img_idx))
                .count()
                == 0,
        "LuauStatusBar must render real local PNG via its shared ImageCache"
    );

    let panel_elements = layout_elements(panel.compose_panel_el(&bar_ctx), (1280.0, 720.0));
    let (panel_img_idx, panel_img) = find_in(&panel_elements, "test.tray_img:panel-art");
    assert!(
        panel_img.border_color.is_none()
            && panel_elements
                .iter()
                .filter(|e| e.parent == Some(panel_img_idx))
                .count()
                == 0,
        "LuauPanelSurface must render real local PNG via its shared ImageCache"
    );

    let hud_elements = layout_elements(hud.compose_hud_el(&bar_ctx), (1280.0, 720.0));
    let (hud_img_idx, hud_img) = find_in(&hud_elements, "test.tray_img:hud-img");
    assert!(
        hud_img.border_color.is_none()
            && hud_elements
                .iter()
                .filter(|e| e.parent == Some(hud_img_idx))
                .count()
                == 0,
        "LuauHudSurface must render real local PNG via its shared ImageCache"
    );
}

#[test]
fn square_corners_setting_zeroes_all_panel_controls_and_preserves_dot_and_rounded_mode() {
    let look = test_look();
    let sink: Arc<dyn LuauActionSink> = Arc::new(NoopActionSink);

    // 1. Direct helper checks
    let square_ctx = RenderViewCtx {
        corner_radius: 0.0,
        ..RenderViewCtx::default()
    };
    assert_eq!(square_ctx.effective_radius(4.0), 0.0);
    assert_eq!(square_ctx.effective_radius(6.0), 0.0);
    assert_eq!(square_ctx.effective_radius(999.0), 0.0);
    assert_eq!(square_ctx.effective_pill_radius(9.0), 0.0);

    let rounded_ctx = RenderViewCtx {
        corner_radius: 8.0,
        ..RenderViewCtx::default()
    };
    assert_eq!(rounded_ctx.effective_radius(4.0), 4.0);
    assert_eq!(rounded_ctx.effective_radius(6.0), 6.0);
    assert_eq!(rounded_ctx.effective_radius(12.0), 8.0);
    assert_eq!(rounded_ctx.effective_radius(999.0), 999.0);
    assert_eq!(rounded_ctx.effective_pill_radius(9.0), 9.0);

    // 2. Full panel tree containing all controls + an explicit circular Dot
    let key_props = |k: &str, r: Option<f32>| NodeProps {
        style: NodeStyle {
            radius: r,
            ..NodeStyle::default()
        },
        events: ActionBinding {
            key: Some(k.to_owned()),
            ..ActionBinding::default()
        },
    };

    let controls_tree = ViewNode::Col {
        props: NodeProps {
            style: NodeStyle {
                width: Some(360.0),
                gap: Some(6.0),
                ..NodeStyle::default()
            },
            events: ActionBinding {
                key: Some("panel-root".to_owned()),
                ..ActionBinding::default()
            },
        },
        children: vec![
            ViewNode::PanelHero {
                props: key_props("hero-default", None),
                icon: Some("wifi".to_owned()),
                icon_font_family: None,
                icon_size: None,
                title: "Ethernet".to_owned(),
                subtitle: Some("1000 Mbps".to_owned()),
                trailing: None,
            },
            ViewNode::PanelHero {
                props: key_props("hero-custom", None),
                icon: Some("monitor".to_owned()),
                icon_font_family: None,
                icon_size: Some(28.0),
                title: "DP-3".to_owned(),
                subtitle: Some("3840x2160".to_owned()),
                trailing: None,
            },
            ViewNode::Box {
                props: NodeProps {
                    style: NodeStyle {
                        width: Some(80.0),
                        height: Some(36.0),
                        bg: Some("surface".to_owned()),
                        radius: Some(6.0),
                        ..NodeStyle::default()
                    },
                    events: ActionBinding {
                        key: Some("metric-tile".to_owned()),
                        ..ActionBinding::default()
                    },
                },
                children: vec![],
            },
            ViewNode::Button {
                props: key_props("btn-default", None),
                label: "Apply".to_owned(),
                icon: None,
                variant: ButtonVariant::Default,
                disabled: false,
                active: false,
            },
            ViewNode::Button {
                props: key_props("btn-pill", None),
                label: "Automatic".to_owned(),
                icon: None,
                variant: ButtonVariant::Pill,
                disabled: false,
                active: true,
            },
            ViewNode::Button {
                props: key_props("btn-ghost", None),
                label: "Ghost".to_owned(),
                icon: None,
                variant: ButtonVariant::Ghost,
                disabled: false,
                active: true,
            },
            ViewNode::Toggle {
                props: key_props("toggle-wifi", None),
                label: "Wi-Fi".to_owned(),
                description: Some("Wireless radio".to_owned()),
                checked: true,
                disabled: false,
                on_change: Some(ActionRef::new("toggle")),
            },
            ViewNode::Slider {
                props: key_props("slider-bright", None),
                label: Some("Brightness".to_owned()),
                min: 0.0,
                max: 100.0,
                step: Some(10.0),
                value: 70.0,
                unit: Some("%".to_owned()),
                ticks: vec![
                    SliderTick {
                        value: 0.0,
                        label: None,
                    },
                    SliderTick {
                        value: 100.0,
                        label: None,
                    },
                ],
                disabled: false,
                on_change: Some(ActionRef::new("bright")),
                on_commit: None,
            },
            ViewNode::Dropdown {
                props: key_props("dropdown-pos", None),
                label: Some("Position".to_owned()),
                selected: Some("bottom".to_owned()),
                options: vec![ChoiceOption {
                    value: "bottom".to_owned(),
                    label: "Bottom center".to_owned(),
                    icon: None,
                    disabled: false,
                }],
                placeholder: None,
                disabled: false,
                on_change: Some(ActionRef::new("pos")),
            },
            ViewNode::Segmented {
                props: key_props("seg-filter", None),
                selected: Some("all".to_owned()),
                options: vec![
                    ChoiceOption {
                        value: "all".to_owned(),
                        label: "All keys".to_owned(),
                        icon: None,
                        disabled: false,
                    },
                    ChoiceOption {
                        value: "bindings".to_owned(),
                        label: "Bindings".to_owned(),
                        icon: None,
                        disabled: false,
                    },
                ],
                disabled: false,
                on_change: Some(ActionRef::new("filter")),
            },
            ViewNode::TextField {
                props: key_props("tf-pass", None),
                value: "secret".to_owned(),
                placeholder: Some("Password".to_owned()),
                secret: false,
                autofocus: false,
                disabled: false,
                on_change: None,
                on_submit: None,
            },
            ViewNode::NumberField {
                props: key_props("nf-linger", None),
                label: Some("Linger".to_owned()),
                value: 2.0,
                min: Some(1.0),
                max: Some(10.0),
                step: Some(1.0),
                unit: Some("s".to_owned()),
                disabled: false,
                on_change: Some(ActionRef::new("linger")),
                on_commit: None,
            },
            ViewNode::Progress {
                props: key_props("prog-year", Some(4.0)),
                fraction: 0.5,
                tick: Some(0.8),
                pulsing: false,
                height: Some(6.0),
                color: Some("accent".to_owned()),
                track_color: None,
            },
            ViewNode::MenuRow {
                props: key_props("menu-std", None),
                label: "Known Network".to_owned(),
                subtitle: None,
                icon: None,
                trailing_text: Some("5GHz".to_owned()),
                checked: true,
                has_submenu: false,
                disabled: false,
                danger: false,
            },
            ViewNode::MenuRow {
                props: key_props("menu-danger", None),
                label: "Forget".to_owned(),
                subtitle: Some("Remove credentials".to_owned()),
                icon: None,
                trailing_text: None,
                checked: false,
                has_submenu: false,
                disabled: false,
                danger: true,
            },
            ViewNode::Image {
                props: key_props("img-fallback", Some(6.0)),
                source: "/nonexistent/square-corner-check.png".to_owned(),
                width: Some(24.0),
                height: Some(24.0),
                symbolic_tint: false,
                fit: ImageFit::Contain,
                decode_width: None,
                decode_height: None,
                placeholder_bg: None,
                anchor: None,
            },
            ViewNode::Marquee {
                props: key_props("marquee-track", Some(6.0)),
                text: "Track Title — Artist Name".to_owned(),
                max_width: Some(160.0),
                speed_px_per_sec: Some(24.0),
                paused: true,
                gap: Some(16.0),
            },
            ViewNode::Canvas {
                props: key_props("layout-canvas", Some(6.0)),
                width: 120.0,
                height: 60.0,
                ops: vec![CanvasOp::Rect {
                    x: 4.0,
                    y: 4.0,
                    width: 112.0,
                    height: 52.0,
                    fill: Some("surface".to_owned()),
                    stroke: Some("border".to_owned()),
                    stroke_width: Some(1.0),
                    radius: Some(4.0),
                }],
            },
            ViewNode::Dot {
                props: key_props("rgb-dot", None),
                diameter: 10.0,
                fill: Some("#ff5555".to_owned()),
                border_color: None,
                border_width: None,
            },
        ],
    };

    // Render with snapshot.geometry.corner_radius == 0.0 -> EVERY element except Dot has radius 0.0.
    let mut square_surface = make_surface_ctx(ShellConfig::default(), ShellStyleConfig::default());
    square_surface.snapshot.geometry.corner_radius = 0.0;
    let square_rctx = RenderViewCtx::from_surface_context(
        &square_surface,
        BarEdge::Top,
        crate::BarMetrics::default().with_corner_radius(0.0),
        Arc::new(Mutex::new(std::collections::HashMap::new())),
        Arc::new(Mutex::new(std::collections::HashMap::new())),
    );
    let square_el = render_view_node(&controls_tree, "test.sq", &square_rctx, &look, &sink);
    let square_elements = layout_elements(
        rune::col().w(400.0).h(900.0).child(square_el),
        (400.0, 900.0),
    );

    let mut saw_dot = false;
    for elem in &square_elements {
        if elem.key.as_deref() == Some("test.sq:rgb-dot") {
            saw_dot = true;
            assert!(
                (elem.radius - 5.0).abs() < 1e-4,
                "ViewNode::Dot must remain circular (radius=5.0) even with square corners, got {}",
                elem.radius
            );
        } else {
            assert!(
                elem.radius.abs() < 1e-4,
                "element `{:?}` (role={}, path={}) must have 0px square corners when corner_radius == 0.0, got radius={}",
                elem.key,
                elem.role,
                elem.path,
                elem.radius
            );
        }
    }
    assert!(saw_dot, "must find ViewNode::Dot in laid-out elements");

    // Render with snapshot.geometry.corner_radius == 8.0 -> controls retain rounded corners!
    let mut rounded_surface = make_surface_ctx(ShellConfig::default(), ShellStyleConfig::default());
    rounded_surface.snapshot.geometry.corner_radius = 8.0;
    let rounded_rctx = RenderViewCtx::from_surface_context(
        &rounded_surface,
        BarEdge::Top,
        crate::BarMetrics::default().with_corner_radius(8.0),
        Arc::new(Mutex::new(std::collections::HashMap::new())),
        Arc::new(Mutex::new(std::collections::HashMap::new())),
    );
    let rounded_el = render_view_node(&controls_tree, "test.rd", &rounded_rctx, &look, &sink);
    let rounded_elements = layout_elements(
        rune::col().w(400.0).h(900.0).child(rounded_el),
        (400.0, 900.0),
    );

    for expected_rounded_key in [
        "test.rd:metric-tile",
        "test.rd:btn-default",
        "test.rd:btn-pill",
        "test.rd:btn-ghost",
        "test.rd:seg-filter",
        "test.rd:dropdown-pos-trigger",
        "test.rd:tf-pass",
        "test.rd:nf-linger-dec",
        "test.rd:prog-year",
        "test.rd:menu-std",
        "test.rd:menu-danger",
        "test.rd:img-fallback",
        "test.rd:marquee-track",
        "test.rd:layout-canvas",
    ] {
        let info = rounded_elements
            .iter()
            .find(|e| e.key.as_deref() == Some(expected_rounded_key))
            .unwrap_or_else(|| panic!("missing `{expected_rounded_key}`"));
        assert!(
            info.radius > 0.0,
            "{expected_rounded_key} should remain rounded when corner_radius == 8.0, got {}",
            info.radius
        );
    }

    // 3. End-to-end LuauPanelSurface::compose_panel_el (panel_card_frame + inner controls)
    //    verifying square corners (0.0) vs rounded corners (8.0).
    let ext_root = TempDir::new().expect("panel corners tempdir");
    write_ext(
        ext_root.path(),
        "corner_panel",
        r#"
id = "test.corners"
name = "Corner Test Panel"
version = "0.1.0"
kinds = ["panel"]
"#,
        r#"
local M = {}
function M.init(_ctx) return {} end
function M.render_panel(_state, _p)
    return ui.col({
        key = "root",
        gap = 6,
        children = {
            ui.panel_hero({ key = "hero", icon = "wifi", title = "Network", subtitle = "Connected" }),
            ui.button({ key = "pill", label = "Auto", variant = "pill", active = true }),
            ui.toggle({ key = "sw", label = "Wi-Fi", checked = true }),
            ui.segmented({
                key = "seg",
                selected = "a",
                options = { { value = "a", label = "A" }, { value = "b", label = "B" } },
            }),
            ui.marquee({ key = "mq", text = "Now Playing", max_width = 160, paused = true, radius = 4 }),
            ui.canvas({
                key = "cv",
                width = 120,
                height = 48,
                radius = 4,
                ops = {
                    { op = "rect", x = 2, y = 2, width = 116, height = 44, fill = "surface", stroke = "border", radius = 4 },
                },
            }),
        },
    })
end
return M
"#,
    );
    let mut manager = ExtensionManager::with_dirs(
        Arc::new(NoopHostBridge),
        Some(ext_root.path().to_path_buf()),
        None,
    );
    assert!(manager.discover_and_load().is_empty());
    let panel_surface = LuauPanelSurface::new(
        Arc::new(Mutex::new(manager)),
        Arc::clone(&sink),
        Arc::new(Mutex::new(PopupCoordinator::new())),
    );

    let mut sq_ctx = make_surface_ctx(ShellConfig::default(), ShellStyleConfig::default());
    sq_ctx.active_popout_owner = Some("test.corners".to_owned());
    sq_ctx.snapshot.geometry.corner_radius = 0.0;
    let sq_panel_elements =
        layout_elements(panel_surface.compose_panel_el(&sq_ctx), (1280.0, 800.0));
    let sq_card = sq_panel_elements
        .iter()
        .find(|e| e.key.as_deref() == Some("luau-panel-card-test.corners"))
        .expect("panel_card_frame element");
    assert!(
        sq_card.radius.abs() < 1e-4,
        "panel_card_frame must have 0px square corners, got {}",
        sq_card.radius
    );
    for elem in &sq_panel_elements {
        assert!(
            elem.radius.abs() < 1e-4,
            "LuauPanelSurface element `{:?}` (role={}, path={}) must have 0px square corners, got {}",
            elem.key,
            elem.role,
            elem.path,
            elem.radius
        );
    }

    let mut rd_ctx = sq_ctx;
    rd_ctx.snapshot.geometry.corner_radius = 8.0;
    let rd_panel_elements =
        layout_elements(panel_surface.compose_panel_el(&rd_ctx), (1280.0, 800.0));
    let rd_card = rd_panel_elements
        .iter()
        .find(|e| e.key.as_deref() == Some("luau-panel-card-test.corners"))
        .expect("rounded panel_card_frame element");
    assert!(
        (rd_card.radius - 8.0).abs() < 1e-4,
        "panel_card_frame must retain 8px rounding when corner_radius == 8.0, got {}",
        rd_card.radius
    );
    for key in [
        "test.corners:pill",
        "test.corners:seg",
        "test.corners:mq",
        "test.corners:cv",
    ] {
        let info = rd_panel_elements
            .iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing `{key}`"));
        assert!(
            info.radius > 0.0,
            "{key} inside LuauPanelSurface should be rounded when corner_radius == 8.0, got {}",
            info.radius
        );
    }
}

#[test]
fn luau_panel_text_scales_with_font_scale_across_explicit_and_default_controls() {
    let look = test_look();
    let sink: Arc<dyn LuauActionSink> = Arc::new(NoopActionSink);

    let panel_tree = ViewNode::Col {
        props: NodeProps {
            style: NodeStyle {
                width: Some(360.0),
                gap: Some(6.0),
                ..NodeStyle::default()
            },
            events: ActionBinding::default(),
        },
        children: vec![
            ViewNode::Text {
                props: NodeProps {
                    style: NodeStyle {
                        font_size: Some(12.0),
                        ..NodeStyle::default()
                    },
                    events: ActionBinding {
                        key: Some("txt-explicit".to_owned()),
                        ..ActionBinding::default()
                    },
                },
                text: "Explicit 12px".to_owned(),
                align: TextAlign::Left,
            },
            ViewNode::Text {
                props: NodeProps {
                    events: ActionBinding {
                        key: Some("txt-default".to_owned()),
                        ..ActionBinding::default()
                    },
                    ..NodeProps::default()
                },
                text: "Default size".to_owned(),
                align: TextAlign::Left,
            },
            ViewNode::Button {
                props: NodeProps {
                    style: NodeStyle {
                        font_size: Some(14.0),
                        ..NodeStyle::default()
                    },
                    events: ActionBinding {
                        key: Some("btn-ghost".to_owned()),
                        ..ActionBinding::default()
                    },
                },
                label: "ActionBtn".to_owned(),
                icon: None,
                variant: ButtonVariant::Ghost,
                disabled: false,
                active: false,
            },
            ViewNode::PanelHero {
                props: NodeProps::default(),
                icon: None,
                icon_font_family: None,
                icon_size: None,
                title: "HeroTitle".to_owned(),
                subtitle: Some("HeroSub".to_owned()),
                trailing: None,
            },
            ViewNode::SectionHeader {
                props: NodeProps::default(),
                title: "SectionHdr".to_owned(),
                trailing: None,
            },
            ViewNode::Toggle {
                props: NodeProps::default(),
                label: "ToggleLbl".to_owned(),
                description: Some("ToggleDesc".to_owned()),
                checked: true,
                disabled: false,
                on_change: None,
            },
            ViewNode::Slider {
                props: NodeProps::default(),
                label: Some("SliderLbl".to_owned()),
                min: 0.0,
                max: 100.0,
                step: Some(1.0),
                value: 50.0,
                unit: Some("%".to_owned()),
                ticks: vec![],
                disabled: false,
                on_change: None,
                on_commit: None,
            },
            ViewNode::Dropdown {
                props: NodeProps::default(),
                label: Some("DropLbl".to_owned()),
                selected: Some("a".to_owned()),
                options: vec![ChoiceOption {
                    value: "a".to_owned(),
                    label: "DropVal".to_owned(),
                    icon: None,
                    disabled: false,
                }],
                placeholder: None,
                disabled: false,
                on_change: None,
            },
            ViewNode::Segmented {
                props: NodeProps::default(),
                selected: Some("x".to_owned()),
                options: vec![ChoiceOption {
                    value: "x".to_owned(),
                    label: "SegOpt".to_owned(),
                    icon: None,
                    disabled: false,
                }],
                disabled: false,
                on_change: None,
            },
            ViewNode::TextField {
                props: NodeProps::default(),
                value: "FieldVal".to_owned(),
                placeholder: None,
                secret: false,
                autofocus: false,
                disabled: false,
                on_change: None,
                on_submit: None,
            },
            ViewNode::NumberField {
                props: NodeProps::default(),
                label: Some("NumLbl".to_owned()),
                value: 42.0,
                min: Some(0.0),
                max: Some(100.0),
                step: Some(1.0),
                unit: Some("px".to_owned()),
                disabled: false,
                on_change: None,
                on_commit: None,
            },
            ViewNode::MenuRow {
                props: NodeProps::default(),
                label: "MenuLbl".to_owned(),
                subtitle: None,
                icon: None,
                trailing_text: Some("MenuTrail".to_owned()),
                checked: false,
                has_submenu: false,
                disabled: false,
                danger: false,
            },
            ViewNode::Marquee {
                props: NodeProps {
                    style: NodeStyle {
                        font_size: Some(11.0),
                        ..NodeStyle::default()
                    },
                    events: ActionBinding::default(),
                },
                text: "MarqueeTxt".to_owned(),
                max_width: Some(200.0),
                speed_px_per_sec: None,
                paused: true,
                gap: None,
            },
            ViewNode::Canvas {
                props: NodeProps::default(),
                width: 120.0,
                height: 40.0,
                ops: vec![CanvasOp::Text {
                    x: 10.0,
                    y: 10.0,
                    text: "CanvasTxt".to_owned(),
                    color: None,
                    font_size: Some(10.0),
                    font_family: None,
                    align: TextAlign::Left,
                }],
            },
        ],
    };

    let render_at_base = |base_size: f32| {
        let ctx = RenderViewCtx {
            metrics: crate::BarMetrics::from_base_size(base_size),
            ..RenderViewCtx::default()
        };
        let el = render_view_node(&panel_tree, "test.scale", &ctx, &look, &sink);
        layout_elements(rune::col().w(400.0).h(1200.0).child(el), (400.0, 1200.0))
    };

    let els_1x = render_at_base(12.0);
    let els_1_5x = render_at_base(18.0);

    let font_size_for_text = |elements: &[rune::ElementInfo], needle: &str| -> f32 {
        elements
            .iter()
            .find(|e| e.text.as_deref() == Some(needle))
            .and_then(|e| e.text_style.as_ref())
            .map(|ts| ts.size)
            .unwrap_or_else(|| panic!("missing text element `{needle}` with text_style"))
    };

    // Exact expected sizes for explicit font_size nodes
    assert!((font_size_for_text(&els_1x, "Explicit 12px") - 12.0).abs() < 1e-3);
    assert!((font_size_for_text(&els_1_5x, "Explicit 12px") - 18.0).abs() < 1e-3);
    assert!((font_size_for_text(&els_1x, "ActionBtn") - 14.0).abs() < 1e-3);
    assert!((font_size_for_text(&els_1_5x, "ActionBtn") - 21.0).abs() < 1e-3);
    assert!((font_size_for_text(&els_1x, "MarqueeTxt") - 11.0).abs() < 1e-3);
    assert!((font_size_for_text(&els_1_5x, "MarqueeTxt") - 16.5).abs() < 1e-3);
    assert!((font_size_for_text(&els_1x, "CanvasTxt") - 10.0).abs() < 1e-3);
    assert!((font_size_for_text(&els_1_5x, "CanvasTxt") - 15.0).abs() < 1e-3);

    // Every single control text element scales cleanly by 1.5x (never unscaled or double-scaled)
    for label in [
        "Default size",
        "HeroTitle",
        "HeroSub",
        "SECTIONHDR",
        "ToggleLbl",
        "ToggleDesc",
        "SliderLbl",
        "50%",
        "DropLbl",
        "DropVal",
        "SegOpt",
        "FieldVal",
        "NumLbl",
        "42px",
        "MenuLbl",
        "MenuTrail",
    ] {
        let s1 = font_size_for_text(&els_1x, label);
        let s15 = font_size_for_text(&els_1_5x, label);
        assert!(
            (s15 - s1 * 1.5).abs() < 0.05,
            "text `{label}` must scale 1.5x with font_scale (1x={s1}, 1.5x={s15})"
        );
    }
}

#[test]
fn network_and_monitor_panels_layout_cleanly_without_overflow_truncation_or_empty_icon_children() {
    use runeshell_luau::{
        HostBridge, HostResult, ProcessRunOutput, ProcessRunRequest, ServiceDomain,
    };

    struct NetMonHostBridge;
    impl HostBridge for NetMonHostBridge {
        fn timer_schedule(
            &self,
            _ext_id: &str,
            _spec: runeshell_luau::TimerSpec,
        ) -> HostResult<String> {
            Ok("test-timer-1".to_owned())
        }

        fn service_call(
            &self,
            _ext_id: &str,
            domain: ServiceDomain,
            method: &str,
            _params: serde_json::Value,
        ) -> HostResult<serde_json::Value> {
            match (domain, method) {
                (ServiceDomain::Network, "status") => Ok(json!({
                    "available": true,
                    "wireless_enabled": true,
                    "connectivity": "full",
                    "active_kind": "ethernet",
                    "active_iface": "enp6s0",
                    "ethernet_speed_mbps": 1000,
                    "ipv4_address": "192.168.1.42",
                    "gateway": "192.168.1.1",
                    "ping_ms": 12.0,
                    "packet_loss_pct": 0.0,
                    "band": "auto",
                    "dns": "cloudflare",
                    "devices": [
                        {
                            "iface": "enp6s0",
                            "kind": "ethernet",
                            "connected": true,
                            "speed_mbps": 1000,
                            "ipv4_address": "192.168.1.42",
                            "gateway": "192.168.1.1"
                        }
                    ],
                    "access_points": [
                        {
                            "ssid": "HomeFiber",
                            "bssid": "AA:BB:CC:DD:EE:01",
                            "strength": 88,
                            "frequency_mhz": 5180,
                            "band": "5ghz",
                            "secured": true,
                            "active": true,
                            "known": true
                        },
                        {
                            "ssid": "CafeGuest",
                            "bssid": "AA:BB:CC:DD:EE:02",
                            "strength": 54,
                            "frequency_mhz": 2437,
                            "band": "2.4ghz",
                            "secured": true,
                            "active": false,
                            "known": false
                        }
                    ],
                    "stats": {
                        "iface": "enp6s0",
                        "rx_bytes": 1_073_741_824,
                        "tx_bytes": 268_435_456,
                        "rx_bytes_per_sec": 496_537.6,
                        "tx_bytes_per_sec": 131_072.0
                    }
                })),
                (ServiceDomain::Hyprland, "monitors") => Ok(json!([
                    {
                        "id": 0,
                        "name": "DP-3",
                        "width": 3840,
                        "height": 2160,
                        "scale": 1.6,
                        "active_workspace_id": 1,
                        "focused": true
                    },
                    {
                        "id": 1,
                        "name": "eDP-1",
                        "width": 2560,
                        "height": 1440,
                        "scale": 1.6,
                        "active_workspace_id": 2,
                        "focused": false
                    }
                ])),
                _ => Ok(json!(null)),
            }
        }

        fn process_run(
            &self,
            _ext_id: &str,
            request: ProcessRunRequest,
        ) -> HostResult<ProcessRunOutput> {
            if request.program == "omarchy-monitor-state" {
                let stdout = json!({
                    "text_size": 12,
                    "mirror": false,
                    "monitors": [
                        {
                            "id": 0,
                            "name": "DP-3",
                            "description": "Studio Display 5K",
                            "internal": false,
                            "focused": true,
                            "width": 3840,
                            "height": 2160,
                            "refresh": 144,
                            "scale": 1.6,
                            "x": 0,
                            "y": 0,
                            "transform": 0,
                            "brightness": 80,
                            "ppi": 163,
                            "modes": [
                                { "width": 3840, "height": 2160, "refresh": 144 },
                                { "width": 3840, "height": 2160, "refresh": 120 },
                                { "width": 3840, "height": 2160, "refresh": 60 },
                                { "width": 2560, "height": 1440, "refresh": 144 },
                                { "width": 1920, "height": 1080, "refresh": 60 }
                            ]
                        },
                        {
                            "id": 1,
                            "name": "eDP-1",
                            "description": "Built-in Display",
                            "internal": true,
                            "focused": false,
                            "width": 2560,
                            "height": 1440,
                            "refresh": 120,
                            "scale": 1.6,
                            "x": 2400,
                            "y": 300,
                            "transform": 0,
                            "brightness": 65,
                            "ppi": 210,
                            "modes": [
                                { "width": 2560, "height": 1440, "refresh": 120 },
                                { "width": 1920, "height": 1080, "refresh": 60 }
                            ]
                        }
                    ]
                })
                .to_string();
                return Ok(ProcessRunOutput {
                    exit_code: 0,
                    stdout,
                    stderr: String::new(),
                    timed_out: false,
                });
            }
            Ok(ProcessRunOutput {
                exit_code: 0,
                stdout: String::new(),
                stderr: String::new(),
                timed_out: false,
            })
        }
    }

    // Build an Everforest dark SurfaceContext so palette parity is tested end-to-end.
    let ef_dir = TempDir::new().expect("everforest tempdir");
    fs::create_dir_all(ef_dir.path().join("theme")).expect("mkdir theme");
    fs::write(ef_dir.path().join("theme.name"), "everforest\n").expect("write slug");
    fs::write(
        ef_dir.path().join("theme/colors.toml"),
        "mode = \"dark\"\nbackground = \"#2d353b\"\ndark_background = \"#21272c\"\nlighter_background = \"#343f44\"\nforeground = \"#d3c6aa\"\naccent = \"#a7c080\"\n",
    )
    .expect("write everforest colors");
    let mut ctx = make_surface_ctx(ShellConfig::default(), ShellStyleConfig::default());
    ctx.snapshot.theme = ShellTheme::load_from_dir(&ThemeSource::OmarchyLive, ef_dir.path());

    let ext_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("extensions");
    let mut manager = ExtensionManager::with_dirs(Arc::new(NetMonHostBridge), Some(ext_dir), None);
    let errs = manager.discover_and_load();
    assert!(errs.is_empty(), "extensions should load cleanly: {errs:?}");
    let extensions = Arc::new(Mutex::new(manager));
    let sink: Arc<dyn LuauActionSink> = Arc::new(NoopActionSink);

    let measure_natural_width = |content: &str, style: &rune::ResolvedTextStyle| -> f32 {
        let mut ts = rune::TextStyle::new(style.size, style.weight);
        if style.italic {
            ts = ts.italic();
        }
        if style.tracking != 0.0 {
            ts = ts.tracking(style.tracking);
        }
        let probe = layout_elements(
            rune::el()
                .w(1000.0)
                .h(200.0)
                .child(rune::text(content).font(ts).nowrap().key("probe")),
            (1000.0, 200.0),
        );
        find_rect(&probe, "probe")[2]
    };

    let is_descendant_of =
        |elements: &[rune::ElementInfo], mut idx: usize, ancestor: usize| -> bool {
            while let Some(parent) = elements[idx].parent {
                if parent == ancestor {
                    return true;
                }
                idx = parent;
            }
            false
        };

    // 1. omarchy.network at 440px outer width (410px inner width with 14px padding + 1px border)
    {
        let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
        popups.lock().expect("lock").request_popout(
            PopoutKind::KeyboardPanel(KeyboardPanelSpec {
                owner_id: "omarchy.network".to_owned(),
                namespace: "runeshell-panel-network".to_owned(),
                section: BarSection::Right,
                anchor_rect: LogicalRect {
                    x: 1700.0,
                    y: 0.0,
                    width: 28.0,
                    height: 26.0,
                },
                card_size: (440.0, 620.0),
                bar_edge: BarEdge::Top,
                bar_thickness: 26.0,
                gaps_out: 8.0,
                monitor_size: (1920.0, 1080.0),
                monitor_global_id: Some(7),
                focus_prime_duration: FOCUS_PRIME_DURATION,
            }),
            false,
            Instant::now(),
        );

        let surface = LuauPanelSurface::new(
            Arc::clone(&extensions),
            Arc::clone(&sink),
            Arc::clone(&popups),
        );
        let elements = layout_elements(surface.compose_panel_el(&ctx), (1920.0, 1080.0));

        let (card_idx, card_el) = elements
            .iter()
            .enumerate()
            .find(|(_, e)| e.key.as_deref() == Some("luau-panel-card-omarchy.network"))
            .expect("network card element");
        let card = card_el.rect;
        assert!((card[2] - 440.0).abs() < 0.5, "card width={}", card[2]);

        // Wi-Fi AP rows inside `wifi_list_scroll` must reserve a 10px right scrollbar gutter.
        let scroll_el = elements
            .iter()
            .find(|e| e.key.as_deref() == Some("omarchy.network:wifi_list_scroll"))
            .expect("wifi_list_scroll element");
        let ap_row_el = elements
            .iter()
            .find(|e| e.key.as_deref() == Some("omarchy.network:ap:HomeFiber"))
            .expect("ap:HomeFiber row");
        let right_gutter =
            (scroll_el.rect[0] + scroll_el.rect[2]) - (ap_row_el.rect[0] + ap_row_el.rect[2]);
        assert!(
            right_gutter >= 9.5,
            "expected >=10px right scrollbar gutter inside wifi_list_scroll, got {right_gutter:.2} (scroll={:?}, row={:?})",
            scroll_el.rect,
            ap_row_el.rect
        );

        // Zero horizontal overflow for every descendant inside the card.
        for (idx, elem) in elements.iter().enumerate() {
            if is_descendant_of(&elements, idx, card_idx) && elem.rect[2] > 0.0 {
                assert!(
                    elem.rect[0] >= card[0] - 0.5
                        && elem.rect[0] + elem.rect[2] <= card[0] + card[2] + 0.5,
                    "network element {:?} (text={:?}) overflowed card [{}, {}]: rect={:?}",
                    elem.key,
                    elem.text,
                    card[0],
                    card[0] + card[2],
                    elem.rect
                );
            }
        }

        // Key labels must render at their full natural width with zero truncation.
        for needle in [
            "Ethernet · 1000 Mbps",
            "Wi-Fi",
            "484.9 KB/s",
            "Cloudflare",
            "Automatic",
        ] {
            let elem = elements
                .iter()
                .find(|e| e.text.as_deref() == Some(needle))
                .unwrap_or_else(|| panic!("missing network text element `{needle}`"));
            let ts = elem
                .text_style
                .as_ref()
                .unwrap_or_else(|| panic!("missing text_style for `{needle}`"));
            let natural_w = measure_natural_width(needle, ts);
            assert!(
                !elem.text_cut && elem.rect[2] + 0.5 >= natural_w,
                "network text `{needle}` truncated: text_cut={}, laid-out width={} < natural width={natural_w}",
                elem.text_cut,
                elem.rect[2]
            );
        }

        // Icon-only buttons must have exactly ONE centered child (no empty text("") sibling)
        // and fall back to their tooltip for accessibility label.
        for (btn_key, expected_tip) in [
            ("omarchy.network:speed_test_btn", "Speed Test"),
            ("omarchy.network:forget:HomeFiber", "Forget HomeFiber"),
        ] {
            let (btn_idx, btn) = elements
                .iter()
                .enumerate()
                .find(|(_, e)| e.key.as_deref() == Some(btn_key))
                .unwrap_or_else(|| panic!("missing icon-only button `{btn_key}`"));
            assert_eq!(
                btn.label.as_deref(),
                Some(expected_tip),
                "icon-only button `{btn_key}` should use tooltip as fallback a11y label"
            );
            let direct_children: Vec<&rune::ElementInfo> = elements
                .iter()
                .filter(|e| e.parent == Some(btn_idx))
                .collect();
            assert_eq!(
                direct_children.len(),
                1,
                "icon-only button `{btn_key}` must have exactly 1 child (no empty text child), got {}",
                direct_children.len()
            );
            let child = direct_children[0];
            let btn_cx = btn.rect[0] + btn.rect[2] * 0.5;
            let btn_cy = btn.rect[1] + btn.rect[3] * 0.5;
            let child_cx = child.rect[0] + child.rect[2] * 0.5;
            let child_cy = child.rect[1] + child.rect[3] * 0.5;
            assert!(
                (btn_cx - child_cx).abs() < 0.75 && (btn_cy - child_cy).abs() < 0.75,
                "icon-only button `{btn_key}` child must be centered: btn=({btn_cx},{btn_cy}) vs child=({child_cx},{child_cy})"
            );
        }
    }

    // 2. omarchy.monitor at production 380px outer width (350px inner width)
    {
        let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
        popups.lock().expect("lock").request_popout(
            PopoutKind::KeyboardPanel(KeyboardPanelSpec {
                owner_id: "omarchy.monitor".to_owned(),
                namespace: "runeshell-panel-monitor".to_owned(),
                section: BarSection::Right,
                anchor_rect: LogicalRect {
                    x: 1740.0,
                    y: 0.0,
                    width: 28.0,
                    height: 26.0,
                },
                card_size: (380.0, 760.0),
                bar_edge: BarEdge::Top,
                bar_thickness: 26.0,
                gaps_out: 8.0,
                monitor_size: (1920.0, 1080.0),
                monitor_global_id: Some(7),
                focus_prime_duration: FOCUS_PRIME_DURATION,
            }),
            false,
            Instant::now(),
        );

        let surface = LuauPanelSurface::new(
            Arc::clone(&extensions),
            Arc::clone(&sink),
            Arc::clone(&popups),
        );
        let elements = layout_elements(surface.compose_panel_el(&ctx), (1920.0, 1080.0));

        let (card_idx, card_el) = elements
            .iter()
            .enumerate()
            .find(|(_, e)| e.key.as_deref() == Some("luau-panel-card-omarchy.monitor"))
            .expect("monitor card element");
        let card = card_el.rect;
        assert!((card[2] - 380.0).abs() < 0.5, "card width={}", card[2]);

        for (idx, elem) in elements.iter().enumerate() {
            if is_descendant_of(&elements, idx, card_idx) && elem.rect[2] > 0.0 {
                assert!(
                    elem.rect[0] >= card[0] - 0.5
                        && elem.rect[0] + elem.rect[2] <= card[0] + card[2] + 0.5,
                    "monitor element {:?} (text={:?}) overflowed card [{}, {}]: rect={:?}",
                    elem.key,
                    elem.text,
                    card[0],
                    card[0] + card[2],
                    elem.rect
                );
            }
        }

        for needle in [
            "1 · DP-3",
            "2 · eDP-1",
            "1.25×",
            "1.6×",
            "144 Hz",
            "1440p",
            "Extend",
            "Mirror",
        ] {
            let elem = elements
                .iter()
                .find(|e| e.text.as_deref() == Some(needle))
                .unwrap_or_else(|| panic!("missing monitor text element `{needle}`"));
            let ts = elem
                .text_style
                .as_ref()
                .unwrap_or_else(|| panic!("missing text_style for `{needle}`"));
            let natural_w = measure_natural_width(needle, ts);
            assert!(
                !elem.text_cut && elem.rect[2] + 0.5 >= natural_w,
                "monitor text `{needle}` truncated: text_cut={}, laid-out width={} < natural width={natural_w}",
                elem.text_cut,
                elem.rect[2]
            );
        }

        // Verify Arrangement canvas uses recessed well (surface.deep), raised inactive monitor
        // (surface.raised), and accent-tinted active monitor (accent.bg).
        let (_, view_node) = surface
            .render_active_panel_node(&ctx)
            .expect("monitor view node");
        let mut canvas_ops: Option<Vec<CanvasOp>> = None;
        fn find_canvas(node: &ViewNode, out: &mut Option<Vec<CanvasOp>>) {
            match node {
                ViewNode::Canvas { props, ops, .. }
                    if props.events.key.as_deref() == Some("monitor_layout_canvas") =>
                {
                    *out = Some(ops.clone());
                }
                ViewNode::Row { children, .. }
                | ViewNode::Col { children, .. }
                | ViewNode::Stack { children, .. }
                | ViewNode::Scroll { children, .. }
                | ViewNode::Grid { children, .. }
                | ViewNode::Box { children, .. } => {
                    for c in children {
                        find_canvas(c, out);
                    }
                }
                _ => {}
            }
        }
        find_canvas(&view_node, &mut canvas_ops);
        let ops = canvas_ops.expect("monitor_layout_canvas must exist");
        let rect_fills: Vec<Option<&str>> = ops
            .iter()
            .filter_map(|op| match op {
                CanvasOp::Rect { fill, .. } => Some(fill.as_deref()),
                _ => None,
            })
            .collect();
        assert_eq!(rect_fills[0], Some("surface.deep"));
        assert!(rect_fills.contains(&Some("accent.bg")));
        assert!(rect_fills.contains(&Some("surface.raised")));
    }

    // 3. Direct panel_action_button icon-only check (panel_ui.rs)
    let icon_btn = crate::panel_action_button(
        "icon-only-action",
        "",
        Some(crate::BarGlyph::Lucide(
            strata_kit::icons::IconName::Settings,
        )),
        crate::ActionTone::Neutral,
        &ctx.snapshot.theme.look,
        |_: &mut ()| {},
    )
    .w(32.0);
    let btn_els = layout_elements(rune::col().w(80.0).h(80.0).child(icon_btn), (80.0, 80.0));
    let (idx, btn_info) = btn_els
        .iter()
        .enumerate()
        .find(|(_, e)| e.key.as_deref() == Some("icon-only-action"))
        .expect("icon-only-action");
    let children: Vec<_> = btn_els.iter().filter(|e| e.parent == Some(idx)).collect();
    assert_eq!(
        children.len(),
        1,
        "panel_action_button with empty label and glyph must omit empty text(\"\") child"
    );
    let child_cx = children[0].rect[0] + children[0].rect[2] * 0.5;
    let btn_cx = btn_info.rect[0] + btn_info.rect[2] * 0.5;
    assert!(
        (child_cx - btn_cx).abs() < 0.75,
        "panel_action_button icon must be centered: btn_cx={btn_cx}, child_cx={child_cx}"
    );
}

#[test]
fn active_pill_segmented_and_primary_buttons_maintain_readable_contrast_across_rest_hover_and_press()
 {
    fn srgb_to_linear(c: f32) -> f32 {
        let c = c.clamp(0.0, 1.0);
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    }

    fn linear_to_srgb(c: f32) -> f32 {
        let c = c.clamp(0.0, 1.0);
        if c <= 0.003_130_8 {
            c * 12.92
        } else {
            1.055 * c.powf(1.0 / 2.4) - 0.055
        }
    }

    fn color_to_srgb(c: rune::Color) -> [f32; 4] {
        [
            linear_to_srgb(c.r),
            linear_to_srgb(c.g),
            linear_to_srgb(c.b),
            c.a.clamp(0.0, 1.0),
        ]
    }

    fn relative_luminance_srgb(srgb: [f32; 3]) -> f32 {
        0.2126 * srgb_to_linear(srgb[0])
            + 0.7152 * srgb_to_linear(srgb[1])
            + 0.0722 * srgb_to_linear(srgb[2])
    }

    // `Instance::fill` stores premultiplied sRGB RGBA channels.
    fn composite_premul_srgb_over(premul_fg: [f32; 4], bg_srgb: [f32; 3]) -> [f32; 3] {
        let a = premul_fg[3].clamp(0.0, 1.0);
        [
            (premul_fg[0] + bg_srgb[0] * (1.0 - a)).clamp(0.0, 1.0),
            (premul_fg[1] + bg_srgb[1] * (1.0 - a)).clamp(0.0, 1.0),
            (premul_fg[2] + bg_srgb[2] * (1.0 - a)).clamp(0.0, 1.0),
        ]
    }

    fn composite_color_over(fg: rune::Color, bg_srgb: [f32; 3]) -> [f32; 3] {
        let s = color_to_srgb(fg);
        composite_premul_srgb_over([s[0] * s[3], s[1] * s[3], s[2] * s[3], s[3]], bg_srgb)
    }

    fn contrast_ratio_srgb(fg: [f32; 3], bg: [f32; 3]) -> f32 {
        let l1 = relative_luminance_srgb(fg);
        let l2 = relative_luminance_srgb(bg);
        let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
        (hi + 0.05) / (lo + 0.05)
    }

    let ef_dir = TempDir::new().expect("everforest tempdir");
    fs::create_dir_all(ef_dir.path().join("theme")).expect("mkdir theme");
    fs::write(ef_dir.path().join("theme.name"), "everforest\n").expect("write slug");
    fs::write(
        ef_dir.path().join("theme/colors.toml"),
        "mode = \"dark\"\nbackground = \"#2d353b\"\ndark_background = \"#21272c\"\nlighter_background = \"#343f44\"\nforeground = \"#d3c6aa\"\naccent = \"#a7c080\"\n",
    )
    .expect("write everforest colors");

    let themes: Vec<(&str, strata_kit::look::Look, bool)> = vec![
        (
            "everforest-dark",
            ShellTheme::load_from_dir(&ThemeSource::OmarchyLive, ef_dir.path()).look,
            true,
        ),
        (
            "omarchy-light",
            ShellTheme::load(&ThemeSource::Bundled {
                id: "omarchy-light".to_owned(),
            })
            .look,
            false,
        ),
        (
            "catppuccin-latte",
            ShellTheme::load(&ThemeSource::Bundled {
                id: "catppuccin-latte".to_owned(),
            })
            .look,
            false,
        ),
        (
            "everforest-light-hard",
            ShellTheme::load(&ThemeSource::Bundled {
                id: "everforest-light-hard".to_owned(),
            })
            .look,
            false,
        ),
    ];

    let sink: Arc<dyn LuauActionSink> = Arc::new(NoopActionSink);
    let rctx = RenderViewCtx::default();

    let tree = ViewNode::Col {
        props: NodeProps {
            style: NodeStyle {
                width: Some(320.0),
                padding: Some(EdgeInsets::all(12.0)),
                gap: Some(10.0),
                ..NodeStyle::default()
            },
            events: ActionBinding::default(),
        },
        children: vec![
            ViewNode::Button {
                props: NodeProps {
                    events: ActionBinding {
                        key: Some("active-pill".to_owned()),
                        on_press: Some(ActionRef::new("pick_4k")),
                        ..ActionBinding::default()
                    },
                    ..NodeProps::default()
                },
                label: "4K".to_owned(),
                icon: None,
                variant: ButtonVariant::Pill,
                disabled: false,
                active: true,
            },
            ViewNode::Segmented {
                props: NodeProps {
                    events: ActionBinding {
                        key: Some("seg-mode".to_owned()),
                        ..ActionBinding::default()
                    },
                    ..NodeProps::default()
                },
                selected: Some("extend".to_owned()),
                options: vec![
                    ChoiceOption {
                        value: "extend".to_owned(),
                        label: "Extend".to_owned(),
                        icon: None,
                        disabled: false,
                    },
                    ChoiceOption {
                        value: "mirror".to_owned(),
                        label: "Mirror".to_owned(),
                        icon: None,
                        disabled: false,
                    },
                ],
                disabled: false,
                on_change: Some(ActionRef::new("set_mode")),
            },
            ViewNode::Button {
                props: NodeProps {
                    events: ActionBinding {
                        key: Some("primary-btn".to_owned()),
                        on_press: Some(ActionRef::new("apply")),
                        ..ActionBinding::default()
                    },
                    ..NodeProps::default()
                },
                label: "Apply".to_owned(),
                icon: None,
                variant: ButtonVariant::Primary,
                disabled: false,
                active: false,
            },
            ViewNode::Button {
                props: NodeProps {
                    events: ActionBinding {
                        key: Some("active-ghost".to_owned()),
                        on_press: Some(ActionRef::new("ghost_act")),
                        ..ActionBinding::default()
                    },
                    ..NodeProps::default()
                },
                label: "Active Ghost".to_owned(),
                icon: None,
                variant: ButtonVariant::Ghost,
                disabled: false,
                active: true,
            },
            ViewNode::Toggle {
                props: NodeProps {
                    events: ActionBinding {
                        key: Some("checked-toggle".to_owned()),
                        ..ActionBinding::default()
                    },
                    ..NodeProps::default()
                },
                label: "Wi-Fi".to_owned(),
                description: None,
                checked: true,
                disabled: false,
                on_change: Some(ActionRef::new("toggle_wifi")),
            },
            ViewNode::Button {
                props: NodeProps {
                    events: ActionBinding {
                        key: Some("disabled-active-default".to_owned()),
                        on_press: Some(ActionRef::new("noop")),
                        ..ActionBinding::default()
                    },
                    ..NodeProps::default()
                },
                label: "Pinned".to_owned(),
                icon: None,
                variant: ButtonVariant::Default,
                disabled: true,
                active: true,
            },
        ],
    };

    fn view(tree: &rune::El, _cx: &mut rune::Cx<rune::El>) -> rune::El {
        tree.clone()
    }

    let find_painted_fill = |rt: &rune::Runtime<rune::El>, rect: [f32; 4]| -> [f32; 4] {
        rt.instances
            .iter()
            .find(|inst| {
                (inst.rect[0] - rect[0]).abs() < 2.0
                    && (inst.rect[1] - rect[1]).abs() < 2.0
                    && (inst.rect[2] - rect[2]).abs() < 2.0
                    && (inst.rect[3] - rect[3]).abs() < 2.0
                    && inst.fill[3] > 0.0
            })
            .unwrap_or_else(|| panic!("missing painted instance for rect {rect:?}"))
            .fill
    };

    for (theme_name, look, expect_accent_ink) in &themes {
        let c = &look.kit.c;
        let card_bg_color = look.kit.alpha(c.bg_base, 0.98);
        let card_bg_srgb = composite_color_over(card_bg_color, [0.0, 0.0, 0.0]);

        let lowered = render_view_node(&tree, "test.contrast", &rctx, look, &sink);
        let root = rune::col()
            .w(360.0)
            .h(360.0)
            .fill(card_bg_color)
            .child(lowered);

        let mut rt = rune::Runtime::new(root, view, (360.0, 360.0), rune::Env::new(true, 1.0));
        let mut now = 0.0_f64;
        rt.frame(now);

        let submit_hover_s = color_to_srgb(c.submit_hover);
        let submit_hover_premul = [
            submit_hover_s[0] * submit_hover_s[3],
            submit_hover_s[1] * submit_hover_s[3],
            submit_hover_s[2] * submit_hover_s[3],
            submit_hover_s[3],
        ];

        for (ctrl_key, label_text, backdrop_srgb) in [
            ("test.contrast:active-pill", "4K", card_bg_srgb),
            (
                "test.contrast:seg-mode-extend",
                "Extend",
                composite_color_over(look.fill.muted, card_bg_srgb),
            ),
            ("test.contrast:primary-btn", "Apply", card_bg_srgb),
            ("test.contrast:active-ghost", "Active Ghost", card_bg_srgb),
        ] {
            // Rest state (pointer outside controls)
            rt.pointer_move(1.0, 1.0);
            for _ in 0..3 {
                now += 0.5;
                rt.frame(now);
            }
            let rest_els = rt.elements();
            let rest_ctrl = rest_els
                .iter()
                .find(|e| e.key.as_deref() == Some(ctrl_key))
                .unwrap_or_else(|| panic!("[{theme_name}] missing control `{ctrl_key}`"));
            let rest_txt = rest_els
                .iter()
                .find(|e| e.text.as_deref() == Some(label_text))
                .unwrap_or_else(|| panic!("[{theme_name}] missing text `{label_text}`"));
            let rest_fill = find_painted_fill(&rt, rest_ctrl.rect);

            let cx = rest_ctrl.rect[0] + rest_ctrl.rect[2] * 0.5;
            let cy = rest_ctrl.rect[1] + rest_ctrl.rect[3] * 0.5;

            // Hover state
            rt.pointer_move(cx, cy);
            for _ in 0..3 {
                now += 0.5;
                rt.frame(now);
            }
            let hover_els = rt.elements();
            let hover_ctrl = hover_els
                .iter()
                .find(|e| e.key.as_deref() == Some(ctrl_key))
                .expect("hovered control");
            let hover_txt = hover_els
                .iter()
                .find(|e| e.text.as_deref() == Some(label_text))
                .expect("hovered text");
            let hover_fill = find_painted_fill(&rt, hover_ctrl.rect);

            // Press state
            rt.pointer_down(cx, cy);
            for _ in 0..3 {
                now += 0.5;
                rt.frame(now);
            }
            let press_els = rt.elements();
            let press_ctrl = press_els
                .iter()
                .find(|e| e.key.as_deref() == Some(ctrl_key))
                .expect("pressed control");
            let press_txt = press_els
                .iter()
                .find(|e| e.text.as_deref() == Some(label_text))
                .expect("pressed text");
            let press_fill = find_painted_fill(&rt, press_ctrl.rect);
            // Release outside the button bounds to cancel press without firing SurfaceHost on_press.
            rt.pointer_move(1.0, 1.0);
            rt.pointer_up(1.0, 1.0);

            for (phase, fill, txt) in [
                ("rest", rest_fill, rest_txt),
                ("hover", hover_fill, hover_txt),
                ("press", press_fill, press_txt),
            ] {
                let fg = txt.text_color.expect("text color");
                if *expect_accent_ink {
                    assert_eq!(
                        fg, c.text_accent,
                        "[{theme_name}] {ctrl_key} ({phase}) should preserve accent foreground ink"
                    );
                } else {
                    assert!(
                        fg == c.text_accent || fg == c.text_strong,
                        "[{theme_name}] {ctrl_key} ({phase}) should select theme-palette ink (text_accent or text_strong), got {fg:?} (raw BLACK={:?})",
                        rune::Color::BLACK
                    );
                    if c.text_strong != rune::Color::BLACK && c.text_accent != rune::Color::BLACK {
                        assert_ne!(
                            fg,
                            rune::Color::BLACK,
                            "[{theme_name}] {ctrl_key} ({phase}) must not bypass theme text_strong for raw Color::BLACK"
                        );
                    }
                }
                assert_ne!(
                    fg, c.text_inverse,
                    "[{theme_name}] {ctrl_key} ({phase}) must never pair text_inverse with translucent hover fills"
                );
                let is_submit_hover =
                    (0..4).all(|i| (fill[i] - submit_hover_premul[i]).abs() < 1e-3);
                assert!(
                    !is_submit_hover,
                    "[{theme_name}] {ctrl_key} ({phase}) must never paint unmapped dark kit.c.submit_hover"
                );
                let fg_srgb = color_to_srgb(fg);
                let effective_bg = composite_premul_srgb_over(fill, backdrop_srgb);
                let ratio = contrast_ratio_srgb([fg_srgb[0], fg_srgb[1], fg_srgb[2]], effective_bg);
                assert!(
                    ratio >= 3.0,
                    "[{theme_name}] {ctrl_key} ({phase}) contrast ratio too low ({ratio:.2}): fg_srgb={fg_srgb:?}, fill={fill:?}, effective_bg={effective_bg:?}"
                );
            }

            assert!(
                hover_fill[3] > rest_fill[3] + 0.02,
                "[{theme_name}] {ctrl_key} hover fill alpha ({}) should visibly intensify over rest ({})",
                hover_fill[3],
                rest_fill[3]
            );
            assert!(
                press_fill[3] > hover_fill[3] + 0.02,
                "[{theme_name}] {ctrl_key} press fill alpha ({}) should visibly intensify over hover ({})",
                press_fill[3],
                hover_fill[3]
            );
        }

        // Checked Toggle: verify row hover/press fills + knob-vs-track and label-vs-row contrast >= 3.0:1.
        {
            rt.pointer_move(1.0, 1.0);
            for _ in 0..3 {
                now += 0.5;
                rt.frame(now);
            }
            let rest_els = rt.elements();
            let toggle_row = rest_els
                .iter()
                .find(|e| e.key.as_deref() == Some("test.contrast:checked-toggle"))
                .expect("checked toggle row");
            let cx = toggle_row.rect[0] + toggle_row.rect[2] * 0.5;
            let cy = toggle_row.rect[1] + toggle_row.rect[3] * 0.5;

            for phase in ["rest", "hover", "press"] {
                match phase {
                    "rest" => rt.pointer_move(1.0, 1.0),
                    "hover" => rt.pointer_move(cx, cy),
                    "press" => rt.pointer_down(cx, cy),
                    _ => unreachable!(),
                }
                for _ in 0..3 {
                    now += 0.5;
                    rt.frame(now);
                }
                let els = rt.elements();
                let row_el = els
                    .iter()
                    .find(|e| e.key.as_deref() == Some("test.contrast:checked-toggle"))
                    .expect("toggle row");
                let track_el = els
                    .iter()
                    .find(|e| e.key.as_deref() == Some("test.contrast:checked-toggle-track"))
                    .expect("toggle track");
                let knob_el = els
                    .iter()
                    .find(|e| e.key.as_deref() == Some("test.contrast:checked-toggle-knob"))
                    .expect("toggle knob");
                let lbl_el = els
                    .iter()
                    .find(|e| e.text.as_deref() == Some("Wi-Fi"))
                    .expect("toggle label");

                let row_bg = match phase {
                    "rest" => card_bg_srgb,
                    _ => {
                        let row_fill = find_painted_fill(&rt, row_el.rect);
                        composite_premul_srgb_over(row_fill, card_bg_srgb)
                    }
                };
                let track_fill = find_painted_fill(&rt, track_el.rect);
                let track_bg = composite_premul_srgb_over(track_fill, row_bg);
                let knob_fill = find_painted_fill(&rt, knob_el.rect);
                let knob_rgb = composite_premul_srgb_over(knob_fill, track_bg);
                let knob_ratio = contrast_ratio_srgb(knob_rgb, track_bg);
                assert!(
                    knob_ratio >= 3.0,
                    "[{theme_name}] checked toggle ({phase}) knob-vs-track contrast too low ({knob_ratio:.2}): knob={knob_rgb:?}, track={track_bg:?}"
                );
                if !*expect_accent_ink {
                    let theme_knob_choices = [
                        c.bg_accent,
                        c.text_strong,
                        look.transparency.opaque(c.surface_raised),
                        c.text_inverse,
                    ];
                    assert!(
                        theme_knob_choices.contains(&knob_el.fill),
                        "[{theme_name}] checked toggle ({phase}) must select a theme-palette knob color instead of raw black/white, got {:?}",
                        knob_el.fill
                    );
                }

                let lbl_fg = color_to_srgb(lbl_el.text_color.expect("toggle label color"));
                let lbl_ratio = contrast_ratio_srgb([lbl_fg[0], lbl_fg[1], lbl_fg[2]], row_bg);
                assert!(
                    lbl_ratio >= 3.0,
                    "[{theme_name}] checked toggle ({phase}) label contrast too low ({lbl_ratio:.2})"
                );
            }
            rt.pointer_move(1.0, 1.0);
            rt.pointer_up(1.0, 1.0);
        }

        // Disabled + active ButtonVariant::Default must preserve accent styling (not neutral look.fill.muted).
        let final_els = rt.elements();
        let disabled_active = final_els
            .iter()
            .find(|e| e.key.as_deref() == Some("test.contrast:disabled-active-default"))
            .expect("disabled active default button");
        assert_eq!(
            disabled_active.fill,
            look.kit.alpha(c.bg_accent, 0.20),
            "[{theme_name}] disabled + active Default button must preserve accent fill"
        );
        assert_eq!(
            disabled_active.border_color,
            Some(look.kit.alpha(c.bg_accent, 0.65)),
            "[{theme_name}] disabled + active Default button must preserve accent border"
        );
    }
}

#[test]
fn luau_panel_card_respects_element_glow_spread_offset_and_drop_shadow() {
    use runeshell_services::LauncherSettings;

    let ext_root = TempDir::new().expect("tempdir");
    write_ext(
        ext_root.path(),
        "glowpanel",
        r#"
id = "test.glowpanel"
name = "Glow Panel"
version = "0.1.0"
kinds = ["panel"]
"#,
        r#"
local M = {}
function M.init(_ctx) return {} end
function M.render_panel(_state, _ctx)
    return ui.text("hello", { key = "lbl" })
end
return M
"#,
    );

    let mut mgr = ExtensionManager::with_dirs(
        Arc::new(NoopHostBridge),
        Some(ext_root.path().to_path_buf()),
        None,
    );
    assert!(mgr.discover_and_load().is_empty());
    let panel_surface = LuauPanelSurface::new(
        Arc::new(Mutex::new(mgr)),
        Arc::new(NoopActionSink),
        Arc::new(Mutex::new(PopupCoordinator::new())),
    );
    let empty_dir = ext_root.path().join("no-omarchy");

    let render_card_shadows = |settings: &LauncherSettings| -> Vec<rune::Shadow> {
        let mut ctx = make_surface_ctx(ShellConfig::default(), ShellStyleConfig::default());
        ctx.active_popout_owner = Some("test.glowpanel".to_owned());
        ctx.snapshot.theme = ShellTheme::load_from_dir_with_settings(
            &ThemeSource::Bundled {
                id: "catppuccin-mocha".to_owned(),
            },
            &empty_dir,
            settings,
        );
        let el = panel_surface.compose_panel_el(&ctx);
        let mut rt = rune::Runtime::new(
            el,
            |root: &rune::El, _cx: &mut rune::Cx<rune::El>| root.clone(),
            (1920.0, 1080.0),
            rune::Env::default(),
        );
        rt.frame(0.0);
        rt.presented_pose("luau-panel-card-test.glowpanel")
            .expect("panel card pose")
            .shadows()
            .to_vec()
    };

    // 1. Both glow and shadow disabled -> zero shadows on plugin panel card.
    let off = LauncherSettings {
        element_glow: false,
        element_shadow: false,
        ..LauncherSettings::default()
    };
    assert!(
        render_card_shadows(&off).is_empty(),
        "plugin panel must render zero shadows when both element_glow and element_shadow are off"
    );

    // 2. Glow enabled with custom blur/spread/offset, shadow disabled -> 1 accent glow shadow.
    let glow_only = LauncherSettings {
        element_glow: true,
        glow_blur: 26.0,
        glow_spread: 5.0,
        glow_offset_x: -3.0,
        glow_offset_y: 4.0,
        element_shadow: false,
        ..LauncherSettings::default()
    };
    let shadows = render_card_shadows(&glow_only);
    assert_eq!(shadows.len(), 1);
    assert!((shadows[0].blur - 26.0).abs() < 0.01);
    assert!((shadows[0].spread - 5.0).abs() < 0.01);
    assert!((shadows[0].x - -3.0).abs() < 0.01);
    assert!((shadows[0].y - 4.0).abs() < 0.01);
    assert!(!shadows[0].inset);

    // 3. Both drop shadow and glow enabled -> 2 shadows (drop shadow + accent glow).
    let both = LauncherSettings {
        element_glow: true,
        glow_blur: 22.0,
        glow_spread: 2.0,
        glow_offset_x: 0.0,
        glow_offset_y: 0.0,
        element_shadow: true,
        shadow_blur: 28.0,
        shadow_spread: -2.0,
        shadow_offset_x: 1.0,
        shadow_offset_y: 10.0,
        ..LauncherSettings::default()
    };
    let shadows_both = render_card_shadows(&both);
    assert_eq!(shadows_both.len(), 2);
    assert!((shadows_both[0].blur - 28.0).abs() < 0.01);
    assert!((shadows_both[0].spread - -2.0).abs() < 0.01);
    assert!((shadows_both[0].x - 1.0).abs() < 0.01);
    assert!((shadows_both[0].y - 10.0).abs() < 0.01);
    assert!((shadows_both[1].blur - 22.0).abs() < 0.01);
    assert!((shadows_both[1].spread - 2.0).abs() < 0.01);
}

#[test]
fn omarchy_media_marquee_uses_native_rune_slide_loop_in_headless_runtime() {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use runeshell_core::SurfaceHost;
    use runeshell_luau::{HostBridge, HostResult, ManifestSource};

    #[derive(Clone)]
    struct MockPlayer {
        title: String,
        artist: String,
        status: String,
    }

    struct DynamicMediaBridge {
        player: Arc<Mutex<MockPlayer>>,
    }

    impl HostBridge for DynamicMediaBridge {
        fn mpris_call(
            &self,
            _ext_id: &str,
            method: &str,
            _params: serde_json::Value,
        ) -> HostResult<serde_json::Value> {
            let p = self.player.lock().expect("player lock").clone();
            let entry = json!({
                "key": "spotify",
                "identity": "Spotify",
                "title": p.title,
                "artist": p.artist,
                "album": "Test Album",
                "playback_status": p.status,
                "can_play": true,
                "can_pause": true,
                "can_next": true,
                "can_previous": true,
            });
            match method {
                "players" => Ok(json!([entry])),
                "active" => Ok(entry),
                _ => Ok(serde_json::Value::Null),
            }
        }
    }

    let long_title = "An Extraordinarily Long Progressive Symphony Movement";
    let long_artist = "The Endless Horizon Philharmonic Orchestra";
    let long_label = format!("{long_title}  ·  {long_artist}");

    let player_state = Arc::new(Mutex::new(MockPlayer {
        title: long_title.to_owned(),
        artist: long_artist.to_owned(),
        status: "Playing".to_owned(),
    }));
    let bridge = Arc::new(DynamicMediaBridge {
        player: Arc::clone(&player_state),
    });

    let ext_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions/omarchy.media");
    let mut mgr = ExtensionManager::new(bridge);
    mgr.load_extension_dir(&ext_dir, ManifestSource::Bundled)
        .expect("load bundled omarchy.media");
    mgr.on_config_changed(
        "omarchy.media",
        json!({ "marqueeEnabled": true, "maxLabelWidth": 140 }),
    )
    .expect("apply media config");

    let extensions = Arc::new(Mutex::new(mgr));
    let sink: Arc<dyn LuauActionSink> = Arc::new(ExtensionActionSink::new(Arc::clone(&extensions)));
    let bar = LuauStatusBar::new(Arc::clone(&extensions), sink);

    let mut cfg = ShellConfig::default();
    cfg.bar.layout.left.clear();
    cfg.bar.layout.center_begin.clear();
    cfg.bar.layout.center = vec![WidgetEntry::new("omarchy.media")];
    cfg.bar.layout.center_end.clear();
    cfg.bar.layout.right.clear();
    cfg.bar.layout.tray.clear();

    let mut ctx = make_surface_ctx(cfg, ShellStyleConfig::default());
    ctx.snapshot.geometry.animations_enabled = true;

    struct CountingBar {
        inner: LuauStatusBar,
        view_calls: Arc<AtomicUsize>,
    }

    impl ShellComponent for CountingBar {
        fn spec(&self) -> runeshell_core::SurfaceSpec {
            self.inner.spec()
        }

        fn view(&self, ctx: &SurfaceContext, cx: &mut rune::Cx<SurfaceHost>) -> rune::El {
            self.view_calls.fetch_add(1, Ordering::Relaxed);
            self.inner.view(ctx, cx)
        }
    }

    let view_calls = Arc::new(AtomicUsize::new(0));
    let host = SurfaceHost::new(
        Box::new(CountingBar {
            inner: bar,
            view_calls: Arc::clone(&view_calls),
        }),
        ctx,
        ShellDispatcher::noop(),
    );
    let mut rt = rune::Runtime::new(
        host,
        |h: &SurfaceHost, cx| h.component.view(&h.ctx, cx),
        (1920.0, 30.0),
        rune::Env::new(true, 1.0),
    );

    let count_copies = |runtime: &rune::Runtime<SurfaceHost>, label: &str| -> usize {
        runtime
            .elements()
            .iter()
            .filter(|e| e.text.as_deref() == Some(label))
            .count()
    };

    let find_track_key = |runtime: &rune::Runtime<SurfaceHost>| -> Option<String> {
        runtime
            .elements()
            .into_iter()
            .filter_map(|e| e.key)
            .find(|k| k.contains(":track:"))
    };

    // 1. Long playing track -> native Rune LoopSpec::slide is active, 2 wrap copies rendered,
    //    and advancing frames slides the track smoothly with ZERO extra view() rebuilds!
    assert!(
        rt.frame(0.0),
        "overflowing playing media marquee must run native Rune slide loop"
    );
    assert_eq!(count_copies(&rt, &long_label), 2);
    let track_key = find_track_key(&rt).expect("active marquee track key");
    let pose_t0 = rt
        .presented(&track_key)
        .expect("track presented rect at t0")
        .0;

    // One follow-up frame drains initial `on_layout` anchor reporting; steady-state animation
    // frames thereafter must perform ZERO `view()` rebuilds!
    assert!(rt.frame(0.05));
    let views_steady_start = view_calls.load(Ordering::Relaxed);

    // During initial dwell (~1.5s, quantized piecewise curve), stays at x0 with zero view() calls.
    assert!(rt.frame(0.45));
    let pose_dwell = rt.presented(&track_key).expect("track rect during dwell").0;
    assert!(
        (pose_dwell[0] - pose_t0[0]).abs() < 1.0,
        "marquee must dwell near initial x0 (t0={}, dwell={})",
        pose_t0[0],
        pose_dwell[0]
    );

    // Advance into scrolling phase across multiple frames -> moves strictly left, ZERO view() rebuilds!
    assert!(rt.frame(1.5));
    assert!(rt.frame(2.0));
    let pose_scroll = rt
        .presented(&track_key)
        .expect("track rect during scroll")
        .0;
    assert!(
        pose_scroll[0] < pose_t0[0] - 40.0,
        "marquee must slide smoothly left via native LoopSpec::slide (t0={}, scroll={})",
        pose_t0[0],
        pose_scroll[0]
    );
    assert_eq!(
        view_calls.load(Ordering::Relaxed),
        views_steady_start,
        "native Rune marquee slide must advance with ZERO steady-state view() rebuilds"
    );

    // 2. Hovering pauses the marquee -> switches track_key from `:run` -> `:rest`, omits .looping(),
    //    and drops the old LoopTrack immediately (no blank-gap cool-down; next frame is 0-FPS idle!).
    assert!(
        track_key.ends_with(":run"),
        "active marquee track key must carry :run tag, got {track_key}"
    );
    extensions
        .lock()
        .expect("lock")
        .on_action("omarchy.media", "hover_change", json!({ "hovered": true }))
        .expect("hover enter");
    rt.update(|_, _| {});
    rt.frame(0.0);
    let paused_track_key = find_track_key(&rt).expect("paused marquee track key");
    assert!(
        paused_track_key.ends_with(":rest"),
        "paused marquee track key must switch to :rest tag, got {paused_track_key}"
    );
    assert_ne!(track_key, paused_track_key);
    assert_eq!(count_copies(&rt, &long_label), 1);
    // Switching `:run` -> `:rest` with `Transition::none()` drops the LoopTrack and avoids
    // enter/exit fades, settling to 0-FPS idle immediately (no 180ms cool-down!).
    rt.frame(0.016);
    assert!(
        !rt.frame(0.016),
        "hovered marquee must be immediately 0-FPS idle without cool-down"
    );

    extensions
        .lock()
        .expect("lock")
        .on_action("omarchy.media", "hover_change", json!({ "hovered": false }))
        .expect("hover leave");
    rt.update(|_, _| {});
    assert!(
        rt.frame(0.0),
        "unhovered playing marquee must resume native slide loop"
    );
    assert_eq!(count_copies(&rt, &long_label), 2);

    // 3. Bar hidden, fullscreen, and reduced motion all omit .looping() cleanly.
    rt.update(|h, _| h.ctx.bar_hidden = true);
    rt.frame(0.0);
    assert_eq!(count_copies(&rt, &long_label), 1);
    rt.frame(2.0);
    assert!(!rt.frame(0.05), "hidden bar must have zero active loops");
    rt.update(|h, _| h.ctx.bar_hidden = false);
    assert!(rt.frame(0.0));
    assert_eq!(count_copies(&rt, &long_label), 2);

    rt.update(|h, _| h.ctx.under_fullscreen = true);
    rt.frame(0.0);
    assert_eq!(count_copies(&rt, &long_label), 1);
    rt.frame(2.0);
    assert!(
        !rt.frame(0.05),
        "fullscreen bar must have zero active loops"
    );
    rt.update(|h, _| h.ctx.under_fullscreen = false);
    assert!(rt.frame(0.0));

    rt.update(|h, _| h.ctx.snapshot.geometry.animations_enabled = false);
    rt.frame(0.0);
    assert_eq!(count_copies(&rt, &long_label), 1);
    rt.frame(2.0);
    assert!(
        !rt.frame(0.05),
        "reduced motion must have zero active loops"
    );
    rt.update(|h, _| h.ctx.snapshot.geometry.animations_enabled = true);

    // 4. Paused track -> omits .looping().
    player_state.lock().expect("lock").status = "Paused".to_owned();
    let _ = extensions
        .lock()
        .expect("lock")
        .on_event("mpris.changed", serde_json::Value::Null);
    rt.update(|_, _| {});
    rt.frame(0.0);
    assert_eq!(count_copies(&rt, &long_label), 1);
    rt.frame(2.0);
    assert!(!rt.frame(0.05), "paused player must have zero active loops");

    // 5. Short title fitting within max_width -> 1 copy, zero active loops.
    {
        let mut p = player_state.lock().expect("lock");
        p.title = "Short".to_owned();
        p.artist = "Hit".to_owned();
        p.status = "Playing".to_owned();
    }
    let _ = extensions
        .lock()
        .expect("lock")
        .on_event("mpris.changed", serde_json::Value::Null);
    let short_label = "Short  ·  Hit";
    rt.update(|_, _| {});
    rt.frame(0.0);
    assert_eq!(count_copies(&rt, short_label), 1);
    rt.frame(2.0);
    assert!(!rt.frame(0.05));
}

#[test]
fn progress_pulsing_uses_native_rune_cycle_and_respects_reduce_motion() {
    struct NodeRuntimeState {
        node: ViewNode,
        ctx: RenderViewCtx,
        look: strata_kit::look::Look,
        sink: Arc<dyn LuauActionSink>,
    }

    fn render_node_state(s: &NodeRuntimeState, _cx: &mut rune::Cx<NodeRuntimeState>) -> rune::El {
        render_view_node(&s.node, "test.prog", &s.ctx, &s.look, &s.sink)
    }

    let look = test_look();
    let sink: Arc<dyn LuauActionSink> = Arc::new(NoopActionSink);

    let make_progress = |pulsing: bool| ViewNode::Progress {
        props: NodeProps::default(),
        fraction: 0.6,
        tick: None,
        pulsing,
        height: Some(8.0),
        color: Some("accent".to_owned()),
        track_color: None,
    };

    // 1. pulsing = true && !reduce_motion -> Rune El::cycle drives oscillating alpha at 30 Hz.
    let mut rt = rune::Runtime::new(
        NodeRuntimeState {
            node: make_progress(true),
            ctx: RenderViewCtx::default(),
            look: look.clone(),
            sink: Arc::clone(&sink),
        },
        render_node_state,
        (240.0, 24.0),
        rune::Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(
        rt.wake_deadline().is_some(),
        "pulsing progress bar must arm Rune's paced Cycle wake_deadline"
    );
    let alpha_t0 = rt.presented("progress-fill").expect("fill at t=0").1;
    rt.frame(1.047); // half period (~2.094 / 2) -> peak alpha 1.0
    let alpha_half = rt
        .presented("progress-fill")
        .expect("fill at half period")
        .1;
    assert!(
        (alpha_t0 - 0.65).abs() < 0.05,
        "expected starting cycle alpha ~0.65, got {alpha_t0}"
    );
    assert!(
        (alpha_half - 1.0).abs() < 0.05,
        "expected mid-cycle alpha ~1.0, got {alpha_half}"
    );

    // 2. reduce_motion = true -> omits Cycle completely (no wake_deadline, steady alpha 1.0).
    let mut rt_rm = rune::Runtime::new(
        NodeRuntimeState {
            node: make_progress(true),
            ctx: RenderViewCtx {
                reduce_motion: true,
                ..RenderViewCtx::default()
            },
            look: look.clone(),
            sink: Arc::clone(&sink),
        },
        render_node_state,
        (240.0, 24.0),
        rune::Env::new(true, 1.0),
    );
    assert!(!rt_rm.frame(0.0));
    assert_eq!(rt_rm.wake_deadline(), None);
    let alpha_rm = rt_rm.presented("progress-fill").expect("fill under rm").1;
    assert!((alpha_rm - 1.0).abs() < 1e-4);

    // 3. pulsing = false -> omits Cycle completely (steady alpha 1.0).
    let mut rt_steady = rune::Runtime::new(
        NodeRuntimeState {
            node: make_progress(false),
            ctx: RenderViewCtx::default(),
            look,
            sink,
        },
        render_node_state,
        (240.0, 24.0),
        rune::Env::new(true, 1.0),
    );
    assert!(!rt_steady.frame(0.0));
    assert_eq!(rt_steady.wake_deadline(), None);
    let alpha_steady = rt_steady.presented("progress-fill").expect("steady fill").1;
    assert!((alpha_steady - 1.0).abs() < 1e-4);
}

#[test]
fn node_style_declarative_loops_and_sequences_lower_to_rune_and_honor_reduce_motion() {
    struct AnimState {
        node: ViewNode,
        ctx: RenderViewCtx,
        look: strata_kit::look::Look,
        sink: Arc<dyn LuauActionSink>,
    }

    fn render_anim_state(s: &AnimState, _cx: &mut rune::Cx<AnimState>) -> rune::El {
        render_view_node(&s.node, "test.anim", &s.ctx, &s.look, &s.sink)
    }

    let look = test_look();
    let sink: Arc<dyn LuauActionSink> = Arc::new(NoopActionSink);

    let run_node = |node: ViewNode, reduce_motion: bool| {
        rune::Runtime::new(
            AnimState {
                node,
                ctx: RenderViewCtx {
                    reduce_motion,
                    ..RenderViewCtx::default()
                },
                look: look.clone(),
                sink: Arc::clone(&sink),
            },
            render_anim_state,
            (200.0, 80.0),
            rune::Env::new(true, 1.0),
        )
    };

    // 1. loop_opacity (paced fps -> Cycle with wake_deadline; reduced motion -> idle)
    let make_loop_opacity = |fps: Option<f32>| ViewNode::Box {
        props: NodeProps {
            style: NodeStyle {
                width: Some(40.0),
                height: Some(20.0),
                bg: Some("accent".to_owned()),
                loop_opacity: Some(LoopOpacitySpec {
                    period: 1.0,
                    low: 0.4,
                    high: 1.0,
                    fps,
                }),
                ..NodeStyle::default()
            },
            events: ActionBinding {
                key: Some("pulse-box".to_owned()),
                ..ActionBinding::default()
            },
        },
        children: vec![],
    };
    let mut rt_op = run_node(make_loop_opacity(Some(20.0)), false);
    rt_op.frame(0.0);
    assert!(rt_op.wake_deadline().is_some());
    let mut rt_op_unpaced = run_node(make_loop_opacity(None), false);
    assert!(rt_op_unpaced.frame(0.0));
    let mut rt_op_rm = run_node(make_loop_opacity(Some(20.0)), true);
    assert!(!rt_op_rm.frame(0.0));
    assert_eq!(rt_op_rm.wake_deadline(), None);

    // 2. loop_rotate (paced fps -> active rotation loop; reduced motion -> idle)
    let rot_node = ViewNode::Box {
        props: NodeProps {
            style: NodeStyle {
                width: Some(24.0),
                height: Some(24.0),
                bg: Some("accent".to_owned()),
                loop_rotate: Some(LoopRotateSpec {
                    period: 1.0,
                    fps: Some(30.0),
                }),
                ..NodeStyle::default()
            },
            events: ActionBinding {
                key: Some("spin-box".to_owned()),
                ..ActionBinding::default()
            },
        },
        children: vec![],
    };
    let mut rt_rot = run_node(rot_node.clone(), false);
    rt_rot.frame(0.0);
    assert!(rt_rot.wake_deadline().is_some());
    let mut rt_rot_rm = run_node(rot_node, true);
    assert!(!rt_rot_rm.frame(0.0));
    assert_eq!(rt_rot_rm.wake_deadline(), None);

    // 3. effect_sequence presets: shake (one-shot release + in-place trigger replay),
    //    jitter (repeating), pop-up (hold + reduced-motion terminal opacity 0.0), none (idle)
    let make_seq =
        |preset: EffectSequencePreset, amp: Option<f32>, trigger: Option<u32>| ViewNode::Box {
            props: NodeProps {
                style: NodeStyle {
                    width: Some(40.0),
                    height: Some(20.0),
                    bg: Some("accent".to_owned()),
                    effect_sequence: Some(EffectSequenceSpec {
                        preset,
                        amplitude: amp,
                        trigger,
                    }),
                    ..NodeStyle::default()
                },
                events: ActionBinding {
                    key: Some("seq-box".to_owned()),
                    ..ActionBinding::default()
                },
            },
            children: vec![],
        };

    // Shake: active during 0.12s, translates away from 0, releases back to idle, AND incrementing
    // `trigger` on the exact same keyed node replays the shake in-place without unmounting!
    let mut rt_shake = run_node(
        make_seq(EffectSequencePreset::Shake, Some(4.5), Some(1)),
        false,
    );
    assert!(rt_shake.frame(0.0));
    let shake_start = rt_shake
        .presented("test.anim:seq-box")
        .expect("shake start")
        .0;
    assert!(shake_start[0].abs() > 1.0, "shake must translate at t=0");
    assert!(!rt_shake.frame(0.20), "one-shot shake must finish by 0.20s");
    let shake_end = rt_shake
        .presented("test.anim:seq-box")
        .expect("shake end")
        .0;
    assert!(
        shake_end[0].abs() < 0.01 && shake_end[1].abs() < 0.01,
        "released shake must return to origin, got {shake_end:?}"
    );
    // Increment trigger 1 -> 2 on the SAME key `test.anim:seq-box` -> replays in-place!
    rt_shake.update(|s, _| {
        s.node = make_seq(EffectSequencePreset::Shake, Some(4.5), Some(2));
    });
    assert!(
        rt_shake.frame(0.0),
        "incrementing trigger on same keyed node must replay finite shake in-place"
    );
    let shake_replay = rt_shake
        .presented("test.anim:seq-box")
        .expect("shake replay")
        .0;
    assert!(
        shake_replay[0].abs() > 1.0 && shake_replay[0].signum() != shake_start[0].signum(),
        "replayed shake must translate in alternating direction (start={shake_start:?}, replay={shake_replay:?})"
    );

    // Jitter: repeating paced sequence stays active; omitted under reduce_motion.
    let mut rt_jitter = run_node(make_seq(EffectSequencePreset::Jitter, None, None), false);
    rt_jitter.frame(0.0);
    assert!(rt_jitter.wake_deadline().is_some());
    let mut rt_jitter_rm = run_node(make_seq(EffectSequencePreset::Jitter, None, None), true);
    assert!(!rt_jitter_rm.frame(0.0));
    assert_eq!(rt_jitter_rm.wake_deadline(), None);

    // Pop-up: rises and fades out to 0.0 and holds invisible pose after 0.50s.
    let mut rt_pop = run_node(make_seq(EffectSequencePreset::PopUp, None, Some(1)), false);
    assert!(rt_pop.frame(0.0));
    let (_, pop_alpha_0) = rt_pop.presented("test.anim:seq-box").expect("pop at t=0");
    assert!((pop_alpha_0 - 1.0).abs() < 0.05);
    assert!(
        !rt_pop.frame(0.60),
        "pop-up one-shot must complete by 0.60s"
    );
    let (_, pop_alpha_end) = rt_pop.presented("test.anim:seq-box").expect("pop at end");
    assert!(
        pop_alpha_end < 0.05,
        "pop-up must hold transparent final pose, got {pop_alpha_end}"
    );

    // Pop-up under reduce_motion = true: lands immediately at terminal opacity 0.0 with zero loops!
    let mut rt_pop_rm = run_node(make_seq(EffectSequencePreset::PopUp, None, Some(1)), true);
    assert!(!rt_pop_rm.frame(0.0));
    assert_eq!(rt_pop_rm.wake_deadline(), None);
    let (_, pop_rm_alpha) = rt_pop_rm
        .presented("test.anim:seq-box")
        .expect("pop under reduce_motion");
    assert!(
        pop_rm_alpha < 0.01,
        "pop-up under reduce_motion must land at terminal opacity 0.0, got {pop_rm_alpha}"
    );

    // None preset -> idle.
    let mut rt_none = run_node(make_seq(EffectSequencePreset::None, None, None), false);
    assert!(!rt_none.frame(0.0));
    assert_eq!(rt_none.wake_deadline(), None);

    // 4. `suppress_loops = true` suppresses continuous ambient loops (loop_opacity, loop_rotate,
    //    repeating jitter) while preserving normal `motion` springs (unlike `reduce_motion`).
    let mut rt_suppressed_loop = rune::Runtime::new(
        AnimState {
            node: make_loop_opacity(Some(20.0)),
            ctx: RenderViewCtx {
                reduce_motion: false,
                suppress_loops: true,
                ..RenderViewCtx::default()
            },
            look: look.clone(),
            sink: Arc::clone(&sink),
        },
        render_anim_state,
        (200.0, 80.0),
        rune::Env::new(true, 1.0),
    );
    assert!(!rt_suppressed_loop.frame(0.0));
    assert_eq!(rt_suppressed_loop.wake_deadline(), None);

    let spring_box = |width: f32, opacity: f32| ViewNode::Row {
        props: NodeProps::default(),
        children: vec![ViewNode::Box {
            props: NodeProps {
                style: NodeStyle {
                    width: Some(width),
                    height: Some(20.0),
                    opacity: Some(opacity),
                    bg: Some("accent".to_owned()),
                    motion: Some(runeshell_luau::SpringSpec::Preset("glide".to_owned())),
                    ..NodeStyle::default()
                },
                events: ActionBinding {
                    key: Some("spring-box".to_owned()),
                    ..ActionBinding::default()
                },
            },
            children: vec![],
        }],
    };
    let mut rt_spring = rune::Runtime::new(
        AnimState {
            node: spring_box(40.0, 0.2),
            ctx: RenderViewCtx {
                reduce_motion: false,
                suppress_loops: true,
                ..RenderViewCtx::default()
            },
            look,
            sink,
        },
        render_anim_state,
        (200.0, 80.0),
        rune::Env::new(true, 1.0),
    );
    rt_spring.frame(0.0);
    rt_spring.update(|s, _| s.node = spring_box(120.0, 1.0));
    assert!(
        rt_spring.frame(0.05),
        "suppress_loops must NOT disable normal motion springs"
    );
    let (spring_rect, spring_alpha) = rt_spring
        .presented("test.anim:spring-box")
        .expect("spring-box mid-flight");
    assert!(
        spring_rect[2] > 40.0 && spring_rect[2] < 120.0 && spring_alpha > 0.2 && spring_alpha < 1.0,
        "motion spring must animate smoothly while suppress_loops is true (w={}, a={})",
        spring_rect[2],
        spring_alpha
    );
}

#[test]
fn luau_panel_and_quick_panel_honor_unified_panel_border_and_hyprland_border() {
    use runeshell_core::SurfaceHost;
    use runeshell_services::{LauncherSettings, ShellTheme, ThemeSource};

    let ext_root = TempDir::new().expect("tempdir");
    write_ext(
        ext_root.path(),
        "borderpanel",
        r#"
id = "test.borderpanel"
name = "Border Panel"
version = "1.0.0"
kinds = ["panel"]
"#,
        r#"
local M = {}
function M.init(_ctx) return {} end
function M.render_panel(_state, panel_ctx)
    return ui.text(string.format("inner=%.0f", panel_ctx.width), { key = "inner_w" })
end
return M
"#,
    );

    let mut mgr = ExtensionManager::with_dirs(
        Arc::new(NoopHostBridge),
        Some(ext_root.path().to_path_buf()),
        None,
    );
    assert!(mgr.discover_and_load().is_empty());
    let panel_surface = LuauPanelSurface::new(
        Arc::new(Mutex::new(mgr)),
        Arc::new(NoopActionSink),
        Arc::new(Mutex::new(PopupCoordinator::new())),
    );
    let empty_dir = ext_root.path().join("no-omarchy");

    let inspect_luau_card = |settings: &LauncherSettings| -> (Option<rune::Color>, String) {
        let mut ctx = make_surface_ctx(ShellConfig::default(), ShellStyleConfig::default());
        ctx.active_popout_owner = Some("test.borderpanel".to_owned());
        ctx.snapshot.theme = ShellTheme::load_from_dir_with_settings(
            &ThemeSource::Bundled {
                id: "catppuccin-mocha".to_owned(),
            },
            &empty_dir,
            settings,
        );
        let elements = layout_elements(panel_surface.compose_panel_el(&ctx), (1920.0, 1080.0));
        let card = elements
            .iter()
            .find(|e| e.key.as_deref() == Some("luau-panel-card-test.borderpanel"))
            .expect("panel card element");
        let inner_txt = elements
            .iter()
            .find(|e| e.key.as_deref() == Some("test.borderpanel:inner_w"))
            .and_then(|e| e.text.clone())
            .expect("inner width text");
        (card.border_color, inner_txt)
    };

    // 1. Unified panel_border = false -> no border and full inner width (380 - 28 = 352).
    let no_border = LauncherSettings {
        panel_border: false,
        hyprland_border: true,
        ..LauncherSettings::default()
    };
    let (col_off, inner_off) = inspect_luau_card(&no_border);
    assert!(
        col_off.is_none(),
        "panel_border=false must render no border, got {col_off:?}"
    );
    assert_eq!(inner_off, "inner=352");

    // 2. Unified panel_border = true, hyprland_border = false -> 1px theme border (inner=350).
    let theme_border = LauncherSettings {
        panel_border: true,
        hyprland_border: false,
        ..LauncherSettings::default()
    };
    let (col_theme, inner_theme) = inspect_luau_card(&theme_border);
    assert!(
        col_theme.is_some(),
        "panel_border=true without hyprland_border must render theme border"
    );
    assert_eq!(inner_theme, "inner=350");

    // 3. Unified panel_border = true, hyprland_border = true -> Hyprland border width (2px fallback, inner=348).
    let hypr_border = LauncherSettings {
        panel_border: true,
        hyprland_border: true,
        ..LauncherSettings::default()
    };
    let (col_hypr, inner_hypr) = inspect_luau_card(&hypr_border);
    assert!(
        col_hypr.is_some(),
        "panel_border=true with hyprland_border=true must render Hyprland border"
    );
    assert_ne!(
        col_hypr, col_theme,
        "Hyprland border color should override muted theme border"
    );
    assert_eq!(inner_hypr, "inner=348");

    // 4. QuickPanel also honors unified panel_border=false vs true.
    let qp = crate::QuickPanel::new();
    let inspect_quick_panel_border = |settings: &LauncherSettings| -> Option<rune::Color> {
        let mut ctx = make_surface_ctx(ShellConfig::default(), ShellStyleConfig::default());
        ctx.snapshot.theme = ShellTheme::load_from_dir_with_settings(
            &ThemeSource::Bundled {
                id: "catppuccin-mocha".to_owned(),
            },
            &empty_dir,
            settings,
        );
        let mut rt = rune::Runtime::new(
            SurfaceHost::new(
                Box::new(qp.clone()),
                ctx,
                runeshell_core::ShellDispatcher::noop(),
            ),
            |host: &SurfaceHost, cx: &mut rune::Cx<SurfaceHost>| host.component.view(&host.ctx, cx),
            (400.0, 700.0),
            rune::Env::default(),
        );
        rt.frame(0.0);
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("quick-panel-root"))
            .expect("quick panel root element")
            .border_color
    };
    assert!(inspect_quick_panel_border(&no_border).is_none());
    let qp_theme = inspect_quick_panel_border(&theme_border);
    let qp_hypr = inspect_quick_panel_border(&hypr_border);
    assert!(qp_theme.is_some());
    assert!(qp_hypr.is_some());
    assert_ne!(qp_hypr, qp_theme);
}

#[test]
fn omarchy_network_wifi_list_renders_strata_expanding_scrollbar_in_gutter() {
    use std::path::PathBuf;

    use runeshell_core::{
        BarSection, FOCUS_PRIME_DURATION, KeyboardPanelSpec, PopoutKind, SurfaceHost,
    };
    use runeshell_luau::{HostBridge, HostResult, ServiceDomain};
    use runeshell_services::{LauncherSettings, ScrollbarHoverWidth, ShellTheme, ThemeSource};

    struct WifiListBridge {
        ap_count: Arc<Mutex<usize>>,
    }

    impl HostBridge for WifiListBridge {
        fn service_call(
            &self,
            _ext_id: &str,
            domain: ServiceDomain,
            method: &str,
            _params: serde_json::Value,
        ) -> HostResult<serde_json::Value> {
            match (domain, method) {
                (ServiceDomain::Network, "status") => {
                    let count = *self.ap_count.lock().expect("lock");
                    let aps: Vec<serde_json::Value> = (0..count)
                        .map(|idx| {
                            serde_json::json!({
                                "ssid": format!("OfficeWifi-{idx:02}"),
                                "bssid": format!("AA:BB:CC:DD:EE:{idx:02X}"),
                                "strength": 90_u8.saturating_sub((idx * 5) as u8),
                                "frequency_mhz": 5180,
                                "band": "5ghz",
                                "secured": true,
                                "active": idx == 0,
                                "known": idx < 3,
                            })
                        })
                        .collect();
                    Ok(serde_json::json!({
                        "available": true,
                        "wireless_enabled": true,
                        "connectivity": "full",
                        "active_kind": "wifi",
                        "active_iface": "wlan0",
                        "ipv4_address": "192.168.1.42",
                        "gateway": "192.168.1.1",
                        "ping_ms": 12.0,
                        "packet_loss_pct": 0.0,
                        "band": "5ghz",
                        "dns": "cloudflare",
                        "devices": [{
                            "iface": "wlan0",
                            "kind": "wifi",
                            "connected": true,
                            "ipv4_address": "192.168.1.42",
                            "gateway": "192.168.1.1",
                        }],
                        "access_points": aps,
                        "stats": {
                            "iface": "wlan0",
                            "rx_bytes": 100_000,
                            "tx_bytes": 50_000,
                            "rx_bytes_per_sec": 12_000.0,
                            "tx_bytes_per_sec": 4_000.0,
                        }
                    }))
                }
                _ => Ok(serde_json::Value::Null),
            }
        }
    }

    let ap_count = Arc::new(Mutex::new(10_usize));
    let ext_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("extensions");
    let mut manager = ExtensionManager::with_dirs(
        Arc::new(WifiListBridge {
            ap_count: Arc::clone(&ap_count),
        }),
        Some(ext_dir),
        None,
    );
    let errs = manager.discover_and_load();
    assert!(errs.is_empty(), "extensions should load cleanly: {errs:?}");
    let extensions = Arc::new(Mutex::new(manager));
    let sink: Arc<dyn LuauActionSink> = Arc::new(NoopActionSink);

    let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
    popups.lock().expect("lock").request_popout(
        PopoutKind::KeyboardPanel(KeyboardPanelSpec {
            owner_id: "omarchy.network".to_owned(),
            namespace: "runeshell-panel-network".to_owned(),
            section: BarSection::Right,
            anchor_rect: LogicalRect {
                x: 1700.0,
                y: 0.0,
                width: 28.0,
                height: 26.0,
            },
            card_size: (440.0, 620.0),
            bar_edge: BarEdge::Top,
            bar_thickness: 26.0,
            gaps_out: 8.0,
            monitor_size: (1920.0, 1080.0),
            monitor_global_id: Some(7),
            focus_prime_duration: FOCUS_PRIME_DURATION,
        }),
        false,
        Instant::now(),
    );

    let empty_dir = tempfile::tempdir().expect("tempdir");
    let mut ctx = make_surface_ctx(ShellConfig::default(), ShellStyleConfig::default());
    ctx.snapshot.geometry.animations_enabled = false;
    ctx.snapshot.theme = ShellTheme::load_from_dir_with_settings(
        &ThemeSource::Bundled {
            id: "catppuccin-mocha".to_owned(),
        },
        empty_dir.path(),
        &LauncherSettings {
            scrollbar_expand_on_hover: true,
            scrollbar_hover_width: ScrollbarHoverWidth::new(10),
            ..LauncherSettings::default()
        },
    );

    let surface = LuauPanelSurface::new(
        Arc::clone(&extensions),
        Arc::clone(&sink),
        Arc::clone(&popups),
    );
    let mut rt = rune::Runtime::new(
        SurfaceHost::new(
            Box::new(surface),
            ctx,
            runeshell_core::ShellDispatcher::noop(),
        ),
        |host: &SurfaceHost, cx: &mut rune::Cx<SurfaceHost>| host.component.view(&host.ctx, cx),
        (1920.0, 1080.0),
        rune::Env::default(),
    );
    rt.frame(0.0);
    rt.frame(0.05);

    let bar_key = "omarchy.network:wifi_list_scroll-scrollbar";
    let find_el = |runtime: &rune::Runtime<SurfaceHost>, key: &str| -> rune::ElementInfo {
        runtime
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing element `{key}`"))
    };

    let bar_el = find_el(&rt, bar_key);
    assert!(
        bar_el.opacity >= 0.99,
        "overflowing Wi-Fi list must show thin Strata scrollbar, got opacity={}",
        bar_el.opacity
    );
    assert!(
        bar_el.rect[3] > 100.0,
        "scrollbar track height should match overflowing viewport, got {:?}",
        bar_el.rect
    );
    assert!(
        (bar_el.rect[2] - 10.0).abs() < 0.5,
        "scrollbar hit band should match configured hover_width=10px, got {:?}",
        bar_el.rect
    );

    // Ensure the resting visible trough sits cleanly in the right gutter without overlapping AP rows / Connect buttons.
    let ap_row_el = find_el(&rt, "omarchy.network:ap:OfficeWifi-01");
    let scroll_el = find_el(&rt, "omarchy.network:wifi_list_scroll");
    let ap_row_right = ap_row_el.rect[0] + ap_row_el.rect[2];
    let scrollbar_right_edge = scroll_el.rect[0] + scroll_el.rect[2] - 2.0;
    let resting_trough_left = scrollbar_right_edge - 4.0;
    assert!(
        ap_row_right <= resting_trough_left + 0.5,
        "AP row / Connect button (right={ap_row_right:.2}) must not overlap resting scrollbar (left={resting_trough_left:.2})"
    );

    // Hovering the scrollbar expands its visible trough from 4px to configured hover_width (10px).
    let bar_center = [
        bar_el.rect[0] + bar_el.rect[2] * 0.5,
        bar_el.rect[1] + bar_el.rect[3] * 0.5,
    ];
    let trough_before = find_el(&rt, "trough").rect;
    assert!(
        (trough_before[2] - 4.0).abs() < 0.5,
        "resting trough width should be 4px, got {:?}",
        trough_before
    );
    rt.pointer_move(bar_center[0], bar_center[1]);
    rt.frame(0.1);
    let trough_hovered = find_el(&rt, "trough").rect;
    assert!(
        (trough_hovered[2] - 10.0).abs() < 0.5,
        "hovered trough width should expand to configured 10px, got {:?}",
        trough_hovered
    );

    // Shrink Wi-Fi list to 2 networks (fits inside max_height=260) -> scrollbar hides cleanly.
    *ap_count.lock().expect("lock") = 2;
    let _ = extensions
        .lock()
        .expect("lock")
        .on_event("network.changed", serde_json::Value::Null);
    rt.pointer_move(0.0, 0.0);
    rt.frame(0.2);
    rt.frame(0.25);
    let bar_hidden = find_el(&rt, bar_key);
    assert!(
        bar_hidden.opacity < 0.01,
        "non-overflowing Wi-Fi list must hide scrollbar, got opacity={}",
        bar_hidden.opacity
    );
}

/// Encodes a minimal valid uncompressed RGB/RGBA8 PNG in pure Rust so tests can generate
/// arbitrary-resolution synthetic wallpapers without adding image-encoding dev dependencies.
fn encode_synthetic_png(width: u32, height: u32, rgba: [u8; 4]) -> Vec<u8> {
    fn crc32(data: &[u8]) -> u32 {
        let mut crc: u32 = 0xffff_ffff;
        for &b in data {
            crc ^= u32::from(b);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xedb8_8320 & mask);
            }
        }
        !crc
    }
    fn adler32(data: &[u8]) -> u32 {
        const MOD: u32 = 65521;
        let (mut a, mut b) = (1u32, 0u32);
        for &byte in data {
            a = (a + u32::from(byte)) % MOD;
            b = (b + a) % MOD;
        }
        (b << 16) | a
    }
    fn push_chunk(out: &mut Vec<u8>, kind: &[u8; 4], payload: &[u8]) {
        out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(payload);
        let mut crc_buf = Vec::with_capacity(4 + payload.len());
        crc_buf.extend_from_slice(kind);
        crc_buf.extend_from_slice(payload);
        out.extend_from_slice(&crc32(&crc_buf).to_be_bytes());
    }

    let mut out = Vec::new();
    out.extend_from_slice(b"\x89PNG\r\n\x1a\n");

    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.push(8); // bit depth
    ihdr.push(6); // RGBA
    ihdr.push(0); // compression
    ihdr.push(0); // filter
    ihdr.push(0); // interlace
    push_chunk(&mut out, b"IHDR", &ihdr);

    let row_bytes = 1 + (width as usize) * 4;
    let mut row = Vec::with_capacity(row_bytes);
    row.push(0); // filter type 0
    for _ in 0..width {
        row.extend_from_slice(&rgba);
    }
    let mut raw = Vec::with_capacity(row_bytes * (height as usize));
    for _ in 0..height {
        raw.extend_from_slice(&row);
    }

    // Wrap raw scanlines in uncompressed stored DEFLATE blocks inside a zlib stream.
    let mut zlib = Vec::with_capacity(raw.len() + (raw.len() / 65535 + 1) * 5 + 6);
    zlib.push(0x78);
    zlib.push(0x01);
    let mut offset = 0usize;
    while offset < raw.len() {
        let len = (raw.len() - offset).min(65535);
        let is_final = offset + len >= raw.len();
        zlib.push(if is_final { 0x01 } else { 0x00 });
        zlib.extend_from_slice(&(len as u16).to_le_bytes());
        zlib.extend_from_slice(&(!(len as u16)).to_le_bytes());
        zlib.extend_from_slice(&raw[offset..offset + len]);
        offset += len;
    }
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());
    push_chunk(&mut out, b"IDAT", &zlib);
    push_chunk(&mut out, b"IEND", &[]);
    out
}

#[test]
fn motion_transform_visual_and_surface_effects_lowerings_verify_in_headless_rune() {
    use runeshell_luau::{
        BoxShadowSpec, LinearGradientSpec, LinearGradientStop, SpringSpec, SurfaceEffectsRole,
        TransitionSpec,
    };
    use runeshell_services::{HyprlandBorder, LauncherSettings, SurfaceEffects};

    let look = test_look();
    let sink: Arc<dyn LuauActionSink> = Arc::new(NoopActionSink);

    // 1. `resolve_spring_spec` maps presets, custom specs, and collapses to `Spring::NONE` under reduce_motion.
    assert_eq!(
        crate::resolve_spring_spec(&SpringSpec::Preset("snap".to_owned()), false),
        rune::Spring::new(0.25, 0.0)
    );
    assert_eq!(
        crate::resolve_spring_spec(
            &SpringSpec::Custom {
                duration: 0.34,
                bounce: 0.10,
            },
            false
        ),
        rune::Spring::new(0.34, 0.10)
    );
    assert_eq!(
        crate::resolve_spring_spec(
            &SpringSpec::Custom {
                duration: 0.34,
                bounce: 0.10,
            },
            true
        ),
        rune::Spring::NONE
    );
    assert_eq!(
        crate::resolve_spring_spec(&SpringSpec::Preset("morph".to_owned()), true),
        rune::Spring::NONE
    );

    // 2. Full motion/transform/visual node renders cleanly in headless Rune and reflects offsets/bounds.
    let motion_card = ViewNode::Box {
        props: NodeProps {
            style: NodeStyle {
                width: Some(320.0),
                height: Some(200.0),
                x: Some(40.0),
                y: Some(20.0),
                translate_x: Some(50.0),
                translate_y: Some(-10.0),
                scale: Some(0.84),
                rotate_deg: Some(4.0),
                origin: Some([0.5, 0.5]),
                press_scale: Some(0.97),
                z_index: Some(100),
                raise: true,
                cache: true,
                motion: Some(SpringSpec::Custom {
                    duration: 0.34,
                    bounce: 0.10,
                }),
                transition: Some(TransitionSpec {
                    opacity: Some(0.0),
                    scale: Some(0.92),
                    offset_x: Some(0.0),
                    offset_y: Some(12.0),
                    blur: Some(1.5),
                    enter_spring: Some(SpringSpec::Preset("glide".to_owned())),
                    exit_spring: Some(SpringSpec::Preset("snap".to_owned())),
                    enter_in_instant: true,
                }),
                matched_id: Some("hero-dot".to_owned()),
                matched_in_place: true,
                enter_delay: Some(0.04),
                clip_fade: Some([48.0, 0.0, 48.0, 0.0]),
                backdrop_blur: Some(8.0),
                gradient: Some(LinearGradientSpec {
                    angle_deg: 180.0,
                    stops: vec![
                        LinearGradientStop {
                            pos: 0.0,
                            color: "#00000000".to_owned(),
                        },
                        LinearGradientStop {
                            pos: 1.0,
                            color: "#000000aa".to_owned(),
                        },
                    ],
                }),
                shadow: Some(vec![BoxShadowSpec {
                    x: 0.0,
                    y: 8.0,
                    blur: 24.0,
                    spread: 0.0,
                    color: "#00000066".to_owned(),
                    inset: false,
                }]),
                hover_bg: Some("#ffffff18".to_owned()),
                hover_border: Some("accent".to_owned()),
                radius: Some(12.0),
                clip: true,
                bg: Some("popup.bg".to_owned()),
                ..NodeStyle::default()
            },
            events: ActionBinding {
                key: Some("motion-card".to_owned()),
                ..ActionBinding::default()
            },
        },
        children: vec![ViewNode::Text {
            props: NodeProps::default(),
            text: "Everforest".to_owned(),
            align: TextAlign::Left,
        }],
    };

    for reduce_motion in [false, true] {
        let ctx = RenderViewCtx {
            reduce_motion,
            ..RenderViewCtx::default()
        };
        let lowered = render_view_node(&motion_card, "omarchy.theme-picker", &ctx, &look, &sink);
        let elements = layout_elements(
            rune::col().size(640.0, 400.0).child(lowered),
            (640.0, 400.0),
        );
        let card_info = elements
            .iter()
            .find(|e| e.key.as_deref() == Some("omarchy.theme-picker:motion-card"))
            .expect("motion-card element");
        assert!(
            (card_info.target[0] - 40.0).abs() < 1.0
                && (card_info.target[1] - 20.0).abs() < 1.0
                && (card_info.target[2] - 320.0).abs() < 1.0
                && (card_info.target[3] - 200.0).abs() < 1.0,
            "motion-card layout target should match absolute (40, 20, 320, 200) (reduce_motion={reduce_motion}), got {:?}",
            card_info.target
        );
        // With offset=(50,-10), scale=0.84, rotate=4deg: transformed bounding box shifts and scales.
        assert!(
            card_info.rect[0] > 80.0 && (card_info.rect[2] - 279.88).abs() < 2.0,
            "motion-card transformed rect should reflect offset/scale/rotate, got {:?}",
            card_info.rect
        );
        assert!(
            (card_info.scale - 0.84).abs() < 0.02,
            "motion-card scale should be 0.84, got {}",
            card_info.scale
        );
        assert!(
            (card_info.backdrop_blur - 8.0).abs() < 0.1,
            "motion-card backdrop_blur should be 8.0, got {}",
            card_info.backdrop_blur
        );
        assert!(
            card_info.raised,
            "raise=true must set raised on ElementInfo"
        );
        assert!(
            card_info.clips,
            "clip+clip_fade must set clips on ElementInfo"
        );
    }

    // 3. `surface_effects = Card` respects `panel_border = false`, solid border, gradient square,
    //    and gradient rounded Hyprland borders.
    let card_with_effects = ViewNode::Box {
        props: NodeProps {
            style: NodeStyle {
                width: Some(560.0),
                height: Some(380.0),
                radius: Some(12.0),
                bg: Some("popup.bg".to_owned()),
                surface_effects: Some(SurfaceEffectsRole::Card),
                ..NodeStyle::default()
            },
            events: ActionBinding {
                key: Some("hero".to_owned()),
                ..ActionBinding::default()
            },
        },
        children: Vec::new(),
    };

    let gradient_border = HyprlandBorder::parse_gradient("#3ee0e8 #f2751a 45deg", 3.0)
        .expect("parse gradient border");
    let solid_border = HyprlandBorder::parse_gradient("#88c0d0", 2.0).expect("parse solid border");

    // 3a. `panel_border = false` => ZERO border and NO hyprland border overlay.
    let mut fx_off = SurfaceEffects::from_settings(
        &LauncherSettings::default(),
        look.glow.color,
        look.glow.opacity,
        false,
    );
    fx_off.panel_border = false;
    let ctx_borderless = RenderViewCtx::default()
        .with_surface_effects(fx_off)
        .with_hyprland_border(Some(gradient_border.clone()));
    let borderless_els = layout_elements(
        rune::col().size(640.0, 440.0).child(render_view_node(
            &card_with_effects,
            "picker",
            &ctx_borderless,
            &look,
            &sink,
        )),
        (640.0, 440.0),
    );
    let hero_borderless = borderless_els
        .iter()
        .find(|e| e.key.as_deref() == Some("picker:hero"))
        .expect("picker:hero");
    assert!(
        hero_borderless.border_color.is_none(),
        "panel_border=false must apply zero border"
    );
    assert!(
        borderless_els
            .iter()
            .all(|e| e.key.as_deref() != Some("picker:hero-hypr-border")),
        "panel_border=false must not emit hyprland border overlay"
    );

    // 3b. `panel_border = true` + solid border => solid `.border(...)` without gradient strips.
    let mut fx_solid = SurfaceEffects::from_settings(
        &LauncherSettings::default(),
        look.glow.color,
        look.glow.opacity,
        false,
    );
    fx_solid.panel_border = true;
    fx_solid =
        fx_solid.with_panel_border(Some(solid_border.solid_color()), Some(solid_border.width));
    let ctx_solid = RenderViewCtx::default()
        .with_surface_effects(fx_solid)
        .with_hyprland_border(Some(solid_border));
    let solid_els = layout_elements(
        rune::col().size(640.0, 440.0).child(render_view_node(
            &card_with_effects,
            "picker",
            &ctx_solid,
            &look,
            &sink,
        )),
        (640.0, 440.0),
    );
    let hero_solid = solid_els
        .iter()
        .find(|e| e.key.as_deref() == Some("picker:hero"))
        .expect("picker:hero solid");
    assert!(
        hero_solid.border_color.is_some(),
        "solid panel_border=true must apply border color"
    );
    assert!(
        solid_els
            .iter()
            .all(|e| e.key.as_deref() != Some("picker:hero-hypr-border-top")),
        "solid border must not emit gradient edge strips"
    );

    // 3c. `panel_border = true` + gradient border + `corner_radius = 0.0` => square 4-strip overlay.
    let mut fx_grad = SurfaceEffects::from_settings(
        &LauncherSettings::default(),
        look.glow.color,
        look.glow.opacity,
        false,
    );
    fx_grad.panel_border = true;
    let mut ctx_grad_sq = RenderViewCtx::default()
        .with_surface_effects(fx_grad)
        .with_hyprland_border(Some(gradient_border.clone()));
    ctx_grad_sq.corner_radius = 0.0;
    let grad_sq_els = layout_elements(
        rune::col().size(640.0, 440.0).child(render_view_node(
            &card_with_effects,
            "picker",
            &ctx_grad_sq,
            &look,
            &sink,
        )),
        (640.0, 440.0),
    );
    for suffix in ["", "-top", "-bottom", "-left", "-right"] {
        let expected_key = format!("picker:hero-hypr-border{suffix}");
        assert!(
            grad_sq_els
                .iter()
                .any(|e| e.key.as_deref() == Some(expected_key.as_str())),
            "square gradient border must emit `{expected_key}`"
        );
    }

    // 3d. `panel_border = true` + gradient border + `corner_radius = 12.0` => rounded Shape overlay.
    let mut ctx_grad_round = RenderViewCtx::default()
        .with_surface_effects(fx_grad)
        .with_hyprland_border(Some(gradient_border));
    ctx_grad_round.corner_radius = 12.0;
    let grad_round_els = layout_elements(
        rune::col().size(640.0, 440.0).child(render_view_node(
            &card_with_effects,
            "picker",
            &ctx_grad_round,
            &look,
            &sink,
        )),
        (640.0, 440.0),
    );
    assert!(
        grad_round_els
            .iter()
            .any(|e| e.key.as_deref() == Some("picker:hero-hypr-border")),
        "rounded gradient border must emit overlay container"
    );
    assert!(
        grad_round_els
            .iter()
            .all(|e| e.key.as_deref() != Some("picker:hero-hypr-border-top")),
        "rounded gradient border must use rounded Shape instead of square edge strips"
    );
}

#[test]
fn scaled_image_pool_downscales_large_png_and_honors_lru_caps() {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use runeshell_luau::ImageAnchor;

    use crate::luau_renderer::{
        DEFAULT_SCALED_IMAGE_LRU_CAP, MAX_SCALED_DECODE_PX, ScaledImagePool, ScaledImageStatus,
        create_image_cache,
    };

    let tmp = TempDir::new().expect("tempdir");

    // 1. Synthetic 1280x720 PNG requested at decode_max_pt = 320.0 @ 1.0x -> downscales to 320x180!
    let large_path = tmp.path().join("wallpaper-hd.png");
    fs::write(
        &large_path,
        encode_synthetic_png(1280, 720, [0x44, 0x88, 0xcc, 0xff]),
    )
    .expect("write 1280x720 png");

    let (wake_tx, wake_rx) = mpsc::channel::<()>();
    let cache = create_image_cache(move || {
        let _ = wake_tx.send(());
    });
    let pool = Arc::new(ScaledImagePool::new());
    assert_eq!(pool.capacity(), DEFAULT_SCALED_IMAGE_LRU_CAP);
    assert_eq!(DEFAULT_SCALED_IMAGE_LRU_CAP, 16);
    assert_eq!(MAX_SCALED_DECODE_PX, 960);

    assert!(matches!(
        pool.request(&cache, &large_path, 320.0, 1.0),
        ScaledImageStatus::Pending
    ));
    wake_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("scaled decode must wake image cache");

    let img = match pool.request(&cache, &large_path, 320.0, 1.0) {
        ScaledImageStatus::Ready(img) => img,
        ScaledImageStatus::Pending => panic!("expected Ready after wake"),
        ScaledImageStatus::Failed => panic!("unexpected Failed for valid synthetic PNG"),
    };
    let decoded_size = img.wait().expect("decoded image dimensions");
    assert_eq!(
        decoded_size,
        [320, 180],
        "1280x720 PNG must be downscaled to 320x180 (never decoded full-res)"
    );

    // 2. Loading 24 distinct PNG files through the default pool must enforce strict 16-entry LRU cap,
    //    while an explicit `with_capacity(24)` pool honors its custom cap.
    let mut paths = Vec::with_capacity(30);
    for idx in 0..30u8 {
        let p = tmp.path().join(format!("wp-{idx:02}.png"));
        fs::write(
            &p,
            encode_synthetic_png(64, 36, [idx.wrapping_mul(7), 0x40, 0x90, 0xff]),
        )
        .expect("write small png");
        paths.push(p);
    }

    let deadline = Instant::now() + Duration::from_secs(5);
    for p in &paths[..24] {
        let _ = pool.request(&cache, p, 64.0, 1.0);
    }
    while Instant::now() < deadline {
        if pool.len() == DEFAULT_SCALED_IMAGE_LRU_CAP {
            // Wait briefly for remaining queued items to finish draining.
            if wake_rx.recv_timeout(Duration::from_millis(80)).is_err() {
                break;
            }
        } else {
            let _ = wake_rx.recv_timeout(Duration::from_millis(50));
        }
    }
    assert!(
        pool.len() <= DEFAULT_SCALED_IMAGE_LRU_CAP,
        "LRU cap exceeded: len={}",
        pool.len()
    );
    assert_eq!(
        pool.len(),
        DEFAULT_SCALED_IMAGE_LRU_CAP,
        "default pool should hold exactly 16 retained handles after 24 distinct images"
    );

    let custom_pool = Arc::new(ScaledImagePool::with_capacity(24));
    assert_eq!(custom_pool.capacity(), 24);
    let custom_deadline = Instant::now() + Duration::from_secs(5);
    for p in &paths {
        let _ = custom_pool.request(&cache, p, 64.0, 1.0);
    }
    while Instant::now() < custom_deadline {
        if custom_pool.len() == 24 {
            if wake_rx.recv_timeout(Duration::from_millis(80)).is_err() {
                break;
            }
        } else {
            let _ = wake_rx.recv_timeout(Duration::from_millis(50));
        }
    }
    assert_eq!(
        custom_pool.len(),
        24,
        "explicit with_capacity(24) pool should hold exactly 24 retained handles after 30 distinct images"
    );

    // 3. `ViewNode::Image` with `placeholder_bg` + `ImageFit::Cover` + `ImageAnchor::TopLeft`
    //    renders clean placeholder fill (zero error border, zero icon child) when missing.
    let look = test_look();
    let sink: Arc<dyn LuauActionSink> = Arc::new(NoopActionSink);
    let ctx = RenderViewCtx::default()
        .with_image_cache(Arc::clone(&cache))
        .with_scaled_image_pool(Arc::clone(&pool));
    let missing_cover = ViewNode::Image {
        props: NodeProps {
            style: NodeStyle {
                radius: Some(10.0),
                ..NodeStyle::default()
            },
            events: ActionBinding {
                key: Some("cover-missing".to_owned()),
                ..ActionBinding::default()
            },
        },
        source: tmp
            .path()
            .join("nonexistent-bg.png")
            .to_string_lossy()
            .into_owned(),
        width: Some(560.0),
        height: Some(315.0),
        symbolic_tint: false,
        fit: ImageFit::Cover,
        decode_width: Some(560.0),
        decode_height: Some(315.0),
        placeholder_bg: Some("#112233".to_owned()),
        anchor: Some(ImageAnchor::TopLeft),
    };
    let lowered = render_view_node(
        &missing_cover,
        "omarchy.background-picker",
        &ctx,
        &look,
        &sink,
    );
    let els = layout_elements(
        rune::col().size(640.0, 400.0).child(lowered),
        (640.0, 400.0),
    );
    let (idx, info) = els
        .iter()
        .enumerate()
        .find(|(_, e)| e.key.as_deref() == Some("omarchy.background-picker:cover-missing"))
        .expect("cover-missing element");
    let children = els.iter().filter(|e| e.parent == Some(idx)).count();
    assert!(
        info.border_color.is_none() && children == 0,
        "image with placeholder_bg must render clean fill without bordered error box (border={:?}, children={children})",
        info.border_color
    );
}

#[test]
fn luau_modal_surface_renders_scrim_handles_click_outside_escape_and_placements() {
    use runeshell_core::{
        ActiveModal, ActiveModalState, ShellAction, ShellDispatcher, SurfaceHost,
    };
    use runeshell_luau::{
        ExtensionManager, ManifestSource, ModalChrome, ModalPlacement, ModalSpec,
    };

    use crate::{LUAU_MODAL_ID, LuauModalSurface};

    let tmp = TempDir::new().expect("tempdir");
    let ext_dir = tmp.path().join("test.modal");
    fs::create_dir_all(&ext_dir).expect("mkdir ext");
    fs::write(
        ext_dir.join("manifest.toml"),
        r#"
id = "test.modal"
name = "Test Modal"
version = "1.0.0"
kinds = ["modal"]
capabilities = ["ui"]

[modal]
placement = "center"
width = 480
height = 280
backdrop_dim = true
dismiss_on_outside_click = true
dismiss_on_escape = true
chrome = "card"
commands = ["picker.test"]
"#,
    )
    .expect("write manifest");
    fs::write(
        ext_dir.join("init.luau"),
        r#"
local M = {}

function M.init(_ctx)
    return {
        keys = {},
        closed_reason = nil,
        consume_escape = false,
        clicks = 0,
    }
end

function M.on_close(state, reason)
    state.closed_reason = reason
end

function M.on_key(state, ev)
    table.insert(state.keys, {
        key = ev.key,
        text = ev.text,
        shift = ev.shift,
        ctrl = ev.ctrl,
        super_key = ev.super,
        repeat_flag = ev["repeat"],
    })
    if ev.key == "Escape" then
        return state.consume_escape
    end
    if ev.key == "Right" or ev.text == "a" then
        return true
    end
    return false
end

function M.on_action(state, action_id, _payload)
    if action_id == "card_click" then
        state.clicks = state.clicks + 1
    end
end

function M.render_modal(state, modal_ctx)
    return ui.col({
        key = "modal-body",
        style = { width = 440, height = 220, gap = 8 },
        children = {
            ui.text({
                key = "modal-title",
                text = "Modal gen=" .. tostring(modal_ctx.open_generation) .. " clicks=" .. tostring(state.clicks),
            }),
            ui.button({
                key = "inner-btn",
                label = "Apply",
                on_press = { handler = "card_click" },
            }),
        },
    })
end

function M.on_ipc(state, action, _args)
    if action == "status" then
        return {
            closed_reason = state.closed_reason,
            key_count = #state.keys,
            last_key = state.keys[#state.keys],
            clicks = state.clicks,
        }
    elseif action == "consume_escape" then
        state.consume_escape = true
        return { ok = true }
    elseif action == "release_escape" then
        state.consume_escape = false
        return { ok = true }
    end
    return nil
end

return M
"#,
    )
    .expect("write init.luau");

    let host_bridge: Arc<dyn runeshell_luau::HostBridge> = Arc::new(runeshell_luau::NoopHostBridge);
    let mut mgr = ExtensionManager::new(host_bridge);
    mgr.load_extension_dir(&ext_dir, ManifestSource::Bundled)
        .expect("load test modal");
    let spec = mgr.modal_spec("test.modal").expect("modal spec");
    let extensions = Arc::new(Mutex::new(mgr));
    let sink: Arc<dyn LuauActionSink> = Arc::new(ExtensionActionSink::new(Arc::clone(&extensions)));
    let active_modal: ActiveModalState = Arc::new(Mutex::new(Some(ActiveModal {
        ext_id: "test.modal".to_owned(),
        spec: spec.clone(),
        open_generation: 3,
        args: serde_json::json!({ "filter": "nord" }),
        monitor_name: Some("DP-1".to_owned()),
        monitor_global_id: Some(1),
    })));

    let modal_surface = LuauModalSurface::new(
        Arc::clone(&extensions),
        Arc::clone(&sink),
        Arc::clone(&active_modal),
    );
    let surface_spec = modal_surface.spec();
    assert_eq!(surface_spec.id, LUAU_MODAL_ID);
    assert_eq!(surface_spec.placement, SurfacePlacement::FullScreen);
    assert_eq!(surface_spec.level, rune::OverlayLevel::AboveStatus);
    assert_eq!(surface_spec.keys, rune::KeyPolicy::Exclusive);
    assert_eq!(surface_spec.input, rune::OverlayInput::All);
    assert!(!surface_spec.visible_on_start);
    assert!(!surface_spec.fit_height);

    // 1. Mount inside headless Rune Runtime and verify scrim alpha (`menu_backdrop_dim = 60`),
    //    centered placement, inner click vs outside-click dismiss.
    let mut sctx = make_surface_ctx(ShellConfig::default(), ShellStyleConfig::default());
    sctx.monitor_size = (1200.0, 800.0);
    sctx.snapshot.theme.menu_backdrop_dim = 60;

    let dispatched: Arc<Mutex<Vec<ShellAction>>> = Arc::new(Mutex::new(Vec::new()));
    let dispatched_cb = Arc::clone(&dispatched);
    let dispatcher = ShellDispatcher::new(move |action| {
        dispatched_cb
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(action);
    });

    let host_state = SurfaceHost::new(Box::new(modal_surface), sctx.clone(), dispatcher.clone());
    let mut rt = rune::Runtime::new(
        host_state,
        |h: &SurfaceHost, cx| h.component.view(&h.ctx, cx),
        (1200.0, 800.0),
        rune::Env::new(false, 1.0),
    );
    rt.frame(1.0 / 60.0);

    let scrim_info = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("luau-modal-scrim-test.modal"))
        .expect("scrim element");
    let scrim_fill = scrim_info.fill;
    assert!(
        (scrim_fill.a - 0.60).abs() < 0.02,
        "scrim alpha must track menu_backdrop_dim=60 -> 0.60, got {}",
        scrim_fill.a
    );

    let card_info = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("luau-modal-card-test.modal"))
        .expect("centered modal card");
    // Center of 1200x800 with 480x280 card -> x ≈ 360, y ≈ 260.
    assert!(
        (card_info.rect[0] - 360.0).abs() < 4.0 && (card_info.rect[1] - 260.0).abs() < 4.0,
        "Center placement must center card at (360, 260), got {:?}",
        card_info.rect
    );

    // Click a non-interactive area inside the modal card (bottom-right padding corner, away from
    // `inner-btn`) -> must NOT dismiss modal and must NOT trigger button click.
    let card_blank_x = card_info.rect[0] + card_info.rect[2] - 10.0;
    let card_blank_y = card_info.rect[1] + card_info.rect[3] - 10.0;
    rt.pointer_down(card_blank_x, card_blank_y);
    rt.pointer_up(card_blank_x, card_blank_y);
    rt.frame(1.0 / 60.0);
    assert!(
        active_modal.lock().expect("lock").is_some(),
        "clicking non-interactive area inside modal card must not dismiss modal"
    );
    assert!(dispatched.lock().expect("lock").is_empty());

    // Click inside button -> runs `card_click`, does NOT dismiss modal!
    let btn_info = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("test.modal:inner-btn"))
        .expect("inner button");
    let bx = btn_info.rect[0] + btn_info.rect[2] * 0.5;
    let by = btn_info.rect[1] + btn_info.rect[3] * 0.5;
    rt.pointer_down(bx, by);
    rt.pointer_up(bx, by);
    rt.frame(1.0 / 60.0);
    assert!(
        active_modal.lock().expect("lock").is_some(),
        "clicking inner button must not dismiss modal"
    );
    assert!(dispatched.lock().expect("lock").is_empty());

    // Click outside on scrim (top-left corner) -> calls on_close("outside-click") + dispatches CloseModal.
    rt.pointer_down(12.0, 12.0);
    rt.pointer_up(12.0, 12.0);
    rt.frame(1.0 / 60.0);
    assert!(
        active_modal.lock().expect("lock").is_none(),
        "clicking scrim outside content must clear active_modal"
    );
    let actions = dispatched.lock().expect("lock").clone();
    assert_eq!(
        actions,
        vec![ShellAction::CloseModal {
            modal_id: Some("test.modal".to_owned()),
            reason: Some("outside-click".to_owned()),
        }]
    );
    let status = extensions
        .lock()
        .expect("lock")
        .on_ipc("test.modal", "status", vec![])
        .expect("ipc status");
    assert_eq!(status["closed_reason"], "outside-click");
    assert_eq!(status["clicks"], 1);

    // 2. Test `on_key` routing: printable text + consumed Escape vs unconsumed Escape dismiss.
    *active_modal.lock().expect("lock") = Some(ActiveModal {
        ext_id: "test.modal".to_owned(),
        spec: ModalSpec {
            placement: ModalPlacement::Fullscreen,
            chrome: ModalChrome::Frameless,
            backdrop_dim: false,
            ..spec.clone()
        },
        open_generation: 4,
        args: serde_json::Value::Null,
        monitor_name: Some("DP-1".to_owned()),
        monitor_global_id: Some(1),
    });
    dispatched.lock().expect("lock").clear();

    // Verify Fullscreen placement + backdrop_dim=false scrim alpha=0.0 (after settling color spring).
    rt.update(|_, tx| tx.settle());
    rt.frame(1.0 / 60.0);
    let fs_scrim = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("luau-modal-scrim-test.modal"))
        .expect("fullscreen scrim");
    assert!(
        fs_scrim.fill.a < 0.01,
        "backdrop_dim=false must produce 0.0 scrim alpha, got {}",
        fs_scrim.fill.a
    );
    let fs_content = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("luau-modal-content-test.modal"))
        .expect("fullscreen content");
    assert!(
        (fs_content.rect[2] - 1200.0).abs() < 1.0 && (fs_content.rect[3] - 800.0).abs() < 1.0,
        "Fullscreen placement must fill 1200x800, got {:?}",
        fs_content.rect
    );

    let mut key_surface = LuauModalSurface::new(
        Arc::clone(&extensions),
        Arc::clone(&sink),
        Arc::clone(&active_modal),
    );

    // Printable character 'a' with text field consumed by extension.
    let key_a = rune::KeyEvent {
        key: rune::Key::Text("a".to_owned()),
        mods: rune::Mods::default(),
    };
    assert!(key_surface.handle_key_event(&key_a, &dispatcher));
    let st_a = extensions
        .lock()
        .expect("lock")
        .on_ipc("test.modal", "status", vec![])
        .expect("status");
    assert_eq!(st_a["last_key"]["text"], "a");

    // When extension consumes Escape (`true`), modal stays open and does not dispatch CloseModal.
    let _ = extensions
        .lock()
        .expect("lock")
        .on_ipc("test.modal", "consume_escape", vec![]);
    let key_esc = rune::KeyEvent {
        key: rune::Key::Escape,
        mods: rune::Mods::default(),
    };
    assert!(key_surface.handle_key_event(&key_esc, &dispatcher));
    assert!(active_modal.lock().expect("lock").is_some());
    assert!(dispatched.lock().expect("lock").is_empty());

    // When extension returns false for Escape and `dismiss_on_escape = true`, closes with "escape".
    let _ = extensions
        .lock()
        .expect("lock")
        .on_ipc("test.modal", "release_escape", vec![]);
    assert!(key_surface.handle_key_event(&key_esc, &dispatcher));
    assert!(active_modal.lock().expect("lock").is_none());
    assert_eq!(
        *dispatched.lock().expect("lock"),
        vec![ShellAction::CloseModal {
            modal_id: Some("test.modal".to_owned()),
            reason: Some("escape".to_owned()),
        }]
    );
    let st_esc = extensions
        .lock()
        .expect("lock")
        .on_ipc("test.modal", "status", vec![])
        .expect("status");
    assert_eq!(st_esc["closed_reason"], "escape");

    // 3. Verify key repeat forwarding (`repeat = true`) through `handle_key_event_with_repeat`.
    *active_modal.lock().expect("lock") = Some(ActiveModal {
        ext_id: "test.modal".to_owned(),
        spec: spec.clone(),
        open_generation: 5,
        args: serde_json::Value::Null,
        monitor_name: Some("DP-1".to_owned()),
        monitor_global_id: Some(1),
    });
    let key_right = rune::KeyEvent {
        key: rune::Key::Right,
        mods: rune::Mods::default(),
    };
    assert_eq!(
        crate::key_event_to_json(&key_right)["repeat"],
        serde_json::json!(false)
    );
    assert_eq!(
        crate::key_event_to_json_with_repeat(&key_right, true)["repeat"],
        serde_json::json!(true)
    );
    assert!(key_surface.handle_key_event_with_repeat(&key_right, true, &dispatcher));
    let st_rep = extensions
        .lock()
        .expect("lock")
        .on_ipc("test.modal", "status", vec![])
        .expect("status");
    assert_eq!(st_rep["last_key"]["key"], "Right");
    assert_eq!(st_rep["last_key"]["repeat_flag"], true);

    // 4. Verify `BottomDock` and `TopDock` placements.
    *active_modal.lock().expect("lock") = Some(ActiveModal {
        ext_id: "test.modal".to_owned(),
        spec: ModalSpec {
            placement: ModalPlacement::BottomDock,
            width: Some(480.0),
            height: Some(220.0),
            chrome: ModalChrome::Card,
            ..spec.clone()
        },
        open_generation: 6,
        args: serde_json::Value::Null,
        monitor_name: Some("DP-1".to_owned()),
        monitor_global_id: Some(1),
    });
    rt.update(|_, tx| tx.settle());
    rt.frame(1.0 / 60.0);
    let bottom_card = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("luau-modal-card-test.modal"))
        .expect("bottom dock card");
    assert!(
        (bottom_card.rect[0] - 360.0).abs() < 4.0
            && ((bottom_card.rect[1] + bottom_card.rect[3]) - (800.0 - 24.0)).abs() < 4.0,
        "BottomDock must center horizontally and dock 24px above bottom edge, got {:?}",
        bottom_card.rect
    );

    *active_modal.lock().expect("lock") = Some(ActiveModal {
        ext_id: "test.modal".to_owned(),
        spec: ModalSpec {
            placement: ModalPlacement::TopDock,
            width: Some(480.0),
            height: Some(220.0),
            chrome: ModalChrome::Card,
            ..spec.clone()
        },
        open_generation: 7,
        args: serde_json::Value::Null,
        monitor_name: Some("DP-1".to_owned()),
        monitor_global_id: Some(1),
    });
    rt.update(|_, tx| tx.settle());
    rt.frame(1.0 / 60.0);
    let top_card = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("luau-modal-card-test.modal"))
        .expect("top dock card");
    assert!(
        (top_card.rect[0] - 360.0).abs() < 4.0 && (top_card.rect[1] - 24.0).abs() < 4.0,
        "TopDock must center horizontally and dock 24px below top edge, got {:?}",
        top_card.rect
    );

    // 5. Verify `Fullscreen` + `ModalChrome::Card` fills full `(1200, 800)` without clamping to
    //    `max_width_fraction`/`max_height_fraction`, and gradient `HyprlandBorder` emits the
    //    gradient overlay without double-drawing a solid `.border(...)` underneath.
    let mut grad_ctx = sctx.clone();
    grad_ctx.snapshot.geometry.corner_radius = 12.0;
    grad_ctx.snapshot.theme.effects = runeshell_services::SurfaceEffects::from_settings(
        &runeshell_services::LauncherSettings {
            panel_border: true,
            ..runeshell_services::LauncherSettings::default()
        },
        grad_ctx.snapshot.theme.look.glow.color,
        grad_ctx.snapshot.theme.look.glow.opacity,
        false,
    );
    grad_ctx.snapshot.theme.hyprland_border =
        runeshell_services::HyprlandBorder::parse_gradient("#7aa2f7 #bb9af7 45deg", 2.0);
    *active_modal.lock().expect("lock") = Some(ActiveModal {
        ext_id: "test.modal".to_owned(),
        spec: ModalSpec {
            placement: ModalPlacement::Fullscreen,
            chrome: ModalChrome::Card,
            max_width_fraction: 0.6,
            max_height_fraction: 0.6,
            ..spec.clone()
        },
        open_generation: 8,
        args: serde_json::Value::Null,
        monitor_name: Some("DP-1".to_owned()),
        monitor_global_id: Some(1),
    });
    let grad_surface = LuauModalSurface::new(
        Arc::clone(&extensions),
        Arc::clone(&sink),
        Arc::clone(&active_modal),
    );
    let grad_els = layout_elements(grad_surface.compose_modal_el(&grad_ctx), (1200.0, 800.0));
    let fs_card = grad_els
        .iter()
        .find(|e| e.key.as_deref() == Some("luau-modal-card-test.modal"))
        .expect("fullscreen card");
    assert!(
        (fs_card.rect[2] - 1200.0).abs() < 1.0 && (fs_card.rect[3] - 800.0).abs() < 1.0,
        "Fullscreen + Card must fill 1200x800 without clamping to 60%, got {:?}",
        fs_card.rect
    );
    assert!(
        fs_card.border_color.is_none(),
        "gradient HyprlandBorder must not double-draw a solid border underneath: {:?}",
        fs_card.border_color
    );
    assert!(
        grad_els
            .iter()
            .any(|e| e.key.as_deref() == Some("luau-modal-card-test.modal-hypr-border")),
        "gradient HyprlandBorder must emit luau-modal-card-test.modal-hypr-border overlay"
    );

    // 6. Verify bounded `ModalChrome::Frameless` (`Center`) swallows clicks on non-interactive
    //    areas inside its content frame while outside clicks on the scrim still dismiss it.
    *active_modal.lock().expect("lock") = Some(ActiveModal {
        ext_id: "test.modal".to_owned(),
        spec: ModalSpec {
            placement: ModalPlacement::Center,
            chrome: ModalChrome::Frameless,
            width: Some(480.0),
            height: Some(280.0),
            dismiss_on_outside_click: true,
            ..spec
        },
        open_generation: 9,
        args: serde_json::Value::Null,
        monitor_name: Some("DP-1".to_owned()),
        monitor_global_id: Some(1),
    });
    dispatched.lock().expect("lock").clear();
    rt.update(|_, tx| tx.settle());
    rt.frame(1.0 / 60.0);

    let frameless_content = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("luau-modal-content-test.modal"))
        .expect("bounded frameless content");
    let inner_blank_x = frameless_content.rect[0] + frameless_content.rect[2] - 10.0;
    let inner_blank_y = frameless_content.rect[1] + frameless_content.rect[3] - 10.0;
    rt.pointer_down(inner_blank_x, inner_blank_y);
    rt.pointer_up(inner_blank_x, inner_blank_y);
    rt.frame(1.0 / 60.0);
    assert!(
        active_modal.lock().expect("lock").is_some(),
        "clicking non-interactive area inside bounded Frameless modal must not dismiss"
    );
    assert!(dispatched.lock().expect("lock").is_empty());

    rt.pointer_down(12.0, 12.0);
    rt.pointer_up(12.0, 12.0);
    rt.frame(1.0 / 60.0);
    assert!(
        active_modal.lock().expect("lock").is_none(),
        "clicking outside bounded Frameless modal on scrim must dismiss"
    );
    assert_eq!(
        *dispatched.lock().expect("lock"),
        vec![ShellAction::CloseModal {
            modal_id: Some("test.modal".to_owned()),
            reason: Some("outside-click".to_owned()),
        }]
    );
}

#[test]
fn scaled_image_pool_wakes_on_duplicate_bytes_eviction_re_request_and_read_error() {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use crate::luau_renderer::{
        DEFAULT_SCALED_IMAGE_LRU_CAP, ScaledImagePool, ScaledImageStatus, create_image_cache,
    };

    let tmp = TempDir::new().expect("tempdir");
    let bytes = encode_synthetic_png(128, 72, [0x22, 0x66, 0xaa, 0xff]);
    let dup_a = tmp.path().join("dup-a.png");
    let dup_b = tmp.path().join("dup-b.png");
    fs::write(&dup_a, &bytes).expect("write dup-a");
    fs::write(&dup_b, &bytes).expect("write dup-b");

    let (wake_tx, wake_rx) = mpsc::channel::<()>();
    let cache = create_image_cache(move || {
        let _ = wake_tx.send(());
    });
    let pool = Arc::new(ScaledImagePool::new());

    // 1. Decode `dup-a.png` and keep its `Image` handle alive externally.
    assert!(matches!(
        pool.request(&cache, &dup_a, 128.0, 1.0),
        ScaledImageStatus::Pending
    ));
    wake_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("initial decode wake");
    let kept_img = match pool.request(&cache, &dup_a, 128.0, 1.0) {
        ScaledImageStatus::Ready(img) => img,
        other => panic!(
            "expected Ready for dup-a, got {}",
            matches!(other, ScaledImageStatus::Failed)
        ),
    };
    assert_eq!(kept_img.wait().expect("size"), [128, 72]);
    // Drain any stray wake notifications before testing the content-addressed cache hit.
    while wake_rx.try_recv().is_ok() {}

    // 2. Request `dup-b.png` (distinct path, identical bytes -> immediate `ImageCache` hit with
    //    `img.size().is_some()`). Waker MUST still fire so caller does not stall on `Pending`!
    assert!(matches!(
        pool.request(&cache, &dup_b, 128.0, 1.0),
        ScaledImageStatus::Pending
    ));
    wake_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("duplicate-bytes cache hit must still fire redraw waker");
    assert!(matches!(
        pool.request(&cache, &dup_b, 128.0, 1.0),
        ScaledImageStatus::Ready(_)
    ));

    // 3. Evict `dup-a.png` from the 24-entry LRU by loading 26 distinct images while `kept_img`
    //    is still alive in memory, then re-request `dup-a.png` -> must wake and become `Ready`.
    for idx in 0..(DEFAULT_SCALED_IMAGE_LRU_CAP + 2) {
        let p = tmp.path().join(format!("evict-{idx:02}.png"));
        fs::write(
            &p,
            encode_synthetic_png(48, 27, [idx as u8, 0x55, 0x99, 0xff]),
        )
        .expect("write evict png");
        let _ = pool.request(&cache, &p, 48.0, 1.0);
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if wake_rx.recv_timeout(Duration::from_millis(80)).is_err()
            && pool.len() == DEFAULT_SCALED_IMAGE_LRU_CAP
        {
            break;
        }
    }
    while wake_rx.try_recv().is_ok() {}

    assert!(matches!(
        pool.request(&cache, &dup_a, 128.0, 1.0),
        ScaledImageStatus::Pending
    ));
    wake_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("re-requesting LRU-evicted entry with live Image handle must still fire waker");
    assert!(matches!(
        pool.request(&cache, &dup_a, 128.0, 1.0),
        ScaledImageStatus::Ready(_)
    ));
    drop(kept_img);

    // 4. Request an unreadable regular file (mode 0o000) -> metadata succeeds, background
    //    `std::fs::read` fails with EACCES and MUST still fire the redraw waker so callers
    //    transition cleanly from `Pending` to `Failed`.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        while wake_rx.try_recv().is_ok() {}
        let unreadable = tmp.path().join("unreadable.png");
        fs::write(&unreadable, &bytes).expect("write unreadable");
        fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o000)).expect("chmod 000");
        // Only assert if the current user cannot bypass 0o000 (non-root).
        if fs::read(&unreadable).is_err() {
            assert!(matches!(
                pool.request(&cache, &unreadable, 128.0, 1.0),
                ScaledImageStatus::Pending
            ));
            wake_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("read error must fire redraw waker");
            assert!(matches!(
                pool.request(&cache, &unreadable, 128.0, 1.0),
                ScaledImageStatus::Failed
            ));
        }
        let _ = fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o644));
    }
}

#[test]
fn scaled_image_pool_caps_physical_decode_to_960px_at_hidpi() {
    use std::sync::mpsc;
    use std::time::Duration;

    use crate::luau_renderer::{
        MAX_SCALED_DECODE_PX, ScaledImagePool, ScaledImageStatus, create_image_cache,
    };

    let tmp = TempDir::new().expect("tempdir");
    let hidpi_png = tmp.path().join("wallpaper-1920x1080.png");
    fs::write(
        &hidpi_png,
        encode_synthetic_png(1920, 1080, [0x30, 0x60, 0x90, 0xff]),
    )
    .expect("write 1920x1080 png");

    let (wake_tx, wake_rx) = mpsc::channel::<()>();
    let cache = create_image_cache(move || {
        let _ = wake_tx.send(());
    });
    let pool = Arc::new(ScaledImagePool::new());

    // Request 768pt at 2.0x HiDPI scale (unclamped would decode 1536x864); must cap at <= 960px!
    assert!(matches!(
        pool.request(&cache, &hidpi_png, 768.0, 2.0),
        ScaledImageStatus::Pending
    ));
    wake_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("HiDPI scaled decode must wake image cache");

    let img = match pool.request(&cache, &hidpi_png, 768.0, 2.0) {
        ScaledImageStatus::Ready(img) => img,
        ScaledImageStatus::Pending => panic!("expected Ready after wake"),
        ScaledImageStatus::Failed => panic!("unexpected Failed for valid 1920x1080 PNG"),
    };
    let [w, h] = img.wait().expect("decoded HiDPI dimensions");
    assert!(
        w <= MAX_SCALED_DECODE_PX && h <= MAX_SCALED_DECODE_PX,
        "physical decode must be capped to <= {MAX_SCALED_DECODE_PX}px even at 2x scale, got {w}x{h}"
    );
    assert_eq!([w, h], [960, 540]);

    // Fractional HiDPI scales must never round up to 961px via divide/multiply drift!
    for (idx, scale) in [1.5625_f32, 1.6_f32, 3.125_f32].into_iter().enumerate() {
        let p = tmp.path().join(format!("wallpaper-frac-{idx}.png"));
        fs::write(
            &p,
            encode_synthetic_png(1920, 1080, [0x20 + idx as u8, 0x55, 0x88, 0xff]),
        )
        .expect("write fractional-scale png");
        while wake_rx.try_recv().is_ok() {}
        assert!(matches!(
            pool.request(&cache, &p, 768.0, scale),
            ScaledImageStatus::Pending
        ));
        wake_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("fractional-scale decode must wake image cache");
        let frac_img = match pool.request(&cache, &p, 768.0, scale) {
            ScaledImageStatus::Ready(img) => img,
            ScaledImageStatus::Pending => panic!("expected Ready for scale {scale}"),
            ScaledImageStatus::Failed => panic!("unexpected Failed for scale {scale}"),
        };
        let [fw, fh] = frac_img.wait().expect("decoded fractional dimensions");
        assert!(
            fw <= MAX_SCALED_DECODE_PX && fh <= MAX_SCALED_DECODE_PX,
            "scale {scale} must clamp physical decode <= {MAX_SCALED_DECODE_PX}px, got {fw}x{fh}"
        );
        assert_eq!([fw, fh], [960, 540]);
    }

    // Generation guard: queued / in-flight jobs submitted before `clear()` must NOT re-insert
    // into `entries` after `clear()`.
    let race_pool = Arc::new(ScaledImagePool::with_capacity(16));
    let mut batch_paths = Vec::with_capacity(12);
    for idx in 0..12u8 {
        let p = tmp.path().join(format!("gen-race-{idx:02}.png"));
        fs::write(
            &p,
            encode_synthetic_png(320, 180, [idx.wrapping_mul(19), 0x44, 0x77, 0xff]),
        )
        .expect("write gen-race png");
        batch_paths.push(p);
    }
    for p in &batch_paths {
        let _ = race_pool.request(&cache, p, 320.0, 1.0);
    }
    race_pool.clear();
    std::thread::sleep(Duration::from_millis(150));
    assert!(
        race_pool.is_empty(),
        "pre-clear queued/in-flight jobs must not repopulate pool after clear(), len={}",
        race_pool.len()
    );
}

#[test]
fn luau_modal_surface_uses_dedicated_pool_and_clears_on_close_and_drop() {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use runeshell_core::{ActiveModal, ActiveModalState};
    use runeshell_luau::{ExtensionManager, ManifestSource, ModalSpec};

    use crate::luau_renderer::{create_image_cache, scaled_image_pool_for_cache};
    use crate::{LuauModalSurface, MODAL_SCALED_IMAGE_LRU_CAP};

    let tmp = TempDir::new().expect("tempdir");
    let wp_path = tmp.path().join("modal-wp.png");
    fs::write(
        &wp_path,
        encode_synthetic_png(640, 360, [0x22, 0x77, 0xaa, 0xff]),
    )
    .expect("write modal wallpaper png");

    let ext_dir = tmp.path().join("test.modal-img");
    fs::create_dir_all(&ext_dir).expect("mkdir modal ext");
    fs::write(
        ext_dir.join("manifest.toml"),
        r#"
id = "test.modal-img"
name = "Test Modal Image"
version = "1.0.0"
kinds = ["modal"]
capabilities = ["ui"]

[modal]
placement = "center"
chrome = "frameless"
commands = ["test.modal-img"]
"#,
    )
    .expect("write manifest");
    fs::write(
        ext_dir.join("init.luau"),
        format!(
            r#"
local M = {{}}
function M.init(_ctx) return {{}} end
function M.render_modal(_state, _ctx)
    return ui.image({{
        key = "modal-wp",
        source = {:?},
        width = 520,
        height = 292,
        fit = "cover",
        decode_width = 520,
        decode_height = 292,
        placeholder_bg = "surface",
    }})
end
return M
"#,
            wp_path.to_string_lossy()
        ),
    )
    .expect("write init.luau");

    let mut mgr = ExtensionManager::new(Arc::new(NoopHostBridge));
    mgr.load_extension_dir(&ext_dir, ManifestSource::User)
        .expect("load test.modal-img");
    let extensions = Arc::new(Mutex::new(mgr));
    let sink: Arc<dyn LuauActionSink> = Arc::new(NoopActionSink);
    let active_modal: ActiveModalState = Arc::new(Mutex::new(Some(ActiveModal {
        ext_id: "test.modal-img".to_owned(),
        spec: ModalSpec::default(),
        open_generation: 1,
        args: serde_json::Value::Null,
        monitor_name: Some("DP-1".to_owned()),
        monitor_global_id: None,
    })));

    let (wake_tx, wake_rx) = mpsc::channel::<()>();
    let shared_cache = create_image_cache(move || {
        let _ = wake_tx.send(());
    });
    let shared_pool = scaled_image_pool_for_cache(&shared_cache);

    let mut modal = LuauModalSurface::new(
        Arc::clone(&extensions),
        Arc::clone(&sink),
        Arc::clone(&active_modal),
    )
    .with_image_cache(Arc::clone(&shared_cache));

    let modal_pool = modal.scaled_image_pool();
    assert_eq!(modal_pool.capacity(), MODAL_SCALED_IMAGE_LRU_CAP);
    assert_eq!(MODAL_SCALED_IMAGE_LRU_CAP, 11);
    assert!(
        !Arc::ptr_eq(&modal_pool, &shared_pool),
        "LuauModalSurface::with_image_cache must keep its dedicated ScaledImagePool separate from the shared cache pool"
    );

    let ctx = make_surface_ctx(ShellConfig::default(), ShellStyleConfig::default());
    let _ = modal.compose_modal_el(&ctx);
    let deadline = Instant::now() + Duration::from_secs(5);
    while modal_pool.is_empty() && Instant::now() < deadline {
        let _ = wake_rx.recv_timeout(Duration::from_millis(50));
    }
    assert_eq!(
        modal_pool.len(),
        1,
        "active modal image decode should populate the dedicated modal pool"
    );
    assert_eq!(
        shared_pool.len(),
        0,
        "shared bar/panel pool must remain untouched by modal wallpaper decodes"
    );

    // `ShellComponent::on_hide()` clears the dedicated pool immediately even without a follow-up
    // `compose_modal_el()` / `view()` render on a hidden Wayland layer-shell surface!
    modal.on_hide();
    assert_eq!(
        modal_pool.len(),
        0,
        "LuauModalSurface::on_hide() must immediately empty its dedicated ScaledImagePool"
    );

    // Re-populate while open, then verify closing (`active_modal = None`) + `compose_modal_el`
    // also clears the pool.
    let _ = modal.compose_modal_el(&ctx);
    let deadline_reopen = Instant::now() + Duration::from_secs(5);
    while modal_pool.is_empty() && Instant::now() < deadline_reopen {
        let _ = wake_rx.recv_timeout(Duration::from_millis(50));
    }
    assert_eq!(modal_pool.len(), 1);
    *active_modal.lock().expect("lock active_modal") = None;
    let _ = modal.compose_modal_el(&ctx);
    assert_eq!(
        modal_pool.len(),
        0,
        "closing LuauModalSurface must empty its dedicated ScaledImagePool"
    );

    // Re-open, populate again, and verify `Drop for LuauModalSurface` also clears the pool.
    *active_modal.lock().expect("lock active_modal") = Some(ActiveModal {
        ext_id: "test.modal-img".to_owned(),
        spec: ModalSpec::default(),
        open_generation: 2,
        args: serde_json::Value::Null,
        monitor_name: Some("DP-1".to_owned()),
        monitor_global_id: None,
    });
    let _ = modal.compose_modal_el(&ctx);
    let deadline2 = Instant::now() + Duration::from_secs(5);
    while modal_pool.is_empty() && Instant::now() < deadline2 {
        let _ = wake_rx.recv_timeout(Duration::from_millis(50));
    }
    assert_eq!(modal_pool.len(), 1);
    drop(modal);
    assert_eq!(
        modal_pool.len(),
        0,
        "dropping LuauModalSurface must clear its dedicated ScaledImagePool"
    );
}

#[test]
fn surface_opaque_and_bg_opaque_stay_fully_opaque_under_surface_transparency() {
    use std::path::Path;

    use runeshell_services::{LauncherSettings, ShellTheme, ThemeSource, TransparencySettings};

    use crate::luau_renderer::resolve_color;

    let translucent_settings = LauncherSettings {
        transparency: TransparencySettings {
            enabled: true,
            background_transparency: 35,
            raised_surface_transparency: 25,
            frosted_glass: true,
            unfocused_multiplier: 1.25,
        },
        ..LauncherSettings::default()
    };
    let look = ShellTheme::load_from_dir_with_settings(
        &ThemeSource::Bundled {
            id: "catppuccin-mocha".to_owned(),
        },
        Path::new("."),
        &translucent_settings,
    )
    .look;
    assert!(
        look.transparency.enabled,
        "test look must have transparency enabled"
    );

    let surface_opaque = resolve_color("surface.opaque", &look).expect("resolve surface.opaque");
    let bg_opaque = resolve_color("bg.opaque", &look).expect("resolve bg.opaque");
    assert!(
        (surface_opaque.a - 1.0).abs() < f32::EPSILON,
        "surface.opaque must resolve with alpha == 1.0 even when transparency is enabled, got {}",
        surface_opaque.a
    );
    assert!(
        (bg_opaque.a - 1.0).abs() < f32::EPSILON,
        "bg.opaque must resolve with alpha == 1.0 even when transparency is enabled, got {}",
        bg_opaque.a
    );
}

#[test]
fn primary_and_danger_buttons_size_to_content_in_row_without_crushing_flex_siblings() {
    let look = strata_kit::look::Look::fallback(true);
    let sink: Arc<dyn LuauActionSink> = Arc::new(RecordingSink::default());
    let ctx = RenderViewCtx::default();

    let tree = ViewNode::Row {
        props: NodeProps {
            style: NodeStyle {
                width: Some(306.0),
                gap: Some(8.0),
                ..NodeStyle::default()
            },
            events: ActionBinding {
                key: Some("bt-row".to_owned()),
                ..ActionBinding::default()
            },
        },
        children: vec![
            ViewNode::Col {
                props: NodeProps {
                    style: NodeStyle {
                        flex: Some(1.0),
                        min_width: Some(0.0),
                        ..NodeStyle::default()
                    },
                    events: ActionBinding {
                        key: Some("bt-text-col".to_owned()),
                        ..ActionBinding::default()
                    },
                },
                children: vec![ViewNode::Text {
                    props: NodeProps::default(),
                    text: "Keychron K2 Pro".to_owned(),
                    align: TextAlign::default(),
                }],
            },
            ViewNode::Button {
                props: NodeProps {
                    events: ActionBinding {
                        key: Some("bt-pair-btn".to_owned()),
                        on_press: Some(ActionRef::new("pair")),
                        ..ActionBinding::default()
                    },
                    ..NodeProps::default()
                },
                label: "Pair".to_owned(),
                icon: None,
                variant: ButtonVariant::Primary,
                disabled: false,
                active: false,
            },
        ],
    };

    fn view(tree: &rune::El, _cx: &mut rune::Cx<rune::El>) -> rune::El {
        tree.clone()
    }

    let root = render_view_node(&tree, "runeshell.bluetooth", &ctx, &look, &sink);
    let mut rt = rune::Runtime::new(root, view, (400.0, 120.0), rune::Env::new(true, 1.0));
    rt.frame(0.0);

    let els = rt.elements();
    let text_rect = els
        .iter()
        .find(|e| e.key.as_deref() == Some("runeshell.bluetooth:bt-text-col"))
        .expect("bt-text-col element")
        .rect;
    let btn_rect = els
        .iter()
        .find(|e| e.key.as_deref() == Some("runeshell.bluetooth:bt-pair-btn"))
        .expect("bt-pair-btn element")
        .rect;

    assert!(
        btn_rect[2] > 24.0 && btn_rect[2] < 100.0,
        "Primary button inside row must size to content rather than 100% width; got width={}",
        btn_rect[2]
    );
    assert!(
        text_rect[2] > 150.0,
        "flex=1 text column next to Primary button must not be crushed; got width={}",
        text_rect[2]
    );
}
