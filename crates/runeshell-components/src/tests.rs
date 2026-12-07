use std::sync::{Arc, Mutex};

use rune::{KeyPolicy, OverlayInput, ScreenEdge};
use runeshell_core::{BarEdge, ShellAction, ShellComponent, ShellDispatcher, SurfacePlacement};
use std::path::Path;

use runeshell_services::{LauncherSettings, ShellTheme, ThemeSource, TransparencySettings};
use strata_kit::icons::IconName;

use crate::{
    ActionTone, BAR_HEIGHT, BarBackgroundMode, BarChromePalette, BarGlyph, BarIconButtonSpec,
    BarMetrics, BarSlotKind, FiveZoneBarOptions, FiveZoneSizes, FiveZoneSlots, MenuRowSpec,
    PanelSliderSpec, QUICK_PANEL_ID, QuickPanel, STATUS_BAR_ID, SegmentOption, StatusBar,
    bar_icon_button, compose_five_zone_bar, compute_five_zone_geometry, menu_row,
    normalize_slider_position, optical_glyph, panel_action_button, panel_card_frame, panel_hero,
    panel_section_header, panel_separator, panel_slider, segmented_control, toggle_switch,
};

#[test]
fn status_bar_spec_is_top_non_activating_layer_surface() {
    let bar = StatusBar::new();
    let spec = bar.spec();
    assert_eq!(spec.id, STATUS_BAR_ID);
    assert_eq!(spec.namespace, "runeshell-bar");
    assert_eq!(spec.keys, KeyPolicy::None);
    assert_eq!(spec.input, OverlayInput::All);
    assert!(spec.visible_on_start);
    assert_eq!(BAR_HEIGHT, 30.0);
    assert!(matches!(
        spec.placement,
        SurfacePlacement::Bar {
            edge: ScreenEdge::Top,
            height,
            ..
        } if (height - 30.0).abs() < f32::EPSILON
    ));

    // Vertical Left bar switches to SurfacePlacement::BarEdge with 32px thickness.
    let left_bar = StatusBar::new().with_edge(BarEdge::Left);
    assert!(matches!(
        left_bar.spec().placement,
        SurfacePlacement::BarEdge {
            edge: BarEdge::Left,
            thickness,
            ..
        } if (thickness - 32.0).abs() < f32::EPSILON
    ));
}

#[test]
fn components_route_ipc_actions_through_dispatcher() {
    let captured = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&captured);
    let dispatcher = ShellDispatcher::new(move |action| {
        sink.lock().expect("lock").push(action);
    });

    let bar = StatusBar::new();
    assert!(bar.on_ipc("toggle-floating", &[], &dispatcher).is_ok());
    assert!(bar.on_ipc("cycle-theme", &[], &dispatcher).is_ok());
    assert!(
        bar.on_ipc("toggle-launcher", &["apps".to_owned()], &dispatcher)
            .is_ok()
    );
    assert!(bar.on_ipc("toggle-bar", &[], &dispatcher).is_ok());
    assert!(bar.on_ipc("syncHidden", &[], &dispatcher).is_ok());
    assert!(bar.on_ipc("unknown", &[], &dispatcher).is_err());

    let panel = QuickPanel::new();
    assert_eq!(panel.spec().id, QUICK_PANEL_ID);
    assert!(!panel.spec().visible_on_start);
    assert_eq!(panel.spec().keys, KeyPolicy::OnDemand);
    assert!(panel.on_ipc("open-terminal", &[], &dispatcher).is_ok());

    let actions = captured.lock().expect("lock");
    assert_eq!(actions[0], ShellAction::ToggleBarFloating);
    assert_eq!(actions[1], ShellAction::CycleTheme);
    assert_eq!(
        actions[2],
        ShellAction::ToggleLauncher {
            route: "apps".to_owned()
        }
    );
    assert_eq!(actions[3], ShellAction::ToggleBarHidden);
    assert_eq!(actions[4], ShellAction::SyncBarHidden);
    assert!(matches!(actions[5], ShellAction::SpawnCommand(_)));
}

#[test]
fn bar_metrics_scale_linearly_from_base_size() {
    let base = BarMetrics::from_base_size(12.0);
    assert_eq!(base.font_scale, 1.0);
    assert_eq!(base.size_horizontal, 30.0);
    assert_eq!(base.size_vertical, 32.0);
    assert_eq!(base.icon_slot, 30.0);
    assert_eq!(base.status_slot, 24.0);
    assert_eq!(base.icon_canvas, 18.0);
    assert_eq!(base.icon_size, 14.0);
    assert_eq!(base.icon_font, 14.5);
    assert_eq!(base.edge_margin, 8.0);
    assert_eq!(base.border_width, 1.0);
    assert_eq!(base.corner_radius, 0.0);

    let scaled = BarMetrics::from_base_size(18.0)
        .with_border_width(2.0)
        .with_corner_radius(4.0);
    assert_eq!(scaled.font_scale, 1.5);
    assert_eq!(scaled.size_horizontal, 45.0);
    assert_eq!(scaled.size_vertical, 48.0);
    assert_eq!(scaled.icon_slot, 45.0);
    assert_eq!(scaled.status_slot, 36.0);
    assert_eq!(scaled.icon_canvas, 27.0);
    assert_eq!(scaled.icon_size, 21.0);
    assert_eq!(scaled.icon_font, 21.75);
    assert_eq!(scaled.edge_margin, 12.0);
    assert_eq!(scaled.border_width, 2.0);
    assert_eq!(scaled.corner_radius, 4.0);

    // Invalid base sizes fall back to 12.0 safely.
    assert_eq!(BarMetrics::from_base_size(0.0), base);
    assert_eq!(BarMetrics::from_base_size(f32::NAN), base);
}

#[test]
fn five_zone_layout_geometry_centers_dead_center_and_supports_notched_center_beside_right() {
    let sizes = FiveZoneSizes {
        left: 160.0,
        center_begin: 120.0,
        center: 100.0,
        center_end: 27.0,
        right: 340.0,
    };

    // Standard horizontal 1920px bar: `center` is dead-centered even though `center_begin` (120px)
    // and `center_end` (27px) are asymmetric!
    let normal = compute_five_zone_geometry(1920.0, 8.0, 8.0, false, sizes);
    assert_eq!(normal.left.start, 8.0);
    assert_eq!(normal.right.start, 1920.0 - 8.0 - 340.0); // 1572.0
    assert_eq!(normal.center.start, 910.0); // (1920 - 100) / 2
    assert_eq!(normal.center_begin.end(), normal.center.start); // flush-left of center
    assert_eq!(normal.center_begin.start, 790.0);
    assert_eq!(normal.center_end.start, normal.center.end()); // flush-right of center
    assert_eq!(normal.center_end.end(), 1037.0);

    // Notched top-bar monitor (`center_beside_right = true`): the entire center cluster moves
    // flush-left of `right`, clearing the top-center display cutout (`x = 860..1060`).
    let notched = compute_five_zone_geometry(1920.0, 8.0, 8.0, true, sizes);
    assert_eq!(notched.left.start, 8.0);
    assert_eq!(notched.right.start, 1572.0);
    assert_eq!(notched.center_end.end(), notched.right.start - 8.0); // 1564.0
    assert_eq!(notched.center.end(), notched.center_end.start); // 1537.0
    assert_eq!(notched.center_begin.end(), notched.center.start); // 1437.0
    assert_eq!(notched.center_begin.start, 1317.0);
    assert!(notched.center_begin.start > 1060.0);
}

#[test]
fn background_modes_and_quake_console_blend_resolve_consistently() {
    assert_eq!(
        BarBackgroundMode::parse("opaque"),
        Some(BarBackgroundMode::Opaque)
    );
    assert_eq!(
        BarBackgroundMode::parse("glassy"),
        Some(BarBackgroundMode::Glassy)
    );
    assert_eq!(
        BarBackgroundMode::parse("none"),
        Some(BarBackgroundMode::Transparent)
    );
    assert_eq!(BarBackgroundMode::Opaque.cycle(), BarBackgroundMode::Glassy);
    assert_eq!(
        BarBackgroundMode::Glassy.cycle(),
        BarBackgroundMode::Transparent
    );
    assert_eq!(
        BarBackgroundMode::Transparent.cycle(),
        BarBackgroundMode::Opaque
    );

    let look = ShellTheme::load_from_dir(
        &ThemeSource::Bundled {
            id: "catppuccin-mocha".to_owned(),
        },
        Path::new("."),
    )
    .look;
    let transparent = BarChromePalette::from_look(&look, BarBackgroundMode::Transparent, false);
    assert_eq!(transparent.bg.a, 0.0);

    // Quake console active forces opaque blend even when bar mode is Transparent.
    let quake = BarChromePalette::from_look(&look, BarBackgroundMode::Transparent, true);
    assert!(quake.bg.a > 0.9);

    // Even when global transparency is enabled in LauncherSettings, BarBackgroundMode::Opaque
    // (and Quake-console forced opaque mode) stays completely opaque.
    let translucent_settings = LauncherSettings {
        transparency: TransparencySettings {
            enabled: true,
            background_transparency: 35,
            raised_surface_transparency: 20,
            frosted_glass: true,
            unfocused_multiplier: 1.25,
        },
        ..LauncherSettings::default()
    };
    let translucent_look = ShellTheme::load_from_dir_with_settings(
        &ThemeSource::Bundled {
            id: "catppuccin-mocha".to_owned(),
        },
        Path::new("."),
        &translucent_settings,
    )
    .look;
    assert!(translucent_look.kit.c.bg_base.a < 0.7);
    let opaque_bar =
        BarChromePalette::from_look(&translucent_look, BarBackgroundMode::Opaque, false);
    assert!((opaque_bar.bg.a - 1.0).abs() < 0.001);
    let quake_bar =
        BarChromePalette::from_look(&translucent_look, BarBackgroundMode::Transparent, true);
    assert!((quake_bar.bg.a - 1.0).abs() < 0.001);
}

#[test]
fn bar_chrome_and_panel_ui_primitives_build_cleanly_headless() {
    let look = ShellTheme::load_from_dir(
        &ThemeSource::Bundled {
            id: "catppuccin-mocha".to_owned(),
        },
        Path::new("."),
    )
    .look;
    let metrics = BarMetrics::default();

    // Optical glyphs across Nerd Font, omarchy icon font, and Lucide SVG.
    let _g1 = optical_glyph(BarGlyph::NerdFont("󰇧"), &metrics, look.kit.c.text_strong);
    let _g2 = optical_glyph(
        BarGlyph::OmarchyIcon("\u{e900}"),
        &metrics,
        look.kit.c.text_accent,
    );
    let _g3 = optical_glyph(
        BarGlyph::Lucide(IconName::Globe),
        &metrics,
        look.kit.c.text_strong,
    );

    let btn = bar_icon_button(
        BarIconButtonSpec {
            key: "test-btn",
            a11y_label: "Test Button",
            glyph: BarGlyph::Lucide(IconName::Settings),
            slot: BarSlotKind::Icon,
            bar_edge: BarEdge::Top,
            active: true,
            icon_color: None,
            accent_color: None,
            metrics,
        },
        &look,
        |_state: &mut ()| {},
    );

    let _bar_el = compose_five_zone_bar(
        FiveZoneBarOptions::default(),
        FiveZoneSlots {
            left: vec![btn],
            center_begin: Vec::new(),
            center: Vec::new(),
            center_end: Vec::new(),
            right: Vec::new(),
        },
        &look,
    );

    // Shared panel UI primitives.
    assert_eq!(normalize_slider_position(-5.0, 200.0), 0.0);
    assert_eq!(normalize_slider_position(100.0, 200.0), 0.5);
    assert_eq!(normalize_slider_position(250.0, 200.0), 1.0);
    assert_eq!(normalize_slider_position(10.0, 0.0), 0.0);

    let _panel = panel_card_frame(
        "test-panel",
        "Test Panel",
        360.0,
        0.0,
        1.0,
        &look,
        vec![
            panel_hero(
                "hero",
                Some(BarGlyph::Lucide(IconName::Globe)),
                "World Clock",
                Some("5 Cities"),
                None,
                &look,
            ),
            panel_separator(&look),
            panel_section_header("sec", "Controls", None, &look),
            toggle_switch("sw", "Follow Theme", true, &look, |_: &mut ()| {}),
            segmented_control(
                "seg",
                &[
                    SegmentOption {
                        id: "a",
                        label: "Auto",
                    },
                    SegmentOption {
                        id: "b",
                        label: "Manual",
                    },
                ],
                0,
                &look,
                |_: &mut (), _idx| {},
            ),
            panel_slider(
                PanelSliderSpec {
                    key: "sl",
                    label: "Brightness",
                    value_label: Some("75%"),
                    value: 0.75,
                    ticks: 5,
                    track_width: 300.0,
                },
                &look,
                |_: &mut (), _v, _tx| {},
            ),
            panel_action_button(
                "act",
                "Apply",
                Some(BarGlyph::Lucide(IconName::Check)),
                ActionTone::Accent,
                &look,
                |_: &mut ()| {},
            ),
            menu_row(
                MenuRowSpec {
                    key: "row-1",
                    label: "Preferences",
                    trailing: Some("Ctrl+,"),
                    glyph: Some(BarGlyph::Lucide(IconName::Settings)),
                    selected: false,
                    disabled: false,
                },
                &look,
                |_: &mut ()| {},
            ),
        ],
    );
}

#[test]
fn docked_top_and_bottom_bars_with_bleed_render_shadows_and_restrict_hit_regions() {
    let settings = LauncherSettings {
        element_glow: true,
        bar_glow: true,
        glow_blur: 18.0,
        glow_spread: 2.0,
        glow_offset_x: 0.0,
        glow_offset_y: 0.0,
        element_shadow: true,
        bar_shadow: true,
        shadow_blur: 20.0,
        shadow_spread: 0.0,
        shadow_offset_x: 0.0,
        shadow_offset_y: 8.0,
        ..LauncherSettings::default()
    };
    let theme = ShellTheme::load_from_dir_with_settings(
        &ThemeSource::Bundled {
            id: "catppuccin-mocha".to_owned(),
        },
        Path::new("."),
        &settings,
    );
    let bar_fx = theme.effects.for_bar();
    let bleed = bar_fx.max_bleed_px();
    assert!(bar_fx.glow_on && bar_fx.shadow_on);
    assert_eq!(bleed, 38.0); // max(18*1.5+2=29, 20*1.5+8=38)

    let metrics = BarMetrics::default();
    let thickness = metrics.size_horizontal; // 30.0
    let width = 1440.0;
    let total_h = thickness + bleed;

    // 1. Docked Top bar with bleed: bar strip at y=0..30, transparent wrapper 0..68, hit region 0..30 only.
    let top_el = compose_five_zone_bar(
        FiveZoneBarOptions {
            key: "omarchy-bar",
            edge: BarEdge::Top,
            metrics,
            background: BarBackgroundMode::Opaque,
            floating: false,
            effects: Some(bar_fx),
            shadow_bleed: bleed,
            show_border: false,
            ..FiveZoneBarOptions::default()
        },
        FiveZoneSlots::default(),
        &theme.look,
    );
    let mut rt_top = rune::Runtime::new(
        top_el,
        |root: &rune::El, _cx: &mut rune::Cx<rune::El>| root.clone(),
        (width, total_h),
        rune::Env::default(),
    );
    rt_top.frame(0.0);

    let wrap_top = rt_top
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("omarchy-bar-bleed-wrap"))
        .expect("top bleed wrapper");
    assert_eq!(wrap_top.rect, [0.0, 0.0, width, total_h]);
    assert_eq!(wrap_top.fill.a, 0.0, "bleed wrapper must be transparent");
    assert!(
        wrap_top.border_color.is_none(),
        "bleed wrapper must have no border"
    );

    let strip_top = rt_top
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("omarchy-bar"))
        .expect("top bar strip");
    assert_eq!(strip_top.rect, [0.0, 0.0, width, thickness]);

    let top_shadows = rt_top
        .presented_pose("omarchy-bar")
        .expect("top bar pose")
        .shadows()
        .to_vec();
    assert_eq!(top_shadows.len(), 2, "expected drop shadow + accent glow");
    assert!((top_shadows[0].blur - 20.0).abs() < 0.01);
    assert!((top_shadows[0].y - 8.0).abs() < 0.01);
    assert!((top_shadows[1].blur - 18.0).abs() < 0.01);
    assert!((top_shadows[1].spread - 2.0).abs() < 0.01);

    let top_hits = rt_top.hit_regions();
    assert!(!top_hits.is_empty(), "bar strip must register a hit region");
    // Rune's `hit_regions()` returns `[x0, y0, x1, y1]` bounds.
    assert!(
        top_hits
            .iter()
            .all(|r| r[1] >= 0.0 && r[3] <= thickness + 0.01),
        "top bar hit regions must stay strictly inside y=0..{thickness}, got {top_hits:?}"
    );
    assert_eq!(top_hits, &[[0.0, 0.0, width, thickness]]);

    // 2. Docked Bottom bar with bleed: bar strip at y=bleed..bleed+30, hit region restricted to y=bleed..bleed+30.
    let bot_el = compose_five_zone_bar(
        FiveZoneBarOptions {
            key: "omarchy-bar",
            edge: BarEdge::Bottom,
            metrics,
            background: BarBackgroundMode::Opaque,
            floating: false,
            effects: Some(bar_fx),
            shadow_bleed: bleed,
            show_border: false,
            ..FiveZoneBarOptions::default()
        },
        FiveZoneSlots::default(),
        &theme.look,
    );
    let mut rt_bot = rune::Runtime::new(
        bot_el,
        |root: &rune::El, _cx: &mut rune::Cx<rune::El>| root.clone(),
        (width, total_h),
        rune::Env::default(),
    );
    rt_bot.frame(0.0);

    let strip_bot = rt_bot
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("omarchy-bar"))
        .expect("bottom bar strip");
    assert_eq!(strip_bot.rect, [0.0, bleed, width, thickness]);

    let bot_shadows = rt_bot
        .presented_pose("omarchy-bar")
        .expect("bottom bar pose")
        .shadows()
        .to_vec();
    assert_eq!(bot_shadows.len(), 2);

    let bot_hits = rt_bot.hit_regions();
    // Rune's `hit_regions()` returns `[x0, y0, x1, y1]` bounds.
    assert_eq!(
        bot_hits,
        &[[0.0, bleed, width, bleed + thickness]],
        "bottom bar hit region must cover only y={bleed}..{} and leave 0..{bleed} click-through",
        bleed + thickness
    );
}

#[test]
fn bar_border_defaults_off_renders_inner_edge_when_docked_and_all_sides_when_floating() {
    use crate::bar_chrome::bar_border_sides;

    let look = ShellTheme::load_from_dir(
        &ThemeSource::Bundled {
            id: "catppuccin-mocha".to_owned(),
        },
        Path::new("."),
    )
    .look;
    let metrics = BarMetrics::default();

    let inspect_bar = |edge: BarEdge, floating: bool, show_border: bool| {
        let size = if edge.is_horizontal() {
            (1440.0, metrics.size_horizontal)
        } else {
            (metrics.size_vertical, 900.0)
        };
        let bar_el = compose_five_zone_bar(
            FiveZoneBarOptions {
                key: "omarchy-bar",
                edge,
                metrics,
                background: BarBackgroundMode::Opaque,
                floating,
                show_border,
                ..FiveZoneBarOptions::default()
            },
            FiveZoneSlots::default(),
            &look,
        );
        let mut rt = rune::Runtime::new(
            bar_el,
            |root: &rune::El, _cx: &mut rune::Cx<rune::El>| root.clone(),
            size,
            rune::Env::default(),
        );
        rt.frame(0.0);
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("omarchy-bar"))
            .expect("omarchy-bar element")
    };

    // Default (`show_border = false`): no border on docked OR floating bars.
    assert!(!FiveZoneBarOptions::default().show_border);
    assert_eq!(bar_border_sides(BarEdge::Top, false, 1.0, false), None);
    assert_eq!(bar_border_sides(BarEdge::Top, true, 1.0, false), None);
    assert!(
        inspect_bar(BarEdge::Top, false, false)
            .border_color
            .is_none()
    );
    assert!(
        inspect_bar(BarEdge::Top, true, false)
            .border_color
            .is_none()
    );

    // Docked (`show_border = true`): inner edge ONLY ([top, right, bottom, left]).
    assert_eq!(
        bar_border_sides(BarEdge::Top, false, 1.0, true),
        Some([0.0, 0.0, 1.0, 0.0])
    );
    assert_eq!(
        bar_border_sides(BarEdge::Bottom, false, 1.0, true),
        Some([1.0, 0.0, 0.0, 0.0])
    );
    assert_eq!(
        bar_border_sides(BarEdge::Left, false, 1.0, true),
        Some([0.0, 1.0, 0.0, 0.0])
    );
    assert_eq!(
        bar_border_sides(BarEdge::Right, false, 1.0, true),
        Some([0.0, 0.0, 0.0, 1.0])
    );
    for edge in [BarEdge::Top, BarEdge::Bottom, BarEdge::Left, BarEdge::Right] {
        assert!(inspect_bar(edge, false, true).border_color.is_some());
    }

    // Floating (`show_border = true`): all 4 sides!
    assert_eq!(
        bar_border_sides(BarEdge::Top, true, 1.0, true),
        Some([1.0, 1.0, 1.0, 1.0])
    );
    assert!(inspect_bar(BarEdge::Top, true, true).border_color.is_some());
}

#[test]
fn vertical_and_floating_bars_with_bleed_pad_all_four_sides_and_restrict_hit_regions() {
    use runeshell_core::compute_bar_bleed_insets;

    let settings = LauncherSettings {
        element_glow: true,
        bar_glow: true,
        glow_blur: 14.0,
        glow_spread: 0.0,
        glow_offset_x: 0.0,
        glow_offset_y: 0.0,
        element_shadow: true,
        bar_shadow: true,
        shadow_blur: 16.0,
        shadow_spread: 0.0,
        shadow_offset_x: 0.0,
        shadow_offset_y: 6.0,
        ..LauncherSettings::default()
    };
    let theme = ShellTheme::load_from_dir_with_settings(
        &ThemeSource::Bundled {
            id: "catppuccin-mocha".to_owned(),
        },
        Path::new("."),
        &settings,
    );
    let bar_fx = theme.effects.for_bar();
    let bleed = bar_fx.max_bleed_px();
    assert_eq!(bleed, 30.0); // max(14*1.5=21, 16*1.5+6=30)

    let metrics = BarMetrics::default();
    let mon = (1440.0, 900.0);

    // 1. Docked Left & Right vertical bars with bleed (thickness = 32, surface width = 62).
    for (edge, expected_x) in [(BarEdge::Left, 0.0), (BarEdge::Right, bleed)] {
        let bar_el = compose_five_zone_bar(
            FiveZoneBarOptions {
                key: "omarchy-bar",
                edge,
                metrics,
                background: BarBackgroundMode::Opaque,
                floating: false,
                effects: Some(bar_fx),
                shadow_bleed: bleed,
                ..FiveZoneBarOptions::default()
            },
            FiveZoneSlots::default(),
            &theme.look,
        );
        let mut rt = rune::Runtime::new(
            bar_el,
            |root: &rune::El, _cx: &mut rune::Cx<rune::El>| root.clone(),
            (metrics.size_vertical + bleed, mon.1),
            rune::Env::default(),
        );
        rt.frame(0.0);
        let strip = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("omarchy-bar"))
            .expect("vertical bar strip");
        assert_eq!(strip.rect, [expected_x, 0.0, metrics.size_vertical, mon.1]);
        assert_eq!(
            rt.presented_pose("omarchy-bar")
                .expect("vertical pose")
                .shadows()
                .len(),
            2
        );
        assert_eq!(
            rt.hit_regions(),
            &[[expected_x, 0.0, expected_x + metrics.size_vertical, mon.1]],
            "docked {edge:?} bar hit region must cover only the strip"
        );
    }

    // 2. Floating Top, Bottom, Left, Right bars with 4-sided bleed padding (margins 12, 8).
    let margins = (12.0, 8.0);
    for edge in [BarEdge::Top, BarEdge::Bottom, BarEdge::Left, BarEdge::Right] {
        let insets = compute_bar_bleed_insets(edge, mon, Some(margins), bleed);
        let (surface_size, expected_strip) = match edge {
            BarEdge::Top => {
                let bar_w = mon.0 - 2.0 * margins.0;
                (
                    (
                        bar_w + 2.0 * insets.side,
                        metrics.size_horizontal + insets.outer + insets.inward,
                    ),
                    [insets.side, insets.outer, bar_w, metrics.size_horizontal],
                )
            }
            BarEdge::Bottom => {
                let bar_w = mon.0 - 2.0 * margins.0;
                (
                    (
                        bar_w + 2.0 * insets.side,
                        metrics.size_horizontal + insets.outer + insets.inward,
                    ),
                    [insets.side, insets.inward, bar_w, metrics.size_horizontal],
                )
            }
            BarEdge::Left => {
                let bar_h = mon.1 - 2.0 * margins.1;
                (
                    (
                        metrics.size_vertical + insets.outer + insets.inward,
                        bar_h + 2.0 * insets.side,
                    ),
                    [insets.outer, insets.side, metrics.size_vertical, bar_h],
                )
            }
            BarEdge::Right => {
                let bar_h = mon.1 - 2.0 * margins.1;
                (
                    (
                        metrics.size_vertical + insets.outer + insets.inward,
                        bar_h + 2.0 * insets.side,
                    ),
                    [insets.inward, insets.side, metrics.size_vertical, bar_h],
                )
            }
        };

        let bar_el = compose_five_zone_bar(
            FiveZoneBarOptions {
                key: "omarchy-bar",
                edge,
                metrics,
                background: BarBackgroundMode::Opaque,
                floating: true,
                effects: Some(bar_fx),
                shadow_bleed: insets.inward,
                shadow_bleed_outer: insets.outer,
                shadow_bleed_side: insets.side,
                ..FiveZoneBarOptions::default()
            },
            FiveZoneSlots::default(),
            &theme.look,
        );
        let mut rt = rune::Runtime::new(
            bar_el,
            |root: &rune::El, _cx: &mut rune::Cx<rune::El>| root.clone(),
            surface_size,
            rune::Env::default(),
        );
        rt.frame(0.0);

        let wrap = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("omarchy-bar-bleed-wrap"))
            .expect("floating bleed wrapper");
        assert_eq!(wrap.rect, [0.0, 0.0, surface_size.0, surface_size.1]);
        assert_eq!(wrap.fill.a, 0.0);
        assert!(wrap.border_color.is_none());

        let strip = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("omarchy-bar"))
            .expect("floating bar strip");
        assert_eq!(
            strip.rect, expected_strip,
            "floating {edge:?} bar strip rect must align inside 4-sided bleed padding"
        );
        assert_eq!(
            rt.presented_pose("omarchy-bar")
                .expect("floating pose")
                .shadows()
                .len(),
            2
        );
        assert_eq!(
            rt.hit_regions(),
            &[[
                expected_strip[0],
                expected_strip[1],
                expected_strip[0] + expected_strip[2],
                expected_strip[1] + expected_strip[3],
            ]],
            "floating {edge:?} bar hit region must exclude all 4 transparent bleed sides"
        );
    }
}
