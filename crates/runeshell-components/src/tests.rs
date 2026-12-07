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
