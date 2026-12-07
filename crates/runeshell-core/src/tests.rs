use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use rune::{
    Align, DisplayTarget, ExclusiveZone, KeyPolicy, NativeDisplayId, OverlayInput, OverlayLevel,
    OverlayPlacement, ScreenEdge, WaylandLayer,
};
use wayland_client::protocol::wl_output;

use crate::background_layer::{compute_output_logical_size, is_rotated_90_or_270};
use crate::cutout::{DisplayCutouts, NotchSpec};
use crate::host::{effective_bar_input, is_bar_off_at, preferred_luau_panel_size, set_bar_off_at};
use crate::overlay_host::{
    BackdropClickOutcome, BarHitTarget, BarSection, FOCUS_PRIME_DURATION, FocusPrimePhase,
    HudOverlaySpec, KeyboardPanelSpec, LogicalRect, PopoutKind, PopoutTransition, PopupCardSpec,
    PopupCoordinator, TOOLTIP_BORDER_WIDTH, TOOLTIP_INITIAL_DELAY, TOOLTIP_OFFSET_PX,
    TOOLTIP_PAD_X, TOOLTIP_PAD_Y, TOOLTIP_WARM_WINDOW, TOOLTIP_WATCHDOG_INTERVAL, TooltipCommand,
    TooltipManager, TooltipPhase, TooltipRequest, TooltipStateMachine, compute_panel_tooltip_rect,
    compute_popup_rect, compute_request_tooltip_rect, compute_tooltip_rect,
    display_target_for_output, estimate_tooltip_size, tooltip_overlay_placement,
};
use crate::surface::{
    BarEdge, OutputChangeEvent, OutputInfo, ShellPrefs, SurfacePlacement, SurfaceSpec,
    wayland_layer_for_level,
};

#[test]
fn resolves_bar_placement_for_docked_and_floating_modes() {
    let bar = SurfacePlacement::Bar {
        edge: ScreenEdge::Top,
        height: 38.0,
        floating_margin_x: 12.0,
        floating_margin_y: 8.0,
    };

    let (docked_size, docked_place) = bar.resolve(
        1440.0,
        &ShellPrefs {
            floating_bar: false,
        },
    );
    assert_eq!(docked_size, (1440.0, 38.0));
    assert_eq!(
        docked_place,
        OverlayPlacement::Edge {
            edge: ScreenEdge::Top,
            margin: 0.0,
            align: Align::Center,
            inset: 0.0,
        }
    );

    let (float_size, float_place) = bar.resolve(1440.0, &ShellPrefs { floating_bar: true });
    assert_eq!(float_size, (1416.0, 38.0));
    assert_eq!(
        float_place,
        OverlayPlacement::Edge {
            edge: ScreenEdge::Top,
            margin: 8.0,
            align: Align::Center,
            inset: 12.0,
        }
    );
}

#[test]
fn falls_back_to_default_width_for_invalid_monitor_width() {
    let bar = SurfacePlacement::Bar {
        edge: ScreenEdge::Top,
        height: 38.0,
        floating_margin_x: 10.0,
        floating_margin_y: 6.0,
    };
    let (size, _) = bar.resolve(
        0.0,
        &ShellPrefs {
            floating_bar: false,
        },
    );
    assert_eq!(size, (1440.0, 38.0));
}

#[test]
fn computes_exclusive_zone_only_for_docked_bars() {
    let docked = ShellPrefs {
        floating_bar: false,
    };
    let floating = ShellPrefs { floating_bar: true };

    let bar = SurfacePlacement::Bar {
        edge: ScreenEdge::Top,
        height: 38.0,
        floating_margin_x: 12.0,
        floating_margin_y: 8.0,
    };
    assert_eq!(bar.exclusive_zone(&docked), Some((ScreenEdge::Top, 38)));
    assert_eq!(bar.exclusive_zone(&floating), None);

    let left_bar = SurfacePlacement::BarEdge {
        edge: BarEdge::Left,
        thickness: 28.0,
        floating_margin_x: 6.0,
        floating_margin_y: 12.0,
    };
    assert_eq!(
        left_bar.exclusive_zone_edge(&docked),
        Some((BarEdge::Left, 28))
    );
    assert_eq!(
        left_bar.exclusive_zone(&docked),
        Some((ScreenEdge::Left, 28))
    );
    assert_eq!(left_bar.exclusive_zone_edge(&floating), None);

    let (v_size, v_place) = left_bar.resolve_with_size((1920.0, 1080.0), &docked);
    assert_eq!(v_size, (28.0, 1080.0));
    assert_eq!(
        v_place,
        OverlayPlacement::Edge {
            edge: ScreenEdge::Left,
            margin: 0.0,
            align: Align::Center,
            inset: 0.0,
        }
    );

    let drawer = SurfacePlacement::Edge {
        edge: ScreenEdge::Top,
        margin: 50.0,
        align: Align::End,
        inset: 12.0,
        size: (340.0, 360.0),
    };
    assert_eq!(drawer.exclusive_zone(&docked), None);
    assert_eq!(SurfacePlacement::FullScreen.exclusive_zone(&docked), None);
}

#[test]
fn surface_spec_resolves_native_wayland_layer_and_exclusive_zone() {
    let docked = ShellPrefs {
        floating_bar: false,
    };
    let floating = ShellPrefs { floating_bar: true };

    // 1. All four bar edges reserve exact thickness on WaylandLayer::Top when docked & visible,
    //    and drop to ExclusiveZone::None when floating or hidden.
    for (edge, thickness, expected_px) in [
        (BarEdge::Top, 30.0_f32, 30_u32),
        (BarEdge::Bottom, 26.5_f32, 27_u32),
        (BarEdge::Left, 32.0_f32, 32_u32),
        (BarEdge::Right, 28.0_f32, 28_u32),
    ] {
        let spec = SurfaceSpec {
            id: "status-bar",
            namespace: "runeshell-bar",
            placement: SurfacePlacement::BarEdge {
                edge,
                thickness,
                floating_margin_x: 8.0,
                floating_margin_y: 8.0,
            },
            level: OverlayLevel::Status,
            keys: KeyPolicy::None,
            input: OverlayInput::All,
            visible_on_start: true,
            fit_height: false,
        };
        assert_eq!(spec.wayland_layer(), WaylandLayer::Top);
        assert!(spec.span_edge());
        assert_eq!(
            spec.wayland_exclusive_zone(&docked, false),
            ExclusiveZone::Reserve(expected_px)
        );
        assert_eq!(
            spec.wayland_exclusive_zone(&floating, false),
            ExclusiveZone::None
        );
        assert_eq!(
            spec.wayland_exclusive_zone(&docked, true),
            ExclusiveZone::None
        );
        assert_eq!(
            spec.wayland_exclusive_zone_for(&spec.placement, &docked, false, false),
            ExclusiveZone::None
        );
    }

    // Degenerate / non-finite / zero bar thickness never produces a bogus reservation.
    for bad in [0.0_f32, -10.0, f32::NAN, f32::INFINITY] {
        let bad_bar = SurfacePlacement::Bar {
            edge: ScreenEdge::Top,
            height: bad,
            floating_margin_x: 0.0,
            floating_margin_y: 0.0,
        };
        assert_eq!(
            bad_bar.wayland_exclusive_zone(&docked, false),
            ExclusiveZone::None
        );
    }

    // 2. Fullscreen modals, HUDs, and notification toasts sit on WaylandLayer::Overlay with
    //    ExclusiveZone::Ignore so scrims & HUDs cover the bar cleanly.
    for (id, level) in [
        ("luau-modal", OverlayLevel::AboveStatus),
        ("luau-hud", OverlayLevel::AboveStatus),
        ("notifications-toast", OverlayLevel::AboveStatus),
        ("system-overlay", OverlayLevel::AboveOverlays),
    ] {
        let fs_spec = SurfaceSpec {
            id,
            namespace: "runeshell-overlay",
            placement: SurfacePlacement::FullScreen,
            level,
            keys: KeyPolicy::OnDemand,
            input: OverlayInput::All,
            visible_on_start: false,
            fit_height: false,
        };
        assert_eq!(fs_spec.wayland_layer(), WaylandLayer::Overlay);
        assert!(!fs_spec.span_edge());
        assert_eq!(
            fs_spec.wayland_exclusive_zone(&docked, false),
            ExclusiveZone::Ignore
        );
        assert_eq!(
            fs_spec.wayland_exclusive_zone(&floating, true),
            ExclusiveZone::Ignore
        );
    }

    // 3. Popout panels (Edge / Rect) sit on WaylandLayer::Overlay with ExclusiveZone::None.
    let edge_popout = SurfaceSpec {
        id: "quick-panel",
        namespace: "runeshell-panel",
        placement: SurfacePlacement::Edge {
            edge: ScreenEdge::Top,
            margin: 8.0,
            align: Align::End,
            inset: 12.0,
            size: (340.0, 360.0),
        },
        level: OverlayLevel::AboveStatus,
        keys: KeyPolicy::OnDemand,
        input: OverlayInput::All,
        visible_on_start: false,
        fit_height: true,
    };
    assert_eq!(edge_popout.wayland_layer(), WaylandLayer::Overlay);
    assert!(!edge_popout.span_edge());
    assert_eq!(
        edge_popout.wayland_exclusive_zone(&docked, false),
        ExclusiveZone::None
    );

    let rect_popout = SurfaceSpec {
        id: "tooltip",
        namespace: "runeshell-tooltip",
        placement: SurfacePlacement::Rect {
            x: 100.0,
            y: 40.0,
            width: 120.0,
            height: 24.0,
        },
        level: OverlayLevel::AboveStatus,
        keys: KeyPolicy::None,
        input: OverlayInput::None,
        visible_on_start: false,
        fit_height: false,
    };
    assert_eq!(rect_popout.wayland_layer(), WaylandLayer::Overlay);
    assert!(!rect_popout.span_edge());
    assert_eq!(
        rect_popout.wayland_exclusive_zone(&docked, false),
        ExclusiveZone::None
    );

    assert_eq!(
        wayland_layer_for_level(OverlayLevel::Status),
        WaylandLayer::Top
    );
    assert_eq!(
        wayland_layer_for_level(OverlayLevel::AboveStatus),
        WaylandLayer::Overlay
    );
    assert_eq!(
        wayland_layer_for_level(OverlayLevel::AboveOverlays),
        WaylandLayer::Overlay
    );
}

#[test]
fn shell_controller_dynamically_updates_bar_exclusive_zone_on_hide_float_and_thickness_changes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let hub = runeshell_services::ServiceHub::with_explicit_paths(
        runeshell_services::ThemeSource::Bundled {
            id: "tokyo-night".to_owned(),
        },
        false,
        dir.path().join("shell.json"),
        dir.path().join("shell.toml"),
        dir.path().join("theme"),
    );

    let bar_component: Box<dyn crate::ShellComponent> = Box::new(StubComponent {
        spec: SurfaceSpec {
            id: "status-bar",
            namespace: "runeshell-bar",
            placement: SurfacePlacement::Bar {
                edge: ScreenEdge::Top,
                height: 30.0,
                floating_margin_x: 12.0,
                floating_margin_y: 8.0,
            },
            level: OverlayLevel::Status,
            keys: KeyPolicy::None,
            input: OverlayInput::All,
            visible_on_start: true,
            fit_height: false,
        },
    });
    let modal_component: Box<dyn crate::ShellComponent> = Box::new(StubComponent {
        spec: SurfaceSpec {
            id: "luau-modal",
            namespace: "runeshell-luau-modal",
            placement: SurfacePlacement::FullScreen,
            level: OverlayLevel::AboveStatus,
            keys: KeyPolicy::Exclusive,
            input: OverlayInput::All,
            visible_on_start: false,
            fit_height: false,
        },
    });
    let drawer_component: Box<dyn crate::ShellComponent> = Box::new(StubComponent {
        spec: SurfaceSpec {
            id: "quick-panel",
            namespace: "runeshell-panel",
            placement: SurfacePlacement::Edge {
                edge: ScreenEdge::Top,
                margin: 8.0,
                align: Align::End,
                inset: 12.0,
                size: (320.0, 280.0),
            },
            level: OverlayLevel::AboveStatus,
            keys: KeyPolicy::OnDemand,
            input: OverlayInput::All,
            visible_on_start: false,
            fit_height: false,
        },
    });

    let mut cutouts = DisplayCutouts::empty();
    cutouts.insert(NotchSpec {
        connector: "DP-1".to_owned(),
        width: 240.0,
        height: 38.0,
        edge: BarEdge::Top,
        notch_floor: None,
    });
    let (_app, ctrl) = crate::ShellController::headless_for_test_with_cutouts(
        hub.clone(),
        vec![bar_component, modal_component, drawer_component],
        false,
        cutouts,
    );

    // Initial docked bar on DP-1 (38px notch cutout active by default): WaylandLayer::Top,
    // ExclusiveZone::Reserve(38), span_edge = true.
    assert_eq!(
        ctrl.surface_last_wayland_layer_for_test("status-bar"),
        Some(WaylandLayer::Top)
    );
    assert_eq!(
        ctrl.surface_last_exclusive_zone_for_test("status-bar"),
        Some(ExclusiveZone::Reserve(38))
    );
    assert_eq!(
        ctrl.surface_last_span_edge_for_test("status-bar"),
        Some(true)
    );

    // Fullscreen modal & edge drawer layers/zones.
    assert_eq!(
        ctrl.surface_last_wayland_layer_for_test("luau-modal"),
        Some(WaylandLayer::Overlay)
    );
    assert_eq!(
        ctrl.surface_last_exclusive_zone_for_test("luau-modal"),
        Some(ExclusiveZone::Ignore)
    );
    assert_eq!(
        ctrl.surface_last_wayland_layer_for_test("quick-panel"),
        Some(WaylandLayer::Overlay)
    );
    assert_eq!(
        ctrl.surface_last_exclusive_zone_for_test("quick-panel"),
        Some(ExclusiveZone::None)
    );

    // 1. Hiding bar (`bar-off`) drops exclusive zone to `ExclusiveZone::None`.
    ctrl.set_bar_hidden(true, false);
    assert_eq!(
        ctrl.surface_last_exclusive_zone_for_test("status-bar"),
        Some(ExclusiveZone::None)
    );

    // 2. Showing bar restores `ExclusiveZone::Reserve(38)` (notch floor enabled by default on DP-1).
    ctrl.set_bar_hidden(false, false);
    assert_eq!(
        ctrl.surface_last_exclusive_zone_for_test("status-bar"),
        Some(ExclusiveZone::Reserve(38))
    );

    // 3. Disabling display cutout adaptation drops bar thickness back to 30px -> `Reserve(30)`.
    ctrl.runtime_settings()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .display_cutouts_enabled = false;
    ctrl.sync_all_surfaces(&hub.snapshot());
    assert_eq!(
        ctrl.surface_last_exclusive_zone_for_test("status-bar"),
        Some(ExclusiveZone::Reserve(30))
    );

    // 4. Switching to floating bar drops exclusive zone to `ExclusiveZone::None`.
    ctrl.set_bar_floating(true);
    assert_eq!(
        ctrl.surface_last_exclusive_zone_for_test("status-bar"),
        Some(ExclusiveZone::None)
    );

    // 5. Switching back to docked restores `ExclusiveZone::Reserve(30)`.
    ctrl.set_bar_floating(false);
    assert_eq!(
        ctrl.surface_last_exclusive_zone_for_test("status-bar"),
        Some(ExclusiveZone::Reserve(30))
    );

    // 6. Re-enabling display cutout adaptation raises bar thickness to 38px -> `Reserve(38)`.
    ctrl.runtime_settings()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .display_cutouts_enabled = true;
    ctrl.sync_all_surfaces(&hub.snapshot());
    assert_eq!(
        ctrl.surface_last_exclusive_zone_for_test("status-bar"),
        Some(ExclusiveZone::Reserve(38))
    );

    hub.stop();
}

#[test]
fn rune_display_conversion_handles_wayland_fractional_scale_and_non_wayland() {
    // 1. Valid Wayland display parts with fractional scale and native_bounds.
    let info = crate::output_info_from_wayland_parts(
        42,
        Some("DP-1"),
        (3840, 2160),
        1.5,
        [0.0, 0.0, 2560.0, 1440.0],
    );
    assert_eq!(
        info,
        OutputInfo {
            global_name: 42,
            connector_name: "DP-1".to_owned(),
            logical_width: 2560.0,
            logical_height: 1440.0,
            scale: 1.5,
        }
    );

    // 2. Fallback to physical_size / scale when native_bounds width/height are 0 or NaN.
    let fallback = crate::output_info_from_wayland_parts(
        7,
        Some("eDP-1"),
        (3840, 2160),
        2.0,
        [0.0, 0.0, 0.0, f64::NAN],
    );
    assert_eq!(fallback.logical_size(), (1920.0, 1080.0));
    assert_eq!(fallback.scale, 2.0);

    // 3. Empty or None connector name falls back to `"wl-output-{gid}"`.
    assert_eq!(
        crate::output_info_from_wayland_parts(
            9,
            None,
            (1920, 1080),
            1.0,
            [0.0, 0.0, 1920.0, 1080.0]
        )
        .connector_name,
        "wl-output-9"
    );
    assert_eq!(
        crate::output_info_from_wayland_parts(
            10,
            Some(""),
            (1920, 1080),
            1.0,
            [0.0, 0.0, 1920.0, 1080.0]
        )
        .connector_name,
        "wl-output-10"
    );

    // 4. Degenerate scale (<= 0, NaN, inf) clamps safely to 1.0.
    for bad_scale in [0.0, -2.0, f64::NAN, f64::INFINITY] {
        let clamped = crate::output_info_from_wayland_parts(
            11,
            Some("HDMI-A-1"),
            (1920, 1080),
            bad_scale,
            [0.0, 0.0, 0.0, 0.0],
        );
        assert_eq!(clamped.scale, 1.0);
        assert_eq!(clamped.logical_size(), (1920.0, 1080.0));
    }

    // 5. Headless / non-Wayland rune::Display without NativeDisplayId::Wayland returns None.
    let headless_display = rune::Display {
        id: None,
        name: Some("DP-1".to_owned()),
        position: (0, 0),
        size: (3840, 2160),
        scale: 1.5,
        primary: true,
    };
    assert!(crate::output_info_from_rune_display(&headless_display).is_none());
    assert!(
        crate::output_event_from_rune_display_event(&rune::DisplayEvent::Added(headless_display))
            .is_none()
    );
}

#[test]
fn shell_controller_live_syncs_bar_position_and_font_scale_onto_placement_size_and_exclusive_zone()
{
    let dir = tempfile::tempdir().expect("tempdir");
    let shell_json = dir.path().join("shell.json");
    let shell_toml = dir.path().join("shell.toml");
    let hub = runeshell_services::ServiceHub::with_explicit_paths(
        runeshell_services::ThemeSource::Bundled {
            id: "tokyo-night".to_owned(),
        },
        false,
        shell_json,
        shell_toml,
        dir.path().join("theme"),
    );

    let bar_component: Box<dyn crate::ShellComponent> = Box::new(StubComponent {
        spec: SurfaceSpec {
            id: "status-bar",
            namespace: "runeshell-bar",
            placement: SurfacePlacement::Bar {
                edge: ScreenEdge::Top,
                height: 30.0,
                floating_margin_x: 12.0,
                floating_margin_y: 8.0,
            },
            level: OverlayLevel::Status,
            keys: KeyPolicy::None,
            input: OverlayInput::All,
            visible_on_start: true,
            fit_height: false,
        },
    });
    let (_app, ctrl) =
        crate::ShellController::headless_for_test(hub.clone(), vec![bar_component], false);
    ctrl.handle_output_event(OutputChangeEvent::Added(OutputInfo {
        global_name: 21,
        connector_name: "DP-1".to_owned(),
        logical_width: 1920.0,
        logical_height: 1080.0,
        scale: 1.0,
    }));

    // 1. Live `config.bar.position`: Top -> Bottom -> Left -> Right -> Top.
    let cases = [
        (
            runeshell_services::BarPosition::Top,
            ScreenEdge::Top,
            (1920.0, 30.0),
            ExclusiveZone::Reserve(30),
        ),
        (
            runeshell_services::BarPosition::Bottom,
            ScreenEdge::Bottom,
            (1920.0, 30.0),
            ExclusiveZone::Reserve(30),
        ),
        (
            runeshell_services::BarPosition::Left,
            ScreenEdge::Left,
            (32.0, 1080.0),
            ExclusiveZone::Reserve(32),
        ),
        (
            runeshell_services::BarPosition::Right,
            ScreenEdge::Right,
            (32.0, 1080.0),
            ExclusiveZone::Reserve(32),
        ),
    ];
    for (pos, expected_edge, expected_size, expected_zone) in cases {
        let mut snap = hub.snapshot();
        snap.config.bar.position = pos;
        ctrl.sync_all_surfaces(&snap);
        assert_eq!(
            ctrl.surface_last_placement_for_test("status-bar"),
            Some(OverlayPlacement::Edge {
                edge: expected_edge,
                margin: 0.0,
                align: Align::Center,
                inset: 0.0,
            }),
            "bar placement must follow live config.bar.position = {pos:?}"
        );
        assert_eq!(
            ctrl.surface_last_size_for_test("status-bar"),
            Some(expected_size),
            "bar size must follow live config.bar.position = {pos:?}"
        );
        assert_eq!(
            ctrl.surface_last_exclusive_zone_for_test("status-bar"),
            Some(expected_zone),
            "bar exclusive_zone must follow live config.bar.position = {pos:?}"
        );
    }

    // 2. Live `style.font.base_size` scaling: 12 -> 18 (1.5x) -> 12 (1.0x) on Top and Left.
    let mut snap_scaled_top = hub.snapshot();
    snap_scaled_top.config.bar.position = runeshell_services::BarPosition::Top;
    snap_scaled_top.style.font.base_size = 18.0; // font_scale = 1.5 -> (30 * 1.5).round() = 45
    ctrl.sync_all_surfaces(&snap_scaled_top);
    assert_eq!(
        ctrl.surface_last_size_for_test("status-bar"),
        Some((1920.0, 45.0))
    );
    assert_eq!(
        ctrl.surface_last_exclusive_zone_for_test("status-bar"),
        Some(ExclusiveZone::Reserve(45))
    );

    let mut snap_scaled_left = snap_scaled_top.clone();
    snap_scaled_left.config.bar.position = runeshell_services::BarPosition::Left; // (32 * 1.5).round() = 48
    ctrl.sync_all_surfaces(&snap_scaled_left);
    assert_eq!(
        ctrl.surface_last_size_for_test("status-bar"),
        Some((48.0, 1080.0))
    );
    assert_eq!(
        ctrl.surface_last_exclusive_zone_for_test("status-bar"),
        Some(ExclusiveZone::Reserve(48))
    );

    // Shrinking font_size back to default 12px restores 30px on Top cleanly.
    let mut snap_restored = hub.snapshot();
    snap_restored.config.bar.position = runeshell_services::BarPosition::Top;
    snap_restored.style.font.base_size = 12.0;
    ctrl.sync_all_surfaces(&snap_restored);
    assert_eq!(
        ctrl.surface_last_size_for_test("status-bar"),
        Some((1920.0, 30.0))
    );
    assert_eq!(
        ctrl.surface_last_exclusive_zone_for_test("status-bar"),
        Some(ExclusiveZone::Reserve(30))
    );

    hub.stop();
}

#[test]
fn handle_output_event_deduplicates_added_without_reinvoking_bar_factory() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let dir = tempfile::tempdir().expect("tempdir");
    let hub = runeshell_services::ServiceHub::with_explicit_paths(
        runeshell_services::ThemeSource::Bundled {
            id: "tokyo-night".to_owned(),
        },
        false,
        dir.path().join("shell.json"),
        dir.path().join("shell.toml"),
        dir.path().join("theme"),
    );

    let factory_calls = Arc::new(AtomicUsize::new(0));
    let calls_clone = Arc::clone(&factory_calls);
    let (_app, ctrl) =
        crate::ShellController::headless_for_test_with_bar_factory(hub.clone(), move |_out| {
            calls_clone.fetch_add(1, Ordering::AcqRel);
            Box::new(StubComponent {
                spec: SurfaceSpec {
                    id: "status-bar",
                    namespace: "runeshell-bar",
                    placement: SurfacePlacement::Bar {
                        edge: ScreenEdge::Top,
                        height: 30.0,
                        floating_margin_x: 12.0,
                        floating_margin_y: 8.0,
                    },
                    level: OverlayLevel::Status,
                    keys: KeyPolicy::None,
                    input: OverlayInput::All,
                    visible_on_start: true,
                    fit_height: false,
                },
            })
        });

    let out = OutputInfo {
        global_name: 55,
        connector_name: "DP-2".to_owned(),
        logical_width: 2560.0,
        logical_height: 1440.0,
        scale: 1.0,
    };
    ctrl.handle_output_event(OutputChangeEvent::Added(out.clone()));
    assert_eq!(factory_calls.load(Ordering::Acquire), 1);
    assert_eq!(
        ctrl.surface_last_size_for_test("bar:55"),
        Some((2560.0, 30.0))
    );

    // Duplicate `Added` (e.g. startup seeding + `App::on_displays` race) must NOT re-invoke factory,
    // while still refreshing output geometry on the mounted bar.
    let updated_out = OutputInfo {
        logical_width: 1920.0,
        logical_height: 1080.0,
        ..out
    };
    ctrl.handle_output_event(OutputChangeEvent::Added(updated_out));
    assert_eq!(factory_calls.load(Ordering::Acquire), 1);
    assert_eq!(
        ctrl.surface_last_size_for_test("bar:55"),
        Some((1920.0, 30.0))
    );

    hub.stop();
}

#[test]
fn output_logical_size_accounts_for_scale_and_rotation() {
    assert_eq!(
        compute_output_logical_size(2560, 1440, 1, false),
        (2560.0, 1440.0)
    );
    assert_eq!(
        compute_output_logical_size(3840, 2160, 2, false),
        (1920.0, 1080.0)
    );
    assert_eq!(
        compute_output_logical_size(2560, 1440, 2, true),
        (720.0, 1280.0)
    );
    assert!(!is_rotated_90_or_270(wl_output::Transform::Normal));
    assert!(!is_rotated_90_or_270(wl_output::Transform::_180));
    assert!(is_rotated_90_or_270(wl_output::Transform::_90));
    assert!(is_rotated_90_or_270(wl_output::Transform::_270));
    assert!(is_rotated_90_or_270(wl_output::Transform::Flipped90));
    assert!(is_rotated_90_or_270(wl_output::Transform::Flipped270));
}

#[test]
fn bar_off_toggle_file_and_fullscreen_passthrough_behave_cleanly() {
    let dir = tempfile::tempdir().expect("tempdir");
    let toggle = dir.path().join("omarchy/toggles/bar-off");
    assert!(!is_bar_off_at(&toggle));

    set_bar_off_at(&toggle, true).expect("create bar-off");
    assert!(is_bar_off_at(&toggle));

    set_bar_off_at(&toggle, false).expect("remove bar-off");
    assert!(!is_bar_off_at(&toggle));

    // Fullscreen passthrough disables bar pointer input unless a bar drag is in progress.
    assert_eq!(
        effective_bar_input(OverlayInput::All, false, false),
        OverlayInput::All
    );
    assert_eq!(
        effective_bar_input(OverlayInput::All, true, false),
        OverlayInput::None
    );
    assert_eq!(
        effective_bar_input(OverlayInput::All, true, true),
        OverlayInput::All
    );
}

#[test]
fn parses_display_cutouts_json_formats_and_computes_notch_behavior() {
    let map_json = r#"{
        "eDP-1": { "height": 37, "width": 204, "edge": "top" },
        "DP-2": { "notch_height": 32, "notch_floor": 34 }
    }"#;
    let cutouts = DisplayCutouts::from_json(map_json).expect("parse map cutouts");
    assert_eq!(cutouts.len(), 2);
    assert_eq!(
        cutouts.effective_bar_size("eDP-1", BarEdge::Top, 26.0),
        37.0
    );
    assert_eq!(
        cutouts.effective_bar_size("eDP-1", BarEdge::Top, 42.0),
        42.0
    );
    assert_eq!(
        cutouts.effective_bar_size("eDP-1", BarEdge::Bottom, 26.0),
        26.0
    );
    assert_eq!(cutouts.effective_bar_size("DP-2", BarEdge::Top, 26.0), 34.0);
    assert!(cutouts.center_beside_right("eDP-1", BarEdge::Top, 26.0));
    assert!(!cutouts.center_beside_right("eDP-1", BarEdge::Bottom, 26.0));
    assert!(!cutouts.center_beside_right("HDMI-A-1", BarEdge::Top, 26.0));

    let wrapped_json = r#"{
        "cutouts": [
            { "connector": "eDP-1", "height": 38, "width": 180 },
            { "connector": "*", "height": 30 }
        ]
    }"#;
    let wrapped = DisplayCutouts::from_json(wrapped_json).expect("parse wrapped cutouts");
    assert_eq!(
        wrapped.effective_bar_size("eDP-1", BarEdge::Top, 26.0),
        38.0
    );
    // Wildcard fallback applies to unlisted connectors.
    assert_eq!(wrapped.effective_bar_size("DP-9", BarEdge::Top, 26.0), 30.0);
    assert!(wrapped.center_beside_right("DP-9", BarEdge::Top, 26.0));

    let shorthand = DisplayCutouts::from_json(r#"{ "eDP-1": 36 }"#).expect("shorthand");
    assert_eq!(
        shorthand.get("eDP-1"),
        Some(&NotchSpec {
            connector: "eDP-1".to_owned(),
            height: 36.0,
            width: 0.0,
            edge: BarEdge::Top,
            notch_floor: None,
        })
    );

    assert!(DisplayCutouts::from_json("not json").is_err());
    assert!(DisplayCutouts::from_json("42").is_err());
}

fn sample_tooltip(owner: &str, text: &str, x: f32) -> TooltipRequest {
    TooltipRequest {
        owner_id: owner.to_owned(),
        text: text.to_owned(),
        anchor_rect: LogicalRect {
            x,
            y: 0.0,
            width: 30.0,
            height: 30.0,
        },
        bar_edge: BarEdge::Top,
        bar_exclusive_zone: 30.0,
        is_panel: false,
        monitor_size: (1920.0, 1080.0),
        monitor_global_id: Some(7),
    }
}

#[test]
fn tooltip_state_machine_enforces_400ms_delay_0ms_warm_handoff_cooldown_and_100ms_watchdog() {
    let t0 = Instant::now();
    let mut sm = TooltipStateMachine::new();
    assert_eq!(sm.phase(), &TooltipPhase::Idle);

    // Initial hover schedules a 400ms reveal.
    let req_a = sample_tooltip("weather", "19°C Clear", 600.0);
    let cmd = sm.on_hover_enter(req_a.clone(), t0);
    assert_eq!(
        cmd,
        TooltipCommand::ScheduleTick(t0 + TOOLTIP_INITIAL_DELAY)
    );
    assert!(!sm.is_visible());

    // At 399ms, still pending.
    assert_eq!(
        sm.tick(t0 + Duration::from_millis(399)),
        TooltipCommand::Noop
    );
    assert!(!sm.is_visible());

    // At 400ms, tooltip reveals.
    let t_show = t0 + TOOLTIP_INITIAL_DELAY;
    assert_eq!(sm.tick(t_show), TooltipCommand::Show(req_a));
    assert!(sm.is_visible());

    // Hovering a neighbor widget directly while visible shows immediately (0ms warm handoff).
    let req_b = sample_tooltip("clock", "Toggle clock format", 720.0);
    let t_handoff = t_show + Duration::from_millis(20);
    assert_eq!(
        sm.on_hover_enter(req_b.clone(), t_handoff),
        TooltipCommand::Show(req_b)
    );

    // Watchdog heartbeat keeps the tooltip alive.
    let t_hb = t_handoff + Duration::from_millis(60);
    sm.on_hover_heartbeat("clock", t_hb);
    assert_eq!(
        sm.watchdog_tick(t_hb + Duration::from_millis(50), true),
        TooltipCommand::Noop
    );
    assert!(sm.is_visible());

    // Missing heartbeat past 100ms stale watchdog auto-hides into warm cooldown.
    let t_stale = t_hb + TOOLTIP_WATCHDOG_INTERVAL;
    assert_eq!(sm.watchdog_tick(t_stale, true), TooltipCommand::Hide);
    assert!(!sm.is_visible());
    assert!(sm.is_warm(t_stale + Duration::from_millis(200)));

    // Re-entering within the 400ms warm cooldown shows at 0ms.
    let req_c = sample_tooltip("elsewhen", "World Clock", 820.0);
    let t_reenter = t_stale + Duration::from_millis(350);
    assert_eq!(
        sm.on_hover_enter(req_c.clone(), t_reenter),
        TooltipCommand::Show(req_c)
    );

    // Leaving starts a fresh 400ms cooldown; at the exact boundary (`t == warm_until`) it expires
    // back to Idle with zero spin, and hovering again requires the full 400ms delay.
    let t_leave = t_reenter + Duration::from_millis(10);
    assert_eq!(sm.on_hover_leave("elsewhen", t_leave), TooltipCommand::Hide);
    let t_boundary = t_leave + TOOLTIP_WARM_WINDOW;
    assert!(sm.is_warm(t_boundary - Duration::from_millis(1)));
    assert!(!sm.is_warm(t_boundary));
    assert_eq!(sm.tick(t_boundary), TooltipCommand::Noop);
    assert_eq!(sm.phase(), &TooltipPhase::Idle);

    let req_d = sample_tooltip("network", "Ethernet Connected", 1400.0);
    assert_eq!(
        sm.on_hover_enter(req_d, t_boundary),
        TooltipCommand::ScheduleTick(t_boundary + TOOLTIP_INITIAL_DELAY)
    );

    // Verify headless TooltipManager wrapper works cleanly.
    let mgr = TooltipManager::headless();
    assert_eq!(
        mgr.hover_enter(sample_tooltip("power", "92%", 1500.0), t_boundary),
        TooltipCommand::ScheduleTick(t_boundary + TOOLTIP_INITIAL_DELAY)
    );
    assert!(matches!(
        mgr.tick(t_boundary + TOOLTIP_INITIAL_DELAY),
        TooltipCommand::Show(_)
    ));
    assert_eq!(
        mgr.dismiss(t_boundary + Duration::from_millis(500), false),
        TooltipCommand::Hide
    );
}

#[test]
fn tooltip_rect_offsets_6px_and_clamps_to_monitor_bounds() {
    let rect = compute_tooltip_rect(
        LogicalRect {
            x: 950.0,
            y: 0.0,
            width: 27.0,
            height: 26.0,
        },
        (120.0, 30.0),
        BarEdge::Top,
        (1920.0, 1080.0),
        TOOLTIP_OFFSET_PX,
    );
    assert_eq!(rect.y, 32.0); // 26 + 6
    assert_eq!(rect.x, 904.0); // round(950 + 13.5 - 60)

    // Left-edge clamping when widget sits near x = 0.
    let clamped_left = compute_tooltip_rect(
        LogicalRect {
            x: 4.0,
            y: 0.0,
            width: 27.0,
            height: 26.0,
        },
        (140.0, 30.0),
        BarEdge::Top,
        (1920.0, 1080.0),
        TOOLTIP_OFFSET_PX,
    );
    assert_eq!(clamped_left.x, 6.0);

    // Bottom bar places tooltip 6px above the bar.
    let bottom = compute_tooltip_rect(
        LogicalRect {
            x: 500.0,
            y: 1054.0,
            width: 27.0,
            height: 26.0,
        },
        (100.0, 30.0),
        BarEdge::Bottom,
        (1920.0, 1080.0),
        TOOLTIP_OFFSET_PX,
    );
    assert_eq!(bottom.y, 1018.0); // 1054 - 6 - 30
}

#[test]
fn popup_coordinator_enforces_single_active_popup_anchor_clamping_focus_priming_and_cycling() {
    let t0 = Instant::now();
    let mut coord = PopupCoordinator::new();

    // Register hit-tested bar widgets in the `Right` section.
    coord.register_bar_target(BarHitTarget {
        owner_id: "media".to_owned(),
        section: BarSection::Right,
        order: 0,
        rect: LogicalRect {
            x: 1500.0,
            y: 0.0,
            width: 120.0,
            height: 26.0,
        },
        monitor_global_id: Some(10),
        has_panel: true,
    });
    coord.register_bar_target(BarHitTarget {
        owner_id: "network".to_owned(),
        section: BarSection::Right,
        order: 1,
        rect: LogicalRect {
            x: 1625.0,
            y: 0.0,
            width: 27.0,
            height: 26.0,
        },
        monitor_global_id: Some(10),
        has_panel: true,
    });
    coord.register_bar_target(BarHitTarget {
        owner_id: "power".to_owned(),
        section: BarSection::Right,
        order: 2,
        rect: LogicalRect {
            x: 1860.0,
            y: 0.0,
            width: 27.0,
            height: 26.0,
        },
        monitor_global_id: Some(10),
        has_panel: true,
    });

    // Open a KeyboardPanel anchored near the far-right edge -> clamps within monitor - gaps_out.
    let power_panel = KeyboardPanelSpec {
        owner_id: "power".to_owned(),
        namespace: "runeshell-panel-power".to_owned(),
        section: BarSection::Right,
        anchor_rect: LogicalRect {
            x: 1860.0,
            y: 0.0,
            width: 27.0,
            height: 26.0,
        },
        card_size: (380.0, 320.0),
        bar_edge: BarEdge::Top,
        bar_thickness: 26.0,
        gaps_out: 10.0,
        monitor_size: (1920.0, 1080.0),
        monitor_global_id: Some(10),
        focus_prime_duration: FOCUS_PRIME_DURATION,
    };
    let card_rect = power_panel.card_rect();
    assert_eq!(card_rect.x, 1920.0 - 380.0 - 10.0); // 1530.0
    assert_eq!(card_rect.y, 36.0); // 26 + 10

    let opened = coord.request_popout(PopoutKind::KeyboardPanel(power_panel), true, t0);
    assert!(matches!(opened, PopoutTransition::Opened { .. }));
    assert_eq!(coord.active_popout_owner(), Some("power"));

    // Focus priming starts Exclusive for 75ms, then transitions to OnDemand.
    assert_eq!(
        coord.active().expect("active").active_key_policy(),
        KeyPolicy::Exclusive
    );
    assert!(!coord.advance_focus_prime(t0 + Duration::from_millis(74)));
    assert!(coord.advance_focus_prime(t0 + FOCUS_PRIME_DURATION));
    assert_eq!(
        coord.active().expect("active").focus_phase,
        FocusPrimePhase::OnDemand
    );
    assert_eq!(
        coord.active().expect("active").active_key_policy(),
        KeyPolicy::OnDemand
    );

    // Single-click backdrop routing: inside card vs another bar widget vs outside.
    assert_eq!(
        coord.handle_backdrop_click(1600.0, 100.0),
        BackdropClickOutcome::InsideCard
    );
    assert_eq!(
        coord.handle_backdrop_click(1635.0, 12.0),
        BackdropClickOutcome::ForwardToBarWidget {
            target_owner_id: "network".to_owned(),
            target_rect: LogicalRect {
                x: 1625.0,
                y: 0.0,
                width: 27.0,
                height: 26.0,
            },
            point: (1635.0, 12.0),
        }
    );
    // Clicking the active owner's own bar button dismisses (toggles off).
    assert_eq!(
        coord.handle_backdrop_click(1870.0, 12.0),
        BackdropClickOutcome::Dismiss
    );
    // Clicking empty desktop dismisses.
    assert_eq!(
        coord.handle_backdrop_click(400.0, 400.0),
        BackdropClickOutcome::Dismiss
    );

    // Tab / Shift+Tab cycles panels within `BarSection::Right`.
    assert_eq!(
        coord
            .cycle_same_section_panel(true)
            .map(|t| t.owner_id.as_str()),
        Some("media")
    );
    assert_eq!(
        coord
            .cycle_same_section_panel(false)
            .map(|t| t.owner_id.as_str()),
        Some("network")
    );

    // Multi-monitor dismiss helper excludes monitor 10 and selects all secondary outputs.
    let mut outputs = BTreeMap::new();
    outputs.insert(
        10,
        OutputInfo {
            global_name: 10,
            connector_name: "DP-1".to_owned(),
            logical_width: 1920.0,
            logical_height: 1080.0,
            scale: 1.0,
        },
    );
    outputs.insert(
        11,
        OutputInfo {
            global_name: 11,
            connector_name: "HDMI-A-1".to_owned(),
            logical_width: 2560.0,
            logical_height: 1440.0,
            scale: 1.0,
        },
    );
    let secondary = coord.secondary_dismiss_monitors(&outputs);
    assert_eq!(secondary.len(), 1);
    assert_eq!(secondary[0].global_name, 11);

    // Opening another popup replaces the active one (single-active-popup invariant).
    let media_card = PopupCardSpec {
        owner_id: "media".to_owned(),
        namespace: "runeshell-popup-media".to_owned(),
        section: BarSection::Right,
        anchor_rect: LogicalRect {
            x: 1500.0,
            y: 0.0,
            width: 120.0,
            height: 26.0,
        },
        size: (320.0, 220.0),
        max_height: Some(420.0),
        bar_edge: BarEdge::Top,
        bar_thickness: 26.0,
        gaps_out: 8.0,
        monitor_size: (1920.0, 1080.0),
        monitor_global_id: Some(10),
        fit_height: true,
        outside_click_dismiss: true,
    };
    let replaced = coord.request_popout(PopoutKind::Card(media_card.clone()), true, t0);
    assert!(matches!(
        replaced,
        PopoutTransition::Replaced {
            ref previous_owner,
            ..
        } if previous_owner == "power"
    ));
    assert_eq!(coord.active_popout_owner(), Some("media"));

    // Requesting the same owner again with `toggle_if_same = true` closes it.
    let toggled_off = coord.request_popout(PopoutKind::Card(media_card), true, t0);
    assert_eq!(
        toggled_off,
        PopoutTransition::ToggledOff {
            previous_owner: "media".to_owned(),
        }
    );
    assert_eq!(coord.active_popout_owner(), None);

    // Verify popup clamping on left edge & vertical bar.
    let left_clamped = compute_popup_rect(
        LogicalRect {
            x: 10.0,
            y: 0.0,
            width: 27.0,
            height: 26.0,
        },
        (300.0, 200.0),
        BarEdge::Top,
        26.0,
        12.0,
        (1920.0, 1080.0),
    );
    assert_eq!(left_clamped.x, 12.0);
    assert_eq!(left_clamped.y, 38.0);

    // Verify HUD overlay options target explicit Wayland output global & input mode.
    let hud = HudOverlaySpec {
        id: "key-visualizer".to_owned(),
        namespace: "runeshell-key-visualizer",
        monitor_global_id: Some(11),
        monitor_size: (2560.0, 1440.0),
        initial_input: OverlayInput::None,
        level: OverlayLevel::AboveStatus,
    };
    let hud_opts = hud.overlay_options();
    assert_eq!(
        hud_opts.display,
        DisplayTarget::Native(NativeDisplayId::Wayland(11))
    );
    assert_eq!(hud_opts.input, OverlayInput::None);
    assert_eq!(hud_opts.keys, KeyPolicy::None);
    assert_eq!(display_target_for_output(None), DisplayTarget::Primary);
}

#[test]
fn replacing_or_closing_keyboard_panel_within_75ms_cancels_old_prime_and_restarts_for_replacement()
{
    let t0 = Instant::now();
    let mut coord = PopupCoordinator::new();

    let make_panel = |owner: &str, monitor_global_id: Option<u32>| KeyboardPanelSpec {
        owner_id: owner.to_owned(),
        namespace: format!("runeshell-panel-{owner}"),
        section: BarSection::Right,
        anchor_rect: LogicalRect {
            x: 1600.0,
            y: 0.0,
            width: 27.0,
            height: 26.0,
        },
        card_size: (360.0, 300.0),
        bar_edge: BarEdge::Top,
        bar_thickness: 26.0,
        gaps_out: 8.0,
        monitor_size: (1920.0, 1080.0),
        monitor_global_id,
        focus_prime_duration: FOCUS_PRIME_DURATION,
    };

    // Open panel A at t0 (priming Exclusive until t0 + 75ms).
    let _ = coord.request_popout(
        PopoutKind::KeyboardPanel(make_panel("clock", Some(10))),
        true,
        t0,
    );
    assert_eq!(
        coord.active().expect("clock active").active_key_policy(),
        KeyPolicy::Exclusive
    );

    // Replace with panel B at t0 + 40ms (still inside A's 75ms window).
    let t_replace = t0 + Duration::from_millis(40);
    let replaced = coord.request_popout(
        PopoutKind::KeyboardPanel(make_panel("weather", Some(10))),
        true,
        t_replace,
    );
    assert!(matches!(
        replaced,
        PopoutTransition::Replaced {
            ref previous_owner,
            ..
        } if previous_owner == "clock"
    ));

    // At t0 + 75ms (A's old deadline), B must STILL be Exclusive because B's deadline is t0 + 115ms!
    assert!(!coord.advance_focus_prime(t0 + FOCUS_PRIME_DURATION));
    assert_eq!(
        coord.active().expect("weather active").active_key_policy(),
        KeyPolicy::Exclusive
    );

    // At t_replace + 74ms, B is still Exclusive.
    assert!(!coord.advance_focus_prime(t_replace + Duration::from_millis(74)));
    assert_eq!(
        coord.active().expect("weather active").active_key_policy(),
        KeyPolicy::Exclusive
    );

    // At t_replace + 75ms, B transitions to OnDemand.
    assert!(coord.advance_focus_prime(t_replace + FOCUS_PRIME_DURATION));
    assert_eq!(
        coord.active().expect("weather active").active_key_policy(),
        KeyPolicy::OnDemand
    );

    // Closing a panel within its 75ms window cancels priming cleanly (advance returns false).
    let t_open_c = t_replace + Duration::from_millis(200);
    let _ = coord.request_popout(
        PopoutKind::KeyboardPanel(make_panel("network", Some(10))),
        true,
        t_open_c,
    );
    assert_eq!(
        coord.active().expect("network active").active_key_policy(),
        KeyPolicy::Exclusive
    );
    assert!(coord.dismiss_for_monitor(99).is_none());
    assert!(coord.dismiss_for_monitor(10).is_some());
    assert!(coord.active().is_none());
    assert!(!coord.advance_focus_prime(t_open_c + FOCUS_PRIME_DURATION));
}

#[test]
fn secondary_dismiss_monitors_returns_empty_when_active_monitor_global_id_is_none() {
    let t0 = Instant::now();
    let mut coord = PopupCoordinator::new();

    let mut outputs = BTreeMap::new();
    outputs.insert(
        10,
        OutputInfo {
            global_name: 10,
            connector_name: "DP-1".to_owned(),
            logical_width: 1920.0,
            logical_height: 1080.0,
            scale: 1.0,
        },
    );
    outputs.insert(
        11,
        OutputInfo {
            global_name: 11,
            connector_name: "HDMI-A-1".to_owned(),
            logical_width: 2560.0,
            logical_height: 1440.0,
            scale: 1.0,
        },
    );

    let panel_without_gid = KeyboardPanelSpec {
        owner_id: "clock".to_owned(),
        namespace: "runeshell-panel-clock".to_owned(),
        section: BarSection::Center,
        anchor_rect: LogicalRect {
            x: 900.0,
            y: 0.0,
            width: 120.0,
            height: 26.0,
        },
        card_size: (560.0, 420.0),
        bar_edge: BarEdge::Top,
        bar_thickness: 26.0,
        gaps_out: 8.0,
        monitor_size: (1920.0, 1080.0),
        monitor_global_id: None,
        focus_prime_duration: FOCUS_PRIME_DURATION,
    };
    let _ = coord.request_popout(PopoutKind::KeyboardPanel(panel_without_gid), true, t0);

    // Must NOT return any monitor when the active panel's output is unknown (`None`), otherwise
    // a fullscreen dismiss overlay would cover the active panel itself.
    assert!(coord.secondary_dismiss_monitors(&outputs).is_empty());
}

struct StubComponent {
    spec: crate::surface::SurfaceSpec,
}

impl crate::surface::ShellComponent for StubComponent {
    fn spec(&self) -> crate::surface::SurfaceSpec {
        self.spec
    }

    fn view(
        &self,
        _ctx: &crate::surface::SurfaceContext,
        _cx: &mut rune::Cx<crate::surface::SurfaceHost>,
    ) -> rune::El {
        rune::el()
    }
}

#[test]
fn shell_controller_enforces_launcher_and_popout_mutual_exclusion_and_ipc_routing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let hub = runeshell_services::ServiceHub::with_explicit_paths(
        runeshell_services::ThemeSource::Bundled {
            id: "tokyo-night".to_owned(),
        },
        false,
        dir.path().join("shell.json"),
        dir.path().join("shell.toml"),
        dir.path().join("theme"),
    );

    let bar_stub = Box::new(StubComponent {
        spec: crate::surface::SurfaceSpec {
            id: "status-bar",
            namespace: "runeshell-bar",
            placement: SurfacePlacement::Bar {
                edge: ScreenEdge::Top,
                height: 26.0,
                floating_margin_x: 8.0,
                floating_margin_y: 6.0,
            },
            level: OverlayLevel::Status,
            keys: KeyPolicy::None,
            input: OverlayInput::All,
            visible_on_start: true,
            fit_height: false,
        },
    });
    let panel_stub = Box::new(StubComponent {
        spec: crate::surface::SurfaceSpec {
            id: "quick-panel",
            namespace: "runeshell-panel",
            placement: SurfacePlacement::Edge {
                edge: ScreenEdge::Top,
                margin: 34.0,
                align: Align::End,
                inset: 12.0,
                size: (320.0, 360.0),
            },
            level: OverlayLevel::AboveStatus,
            keys: KeyPolicy::OnDemand,
            input: OverlayInput::All,
            visible_on_start: false,
            fit_height: true,
        },
    });

    let (_app, ctrl) =
        crate::ShellController::headless_for_test(hub.clone(), vec![bar_stub, panel_stub], true);

    // Embedded launcher is mounted uniformly alongside component surfaces.
    let ids: Vec<String> = ctrl.summaries().into_iter().map(|s| s.id).collect();
    assert!(ids.iter().any(|id| id == crate::LAUNCHER_SURFACE_ID));
    assert!(ids.iter().any(|id| id == "status-bar"));
    assert!(ids.iter().any(|id| id == "quick-panel"));
    assert!(!ctrl.is_launcher_visible());

    // Top inset tracks mounted bar height (26.0) + default Hyprland gaps_out (8.0) = 34.0.
    let snap = hub.snapshot();
    assert_eq!(ctrl.compute_launcher_top_inset(&snap), 34.0);

    // 1. Show `quick-panel` + open a popout; then open `launcher` -> both MUST dismiss!
    assert!(
        ctrl.set_surface_visible("quick-panel", true)
            .expect("show quick-panel")
    );
    ctrl.execute_action_for_test(crate::ShellAction::RequestPopout {
        owner_id: "omarchy.clock".to_owned(),
        anchor_rect: [900.0, 0.0, 80.0, 26.0],
        monitor_global_id: None,
    });
    assert!(ctrl.visible_set().contains("quick-panel"));
    assert_eq!(ctrl.active_popout_owner().as_deref(), Some("omarchy.clock"));
    assert_eq!(
        ctrl.effective_active_popout_owner().as_deref(),
        Some("omarchy.clock")
    );

    let toggle_resp = ctrl.dispatch_ipc_for_test(runeshell_ipc::Request::Toggle {
        id: crate::LAUNCHER_SURFACE_ID.to_owned(),
    });
    assert!(matches!(toggle_resp, runeshell_ipc::Response::Ok { .. }));
    assert!(ctrl.is_launcher_visible());
    assert!(ctrl.visible_set().contains(crate::LAUNCHER_SURFACE_ID));
    assert_eq!(
        ctrl.effective_active_popout_owner().as_deref(),
        Some(crate::LAUNCHER_SURFACE_ID),
        "StatusBar must highlight launcher trigger while embedded launcher is open"
    );
    assert!(
        !ctrl.visible_set().contains("quick-panel"),
        "opening launcher must close quick-panel"
    );
    assert_eq!(
        ctrl.active_popout_owner(),
        None,
        "opening launcher must dismiss active popout"
    );
    // StatusBar must remain untouched and visible.
    assert!(ctrl.visible_set().contains("status-bar"));

    // 2. Opening `quick-panel` while launcher is visible MUST close launcher first!
    ctrl.set_surface_visible("quick-panel", true)
        .expect("re-show quick-panel");
    assert!(!ctrl.is_launcher_visible());
    assert!(ctrl.visible_set().contains("quick-panel"));

    // 3. Open launcher via `call launcher summon apps`, then RequestPopout -> closes launcher!
    let summon_resp = ctrl.dispatch_ipc_for_test(runeshell_ipc::Request::Dispatch {
        target: crate::LAUNCHER_SURFACE_ID.to_owned(),
        action: "summon".to_owned(),
        args: vec!["apps".to_owned()],
    });
    assert!(matches!(summon_resp, runeshell_ipc::Response::Ok { .. }));
    assert!(ctrl.is_launcher_visible());
    assert!(!ctrl.visible_set().contains("quick-panel"));

    ctrl.execute_action_for_test(crate::ShellAction::RequestPopout {
        owner_id: "omarchy.weather".to_owned(),
        anchor_rect: [640.0, 0.0, 27.0, 26.0],
        monitor_global_id: None,
    });
    assert!(
        !ctrl.is_launcher_visible(),
        "opening a bar popout must close launcher first"
    );
    assert_eq!(
        ctrl.active_popout_owner().as_deref(),
        Some("omarchy.weather")
    );

    // 4. `call shell toggle-launcher` toggles in-process and closes the weather popout.
    let shell_toggle = ctrl.dispatch_ipc_for_test(runeshell_ipc::Request::Dispatch {
        target: "shell".to_owned(),
        action: "toggle-launcher".to_owned(),
        args: vec!["root".to_owned()],
    });
    assert!(matches!(shell_toggle, runeshell_ipc::Response::Ok { .. }));
    assert!(ctrl.is_launcher_visible());
    assert_eq!(ctrl.active_popout_owner(), None);

    // 5. `call launcher close` hides cleanly.
    let close_resp = ctrl.dispatch_ipc_for_test(runeshell_ipc::Request::Dispatch {
        target: crate::LAUNCHER_SURFACE_ID.to_owned(),
        action: "close".to_owned(),
        args: Vec::new(),
    });
    assert!(matches!(close_resp, runeshell_ipc::Response::Ok { .. }));
    assert!(!ctrl.is_launcher_visible());
    assert_eq!(ctrl.effective_active_popout_owner(), None);
}

#[test]
fn shell_controller_settings_host_persists_placed_unplaced_extensions_style_and_runtime_toggles() {
    use startmenu_app::settings::ShellSettingsHost;

    let dir = tempfile::tempdir().expect("tempdir");
    let shell_json = dir.path().join("shell.json");
    let shell_toml = dir.path().join("shell.toml");
    let theme_dir = dir.path().join("theme");
    let pins_file = dir.path().join("pins.toml");

    let mut initial_cfg = runeshell_services::ShellConfig::default();
    initial_cfg
        .bar
        .layout
        .center
        .push(runeshell_services::WidgetEntry::new("omarchy.clock"));
    initial_cfg
        .save_atomic(&shell_json)
        .expect("write initial shell.json");

    let hub = runeshell_services::ServiceHub::with_explicit_paths(
        runeshell_services::ThemeSource::Bundled {
            id: "tokyo-night".to_owned(),
        },
        false,
        shell_json.clone(),
        shell_toml.clone(),
        theme_dir,
    );
    let cutouts = DisplayCutouts::from_json(r#"{ "eDP-1": { "height": 38, "edge": "top" } }"#)
        .expect("parse cutouts");

    let (_app, ctrl) = crate::ShellController::headless_for_test_with_cutouts(
        hub.clone(),
        Vec::new(),
        true,
        cutouts,
    );

    let mut omarchy_paths = startmenu_omarchy::OmarchyPaths::discover();
    omarchy_paths.pins_file = pins_file;

    let host = crate::ShellControllerSettingsHost::new(
        std::sync::Arc::downgrade(&ctrl),
        hub.clone(),
        None,
        ctrl.runtime_settings(),
        "/tmp/test.sock".to_owned(),
    )
    .with_config_paths(shell_json.clone(), shell_toml.clone())
    .with_omarchy_paths(omarchy_paths);

    // 1. Persists shell.toml style overrides to the explicit TempDir path.
    let mut style = host.shell_style();
    style.font.base_size = 16.0;
    style.popups.border_width = Some(3);
    host.update_shell_style(style).expect("update shell style");
    let reloaded_style =
        runeshell_services::ShellStyleConfig::load_from_path(&shell_toml).expect("read shell.toml");
    assert_eq!(reloaded_style.font.base_size, 16.0);
    assert_eq!(reloaded_style.popups.border_width, Some(3));

    // 2. Persists inline settings for BOTH a placed widget (`omarchy.clock`) AND an unplaced
    //    extension (`omarchy.elsewhen`) without silently dropping unplaced edits!
    host.update_extension_setting("omarchy.clock", "format", serde_json::json!("HH:mm:ss"))
        .expect("update placed extension");
    host.update_extension_setting("omarchy.elsewhen", "hour24", serde_json::json!(false))
        .expect("update unplaced extension");

    let reloaded_cfg =
        runeshell_services::ShellConfig::load_from_path(&shell_json).expect("read shell.json");
    assert_eq!(
        reloaded_cfg
            .bar
            .layout
            .find_entry("omarchy.clock")
            .and_then(|(_, e)| e.get("format")),
        Some(&serde_json::json!("HH:mm:ss"))
    );
    let listed = host.list_extensions();
    let clock_ext = listed
        .iter()
        .find(|e| e.id == "omarchy.clock")
        .expect("clock ext");
    assert_eq!(
        clock_ext.values.get("format"),
        Some(&serde_json::json!("HH:mm:ss"))
    );
    let elsewhen_ext = listed
        .iter()
        .find(|e| e.id == "omarchy.elsewhen")
        .expect("elsewhen ext");
    assert_eq!(
        elsewhen_ext.values.get("hour24"),
        Some(&serde_json::json!(false))
    );

    // 3. `set_extension_enabled` persists `disabledPlugins` to the explicit TempDir `shell.json`.
    host.set_extension_enabled("omarchy.elsewhen", false)
        .expect("disable extension");
    let after_disable =
        runeshell_services::ShellConfig::load_from_path(&shell_json).expect("read shell.json");
    assert!(after_disable.is_plugin_disabled("omarchy.elsewhen"));

    // 4. RuntimeShellSettings propagate into ShellController placement & fullscreen passthrough!
    let base_bar = SurfacePlacement::Bar {
        edge: ScreenEdge::Top,
        height: 26.0,
        floating_margin_x: 8.0,
        floating_margin_y: 6.0,
    };
    // With display cutouts enabled (default), eDP-1 bar height is raised to 38px.
    let with_cutout = ctrl.adjusted_placement(base_bar, Some("eDP-1"));
    assert_eq!(
        with_cutout,
        SurfacePlacement::Bar {
            edge: ScreenEdge::Top,
            height: 38.0,
            floating_margin_x: 10.0,
            floating_margin_y: 8.0,
        }
    );

    // Disabling display cutouts & changing floating margins takes effect immediately!
    host.set_display_cutouts_enabled(false)
        .expect("disable cutouts");
    host.set_floating_bar(true, 20.0, 14.0)
        .expect("set floating margins");
    let adjusted_no_cutout = ctrl.adjusted_placement(base_bar, Some("eDP-1"));
    assert_eq!(
        adjusted_no_cutout,
        SurfacePlacement::Bar {
            edge: ScreenEdge::Top,
            height: 26.0,
            floating_margin_x: 20.0,
            floating_margin_y: 14.0,
        }
    );
    assert!(ctrl.is_bar_floating());

    // Fullscreen passthrough honors `RuntimeShellSettings::fullscreen_passthrough`.
    ctrl.set_monitor_fullscreen("eDP-1", true);
    assert_eq!(
        ctrl.effective_bar_input_for_monitor(OverlayInput::All, Some("eDP-1")),
        OverlayInput::None
    );
    host.set_fullscreen_passthrough(false)
        .expect("disable fullscreen passthrough");
    assert_eq!(
        ctrl.effective_bar_input_for_monitor(OverlayInput::All, Some("eDP-1")),
        OverlayInput::All
    );

    // Launcher custom top inset overrides automatic bar+gaps_out calculation.
    host.set_launcher_top_inset(false, 48.0)
        .expect("set custom top inset");
    assert_eq!(ctrl.compute_launcher_top_inset(&hub.snapshot()), 48.0);
}

#[test]
fn converts_hyprland_geometry_clients_monitor_blocks_and_luau_extension_summaries() {
    let geom = runeshell_services::HyprlandGeometry {
        corner_radius: 4.0,
        gaps_out: 10.0,
        animations_enabled: true,
        active_border: Some("ff3ee0e8 fff2751a 45deg".to_owned()),
        active_border_size: Some(2),
    };
    let border = crate::hyprland_border_from_geometry(&geom).expect("converted border");
    assert_eq!(border.gradient.as_deref(), Some("ff3ee0e8 fff2751a 45deg"));
    assert_eq!(border.border_size, Some(2));

    let clients = vec![
        runeshell_services::HyprlandClientInfo {
            address: "0x111".to_owned(),
            mapped: true,
            hidden: false,
            at: (0, 0),
            size: (800, 600),
            workspace_id: 2,
            workspace_name: "2".to_owned(),
            floating: false,
            monitor: 0,
            class: "ghostty".to_owned(),
            title: "runeshell".to_owned(),
            initial_class: "ghostty".to_owned(),
            initial_title: "ghostty".to_owned(),
            pid: 100,
            pinned: false,
            fullscreen: 0,
            fullscreen_client: 0,
        },
        runeshell_services::HyprlandClientInfo {
            address: "0x222".to_owned(),
            mapped: false,
            hidden: false,
            at: (0, 0),
            size: (800, 600),
            workspace_id: 1,
            workspace_name: "1".to_owned(),
            floating: false,
            monitor: 0,
            class: "hidden".to_owned(),
            title: "hidden".to_owned(),
            initial_class: "hidden".to_owned(),
            initial_title: "hidden".to_owned(),
            pid: 101,
            pinned: false,
            fullscreen: 0,
            fullscreen_client: 0,
        },
    ];
    let open = crate::convert_hyprland_clients_to_open_windows(&clients);
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].address, "0x111");
    assert_eq!(open[0].workspace, "2");

    let blocks = crate::parse_monitor_workspace_blocks("0\tDP-1\n# comment\n1\tHDMI-A-1\n");
    assert_eq!(
        blocks,
        vec![
            ("0".to_owned(), "DP-1".to_owned()),
            ("1".to_owned(), "HDMI-A-1".to_owned()),
        ]
    );

    // Verify Luau ExtensionSummary -> ExtensionSettingsDescriptor conversion merges inline overrides.
    let mut defaults = serde_json::Map::new();
    defaults.insert("format".to_owned(), serde_json::json!("HH:mm"));
    let summary = runeshell_luau::ExtensionSummary {
        id: "omarchy.clock".to_owned(),
        manifest: runeshell_luau::ExtensionManifest {
            id: "omarchy.clock".to_owned(),
            name: "Clock".to_owned(),
            version: "1.2.0".to_owned(),
            description: "Bar clock".to_owned(),
            entry: "init.luau".to_owned(),
            kinds: vec![runeshell_luau::ExtensionKind::BarWidget],
            capabilities: Vec::new(),
            defaults,
            settings_schema: vec![runeshell_luau::SettingFieldSchema {
                key: "format".to_owned(),
                label: "Format".to_owned(),
                description: None,
                section: None,
                kind: runeshell_luau::SettingFieldKind::String {
                    placeholder: None,
                    secret: false,
                },
            }],
            modal: None,
        },
        source: runeshell_luau::ManifestSource::Bundled,
        dir: std::path::PathBuf::from("/tmp/clock"),
        status: runeshell_luau::ExtensionStatus::Active,
        diagnostics: runeshell_luau::ExtensionDiagnostics::default(),
    };
    let mut cfg = runeshell_services::ShellConfig::default();
    let mut entry = runeshell_services::WidgetEntry::new("omarchy.clock");
    entry
        .settings
        .insert("format".to_owned(), serde_json::json!("dddd HH:mm"));
    cfg.bar.layout.center.push(entry);

    let desc = crate::convert_luau_extension_summary(&summary, &cfg);
    assert_eq!(desc.id, "omarchy.clock");
    assert_eq!(desc.schema.len(), 1);
    assert_eq!(
        desc.values.get("format"),
        Some(&serde_json::json!("dddd HH:mm"))
    );
}

#[test]
fn real_host_bridge_wires_config_theme_tz_ui_timers_fs_and_launcher_service() {
    use runeshell_luau::{
        HostBridge, OverlayInputMode, ServiceDomain, TimerSpec, UiCommand, XdgPaths,
    };

    let dir = tempfile::tempdir().expect("tempdir");
    let shell_json = dir.path().join("shell.json");
    let shell_toml = dir.path().join("shell.toml");
    let theme_dir = dir.path().join("theme");

    let mut initial_cfg = runeshell_services::ShellConfig::default();
    initial_cfg
        .bar
        .layout
        .center
        .push(runeshell_services::WidgetEntry::new("omarchy.clock"));
    initial_cfg
        .save_atomic(&shell_json)
        .expect("write shell.json");

    let hub = runeshell_services::ServiceHub::with_explicit_paths(
        runeshell_services::ThemeSource::Bundled {
            id: "tokyo-night".to_owned(),
        },
        false,
        shell_json.clone(),
        shell_toml,
        theme_dir,
    );

    let panel_stub = Box::new(StubComponent {
        spec: crate::surface::SurfaceSpec {
            id: crate::LUAU_PANEL_SURFACE_ID,
            namespace: "runeshell-luau-panel",
            placement: SurfacePlacement::FullScreen,
            level: OverlayLevel::AboveStatus,
            keys: KeyPolicy::OnDemand,
            input: OverlayInput::All,
            visible_on_start: false,
            fit_height: false,
        },
    });
    let hud_stub = Box::new(StubComponent {
        spec: crate::surface::SurfaceSpec {
            id: crate::LUAU_HUD_SURFACE_ID,
            namespace: "runeshell-luau-hud",
            placement: SurfacePlacement::FullScreen,
            level: OverlayLevel::AboveStatus,
            keys: KeyPolicy::None,
            input: OverlayInput::None,
            visible_on_start: true,
            fit_height: false,
        },
    });

    let (_app, ctrl) =
        crate::ShellController::headless_for_test(hub.clone(), vec![panel_stub, hud_stub], true);

    let bridge = std::sync::Arc::new(
        crate::RealHostBridge::new(hub.clone())
            .with_shell_json_path(shell_json.clone())
            .with_xdg_paths(XdgPaths {
                home: dir.path().display().to_string(),
                config_home: dir.path().join("config").display().to_string(),
                state_home: dir.path().join("state").display().to_string(),
                cache_home: dir.path().join("cache").display().to_string(),
                data_home: dir.path().join("data").display().to_string(),
                runtime_dir: Some(dir.path().join("runtime").display().to_string()),
            }),
    );
    bridge.attach_controller(std::sync::Arc::downgrade(&ctrl));

    // 1. Theme tokens include all required keys expected by `.luau` extensions.
    let tokens = bridge.theme_tokens().expect("theme tokens");
    for key in [
        "accent", "bar.bg", "bar.fg", "popup.bg", "popup.fg", "urgent", "is_light", "name", "id",
    ] {
        assert!(
            tokens.get(key).is_some(),
            "missing theme token key `{key}` in {tokens}"
        );
    }

    // 2. config_update_self persists both placed (`omarchy.clock`) and unplaced (`omarchy.weather`).
    let updated_clock = bridge
        .config_update_self("omarchy.clock", serde_json::json!({ "format": "HH:mm" }))
        .expect("update placed clock");
    assert_eq!(
        updated_clock.get("format"),
        Some(&serde_json::json!("HH:mm"))
    );
    let updated_weather = bridge
        .config_update_self("omarchy.weather", serde_json::json!({ "unit": "metric" }))
        .expect("update unplaced weather");
    assert_eq!(
        updated_weather.get("unit"),
        Some(&serde_json::json!("metric"))
    );
    let weather_read = bridge.config_get("omarchy.weather").expect("get weather");
    assert_eq!(weather_read.get("unit"), Some(&serde_json::json!("metric")));

    // 3. `ui_command` controls Luau panel popout, HUD overlay visibility/input mode, & clipboard.
    let open_res = bridge
        .ui_command(
            "omarchy.clock",
            UiCommand::TogglePanel {
                panel_id: Some("omarchy.clock".to_owned()),
                monitor: None,
            },
        )
        .expect("toggle panel open");
    assert_eq!(open_res.get("open"), Some(&serde_json::json!(true)));
    assert_eq!(ctrl.active_popout_owner().as_deref(), Some("omarchy.clock"));
    assert!(ctrl.visible_set().contains(crate::LUAU_PANEL_SURFACE_ID));

    let close_res = bridge
        .ui_command(
            "omarchy.clock",
            UiCommand::TogglePanel {
                panel_id: Some("omarchy.clock".to_owned()),
                monitor: None,
            },
        )
        .expect("toggle panel close");
    assert_eq!(close_res.get("open"), Some(&serde_json::json!(false)));
    assert_eq!(ctrl.active_popout_owner(), None);
    assert!(!ctrl.visible_set().contains(crate::LUAU_PANEL_SURFACE_ID));

    bridge
        .ui_command(
            "felixzsh.key-visualizer",
            UiCommand::SetInputMode {
                mode: OverlayInputMode::Regions,
            },
        )
        .expect("set hud input mode");
    bridge
        .ui_command(
            "felixzsh.key-visualizer",
            UiCommand::SetOverlay {
                visible: false,
                monitor: None,
            },
        )
        .expect("hide hud");
    assert!(!ctrl.visible_set().contains(crate::LUAU_HUD_SURFACE_ID));

    bridge
        .ui_command(
            "omarchy.network",
            UiCommand::ClipboardCopy {
                text: "192.168.1.42".to_owned(),
            },
        )
        .expect("clipboard copy");
    let clip = bridge
        .ui_command("omarchy.network", UiCommand::ClipboardRead)
        .expect("clipboard read");
    assert_eq!(clip, serde_json::json!("192.168.1.42"));

    // 4. Launcher ServiceDomain routes directly to in-process ShellController!
    assert_eq!(
        bridge
            .service_call(
                "local.omarchy-startmenu",
                ServiceDomain::Launcher,
                "is_visible",
                serde_json::Value::Null,
            )
            .expect("launcher is_visible"),
        serde_json::json!(false)
    );
    assert_eq!(
        bridge
            .service_call(
                "local.omarchy-startmenu",
                ServiceDomain::Launcher,
                "toggle",
                serde_json::json!("root"),
            )
            .expect("launcher toggle"),
        serde_json::json!(true)
    );
    assert!(ctrl.is_launcher_visible());
    bridge
        .service_call(
            "local.omarchy-startmenu",
            ServiceDomain::Launcher,
            "close",
            serde_json::Value::Null,
        )
        .expect("launcher close");
    assert!(!ctrl.is_launcher_visible());

    // 5. Timezone & astronomy queries work end-to-end.
    let tz_info = bridge
        .tz_query(
            "omarchy.elsewhen",
            "zone_info",
            serde_json::json!({ "zone": "Asia/Tokyo", "unix_secs": 1_700_000_000 }),
        )
        .expect("zone_info");
    assert_eq!(
        tz_info.get("utc_offset_secs"),
        Some(&serde_json::json!(32_400))
    );
    let zones = bridge
        .tz_query("omarchy.elsewhen", "list_zones", serde_json::Value::Null)
        .expect("list_zones");
    assert!(zones.as_array().is_some_and(|arr| arr.len() > 100));
    let local = bridge
        .tz_query("omarchy.elsewhen", "local_zone", serde_json::Value::Null)
        .expect("local_zone");
    assert!(local.as_str().is_some_and(|s| !s.is_empty()));
    let solar = bridge
        .tz_query(
            "omarchy.elsewhen",
            "solar_position",
            serde_json::json!({ "unix_secs": 1_700_000_000, "lat": 35.6762, "lon": 139.6503 }),
        )
        .expect("solar_position");
    assert!(solar.get("altitude_deg").is_some());
    let daylight = bridge
        .tz_query(
            "omarchy.elsewhen",
            "daylight_times",
            serde_json::json!({ "unix_secs": 1_700_000_000, "lat": 35.6762, "lon": 139.6503 }),
        )
        .expect("daylight_times");
    assert!(daylight.get("daylight_secs").is_some());
    let lunar = bridge
        .tz_query(
            "omarchy.elsewhen",
            "lunar_phase",
            serde_json::json!({ "unix_secs": 1_700_000_000 }),
        )
        .expect("lunar_phase");
    assert!(lunar.get("illumination").is_some());
    let subsolar = bridge
        .tz_query(
            "omarchy.elsewhen",
            "subsolar_point",
            serde_json::json!({ "unix_secs": 1_700_000_000 }),
        )
        .expect("subsolar_point");
    assert!(subsolar.get("lat").is_some() && subsolar.get("lon").is_some());

    // 6. Filesystem atomic write + read + exists + timer schedule/cancel + shutdown cleanup.
    let note_path = dir.path().join("state/test.txt");
    bridge
        .fs_write_atomic(
            "omarchy.weather",
            &note_path.display().to_string(),
            b"sunny",
        )
        .expect("fs_write_atomic");
    assert!(
        bridge
            .fs_exists("omarchy.weather", &note_path.display().to_string())
            .expect("fs_exists")
    );
    assert_eq!(
        bridge
            .fs_read("omarchy.weather", &note_path.display().to_string())
            .expect("fs_read"),
        "sunny"
    );

    let tid = bridge
        .timer_schedule(
            "omarchy.clock",
            TimerSpec::WallClock {
                step_ms: 60_000,
                topic: "clock.tick".to_owned(),
            },
        )
        .expect("schedule timer");
    assert_eq!(bridge.active_timer_count(), 1);
    assert!(
        bridge
            .timer_cancel("omarchy.clock", &tid)
            .expect("cancel timer")
    );
    assert_eq!(bridge.active_timer_count(), 0);

    let tid2 = bridge
        .timer_schedule(
            "omarchy.clock",
            TimerSpec::EveryMs {
                interval_ms: 60_000,
                topic: "clock.poll".to_owned(),
            },
        )
        .expect("schedule second timer");
    assert!(!tid2.is_empty());
    assert_eq!(bridge.active_timer_count(), 1);
    bridge.shutdown();
    assert_eq!(bridge.active_timer_count(), 0);
}

#[test]
fn wired_service_events_do_not_deadlock_on_reentrant_config_update_or_domain_mutation() {
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use runeshell_luau::{ExtensionManager, HostBridge, MonitorCtx, ViewNode};

    let dir = tempfile::tempdir().expect("tempdir");
    let shell_json = dir.path().join("shell.json");
    let shell_toml = dir.path().join("shell.toml");
    let theme_dir = dir.path().join("theme");

    let mut cfg = runeshell_services::ShellConfig::default();
    cfg.bar
        .layout
        .center
        .push(runeshell_services::WidgetEntry::new("test.reentrant"));
    cfg.save_atomic(&shell_json).expect("write shell.json");

    let ext_root = dir.path().join("extensions");
    let ext_dir = ext_root.join("test.reentrant");
    std::fs::create_dir_all(&ext_dir).expect("mkdir ext");
    std::fs::write(
        ext_dir.join("manifest.toml"),
        r#"
id = "test.reentrant"
name = "Reentrant"
version = "0.1.0"
kinds = ["bar-widget"]
capabilities = ["idle", "ipc"]
"#,
    )
    .expect("write manifest");
    std::fs::write(
        ext_dir.join("init.luau"),
        r#"
local M = {}

function M.init(_ctx)
    shell.idle.on_change()
    shell.ipc.register("test.reentrant")
    return {
        label = "init",
        config_events = 0,
        idle_events = 0,
    }
end

function M.on_action(state, action_id, _payload)
    if action_id == "mutate_both" then
        shell.config.update_self({ label = "updated" })
        shell.idle.toggle()
    end
end

function M.on_ipc(state, action, _args)
    if action == "mutate_ipc" then
        shell.config.update_self({ label = "from_ipc" })
        shell.idle.toggle()
        return { ok = true }
    end
    return nil
end

function M.on_config_changed(state, new_cfg)
    state.config_events += 1
    if type(new_cfg.label) == "string" then
        state.label = new_cfg.label
    end
end

function M.on_event(state, topic, _payload)
    if topic == "idle.changed" then
        state.idle_events += 1
    end
end

function M.render_bar(state, _ctx)
    return ui.text(string.format("%s:%d:%d", state.label, state.config_events, state.idle_events))
end

return M
"#,
    )
    .expect("write init.luau");

    let hub = runeshell_services::ServiceHub::with_explicit_paths(
        runeshell_services::ThemeSource::Bundled {
            id: "tokyo-night".to_owned(),
        },
        false,
        shell_json.clone(),
        shell_toml,
        theme_dir,
    );
    let (_app, ctrl) = crate::ShellController::headless_for_test(hub.clone(), Vec::new(), false);

    let bridge = Arc::new(crate::RealHostBridge::new(hub.clone()).with_shell_json_path(shell_json));
    let extensions = Arc::new(Mutex::new(ExtensionManager::with_dirs(
        Arc::clone(&bridge) as Arc<dyn HostBridge>,
        Some(ext_root),
        None,
    )));
    bridge.attach_extensions(Arc::downgrade(&extensions));
    bridge.attach_controller(Arc::downgrade(&ctrl));

    let load_errs = extensions.lock().expect("lock").discover_and_load();
    assert!(load_errs.is_empty(), "load errors: {load_errs:?}");

    // Wire BOTH `wire_service_events_to_bridge` AND `wire_service_events_to_extensions` to prove
    // neither path can ever self-deadlock on same-thread `extensions.lock()` re-entry.
    crate::wire_service_events_to_bridge(&hub, Arc::clone(&bridge));
    let svc_guard = crate::wire_service_events_to_extensions(
        &hub,
        Arc::clone(&extensions),
        Arc::downgrade(&ctrl),
    );

    // 1. Trigger re-entrant config + idle mutation inside `on_action` while `extensions` is locked!
    {
        let mut mgr = extensions.lock().expect("lock extensions");
        mgr.on_action("test.reentrant", "mutate_both", serde_json::Value::Null)
            .expect("on_action must complete without self-deadlock");
    }

    // 2. Trigger re-entrant config + idle mutation inside `on_ipc` while `extensions` is locked!
    {
        let mut mgr = extensions.lock().expect("lock extensions");
        let res = mgr
            .on_ipc("test.reentrant", "mutate_ipc", Vec::new())
            .expect("on_ipc must complete without self-deadlock");
        assert_eq!(res.get("ok"), Some(&serde_json::json!(true)));
    }

    // Wait briefly for the serialized FIFO worker(s) to deliver the queued config & idle events.
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut rendered = String::new();
    while Instant::now() < deadline {
        {
            let mut mgr = extensions.lock().expect("lock extensions");
            if let Some(ViewNode::Text { text, .. }) =
                mgr.render_bar("test.reentrant", &MonitorCtx::default())
            {
                rendered = text;
                if rendered.starts_with("from_ipc:") {
                    let parts: Vec<&str> = rendered.split(':').collect();
                    let cfg_n: u32 = parts.get(1).and_then(|s| s.parse().ok()).unwrap_or(0);
                    let idle_n: u32 = parts.get(2).and_then(|s| s.parse().ok()).unwrap_or(0);
                    if cfg_n >= 2 && idle_n >= 2 {
                        break;
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_millis(15));
    }

    assert!(
        rendered.starts_with("from_ipc:"),
        "expected async config + idle events to settle on from_ipc, got `{rendered}`"
    );
    let parts: Vec<&str> = rendered.split(':').collect();
    let cfg_n: u32 = parts.get(1).and_then(|s| s.parse().ok()).unwrap_or(0);
    let idle_n: u32 = parts.get(2).and_then(|s| s.parse().ok()).unwrap_or(0);
    assert!(cfg_n >= 2, "expected >=2 config events, got `{rendered}`");
    assert!(idle_n >= 2, "expected >=2 idle events, got `{rendered}`");

    svc_guard.stop();
    bridge.shutdown();
    hub.stop();
}

#[test]
fn timer_and_fs_watch_scheduled_before_attach_fire_after_late_binding() {
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use runeshell_luau::{ExtensionManager, HostBridge, MonitorCtx, ViewNode};

    let dir = tempfile::tempdir().expect("tempdir");
    let watched_file = dir.path().join("watched.txt");
    std::fs::write(&watched_file, "v0").expect("seed watched file");

    let ext_root = dir.path().join("extensions");
    let ext_dir = ext_root.join("test.late_bind");
    std::fs::create_dir_all(&ext_dir).expect("mkdir ext");
    std::fs::write(
        ext_dir.join("manifest.toml"),
        r#"
id = "test.late_bind"
name = "Late Bind"
version = "0.1.0"
kinds = ["bar-widget"]
capabilities = ["timer", "fs"]
"#,
    )
    .expect("write manifest");
    std::fs::write(
        ext_dir.join("init.luau"),
        format!(
            r#"
local M = {{}}

function M.init(_ctx)
    shell.timer.after_ms(60, "late.timer")
    shell.fs.watch({path:?}, "late.file")
    return {{ timer_fired = false, file_fired = false }}
end

function M.on_event(state, topic, _payload)
    if topic == "late.timer" then
        state.timer_fired = true
    elseif topic == "late.file" then
        state.file_fired = true
    end
end

function M.render_bar(state, _ctx)
    return ui.text(tostring(state.timer_fired) .. ":" .. tostring(state.file_fired))
end

return M
"#,
            path = watched_file.display().to_string()
        ),
    )
    .expect("write init.luau");

    let hub = runeshell_services::ServiceHub::with_explicit_paths(
        runeshell_services::ThemeSource::Bundled {
            id: "tokyo-night".to_owned(),
        },
        false,
        dir.path().join("shell.json"),
        dir.path().join("shell.toml"),
        dir.path().join("theme"),
    );

    // Construct bridge & load extension BEFORE attaching controller or extensions!
    let bridge = Arc::new(crate::RealHostBridge::new(hub.clone()));
    let mut mgr_raw = ExtensionManager::with_dirs(
        Arc::clone(&bridge) as Arc<dyn HostBridge>,
        Some(ext_root),
        None,
    );
    let errs = mgr_raw.discover_and_load();
    assert!(errs.is_empty(), "load errors: {errs:?}");
    assert_eq!(bridge.active_timer_count(), 1);
    assert_eq!(bridge.active_fs_watch_count(), 1);

    // Now wrap and late-bind extensions + controller AFTER `init()` already scheduled both!
    let extensions = Arc::new(Mutex::new(mgr_raw));
    let (_app, ctrl) = crate::ShellController::headless_for_test(hub.clone(), Vec::new(), false);
    bridge.attach_extensions(Arc::downgrade(&extensions));
    bridge.attach_controller(Arc::downgrade(&ctrl));

    // Modify watched file after attach.
    std::fs::write(&watched_file, "v1").expect("update watched file");

    let deadline = Instant::now() + Duration::from_secs(2);
    let mut rendered = String::new();
    while Instant::now() < deadline {
        {
            let mut mgr = extensions.lock().expect("lock extensions");
            if let Some(ViewNode::Text { text, .. }) =
                mgr.render_bar("test.late_bind", &MonitorCtx::default())
            {
                rendered = text;
                if rendered == "true:true" {
                    break;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    assert_eq!(
        rendered, "true:true",
        "both timer and fs_watch scheduled prior to attach must fire after late-binding"
    );

    bridge.shutdown();
    hub.stop();
}

#[test]
fn showing_luau_hud_preserves_open_embedded_launcher_and_component_ipc_is_non_blocking() {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use runeshell_luau::{HostBridge, UiCommand};

    let dir = tempfile::tempdir().expect("tempdir");
    let hub = runeshell_services::ServiceHub::with_explicit_paths(
        runeshell_services::ThemeSource::Bundled {
            id: "tokyo-night".to_owned(),
        },
        false,
        dir.path().join("shell.json"),
        dir.path().join("shell.toml"),
        dir.path().join("theme"),
    );

    let hud_stub = Box::new(StubComponent {
        spec: crate::surface::SurfaceSpec {
            id: crate::LUAU_HUD_SURFACE_ID,
            namespace: "runeshell-luau-hud",
            placement: SurfacePlacement::FullScreen,
            level: OverlayLevel::AboveStatus,
            keys: KeyPolicy::None,
            input: OverlayInput::None,
            visible_on_start: false,
            fit_height: false,
        },
    });
    let panel_stub = Box::new(StubComponent {
        spec: crate::surface::SurfaceSpec {
            id: "quick-panel",
            namespace: "runeshell-panel",
            placement: SurfacePlacement::Edge {
                edge: ScreenEdge::Top,
                margin: 34.0,
                align: Align::End,
                inset: 12.0,
                size: (320.0, 360.0),
            },
            level: OverlayLevel::AboveStatus,
            keys: KeyPolicy::OnDemand,
            input: OverlayInput::All,
            visible_on_start: false,
            fit_height: true,
        },
    });

    let (_app, ctrl) =
        crate::ShellController::headless_for_test(hub.clone(), vec![hud_stub, panel_stub], true);

    let bridge = Arc::new(crate::RealHostBridge::new(hub.clone()));
    bridge.attach_controller(Arc::downgrade(&ctrl));

    // Open embedded Start Menu launcher.
    assert!(ctrl.show_launcher_route("root"));
    assert!(ctrl.is_launcher_visible());

    // Showing `luau-hud` (e.g. `key-visualizer` waking on keypress) MUST preserve open launcher!
    let res = bridge
        .ui_command(
            "felixzsh.key-visualizer",
            UiCommand::SetOverlay {
                visible: true,
                monitor: None,
            },
        )
        .expect("show luau-hud");
    assert_eq!(res.get("visible"), Some(&serde_json::json!(true)));
    assert!(ctrl.visible_set().contains(crate::LUAU_HUD_SURFACE_ID));
    assert!(
        ctrl.is_launcher_visible(),
        "showing passive luau-hud overlay must NOT close an open embedded Start Menu launcher"
    );

    // Calling IPC targeting a mounted component surface (`quick-panel`) must offload cleanly
    // instead of blocking for 1s on `surface.handle.update` + `recv_timeout` (no Rune loop running).
    let start = Instant::now();
    let ipc_res = bridge
        .ipc_call("omarchy.clock", "quick-panel", "toggle", Vec::new())
        .expect("component IPC must return queued immediately");
    assert_eq!(ipc_res.get("queued"), Some(&serde_json::json!(true)));
    assert!(
        start.elapsed() < Duration::from_millis(250),
        "component IPC must not block caller thread waiting for Rune UI loop"
    );

    bridge.shutdown();
    hub.stop();
}

#[test]
fn shell_controller_settings_host_resolves_shell_font_families_with_nerd_fallback() {
    use startmenu_app::settings::ShellSettingsHost;

    let dir = tempfile::tempdir().expect("tempdir");
    let hub = runeshell_services::ServiceHub::with_explicit_paths(
        runeshell_services::ThemeSource::Bundled {
            id: "tokyo-night".to_owned(),
        },
        false,
        dir.path().join("shell.json"),
        dir.path().join("shell.toml"),
        dir.path().join("theme"),
    );
    let (_app, ctrl) = crate::ShellController::headless_for_test(hub.clone(), Vec::new(), true);
    let host = crate::ShellControllerSettingsHost::new(
        std::sync::Arc::downgrade(&ctrl),
        hub.clone(),
        None,
        ctrl.runtime_settings(),
        "/tmp/test-fonts.sock".to_owned(),
    );

    let shell_fonts = crate::fonts::shell_fonts();
    assert_eq!(
        host.resolve_font_families(None),
        Some(shell_fonts.families_with_custom_ui(None))
    );
    assert_eq!(
        host.resolve_font_families(Some("IBM Plex Sans")),
        Some(shell_fonts.families_with_custom_ui(Some("IBM Plex Sans")))
    );

    hub.stop();
}

#[test]
fn open_luau_popout_aligns_left_center_and_right_widgets_on_4k_monitor_using_captured_anchors() {
    use crate::overlay_host::{BarWidgetAnchor, translate_bar_rect_to_monitor};

    let dir = tempfile::tempdir().expect("tempdir");
    let shell_json = dir.path().join("shell.json");
    let shell_toml = dir.path().join("shell.toml");
    let theme_dir = dir.path().join("theme");

    let mut cfg = runeshell_services::ShellConfig::default();
    cfg.bar
        .layout
        .left
        .push(runeshell_services::WidgetEntry::new("omarchy.workspaces"));
    cfg.bar
        .layout
        .center
        .push(runeshell_services::WidgetEntry::new("omarchy.clock"));
    cfg.bar
        .layout
        .center_end
        .push(runeshell_services::WidgetEntry::new("omarchy.weather"));
    cfg.bar
        .layout
        .right
        .push(runeshell_services::WidgetEntry::new("omarchy.tray"));
    cfg.bar
        .layout
        .right
        .push(runeshell_services::WidgetEntry::new("omarchy.power"));
    cfg.bar
        .layout
        .tray
        .push(runeshell_services::WidgetEntry::new("omarchy.mv7plus"));
    cfg.save_atomic(&shell_json).expect("write shell.json");

    let hub = runeshell_services::ServiceHub::with_explicit_paths(
        runeshell_services::ThemeSource::Bundled {
            id: "tokyo-night".to_owned(),
        },
        false,
        shell_json,
        shell_toml,
        theme_dir,
    );

    let panel_stub = Box::new(StubComponent {
        spec: crate::surface::SurfaceSpec {
            id: crate::LUAU_PANEL_SURFACE_ID,
            namespace: "runeshell-luau-panel",
            placement: SurfacePlacement::FullScreen,
            level: OverlayLevel::AboveStatus,
            keys: KeyPolicy::OnDemand,
            input: OverlayInput::All,
            visible_on_start: false,
            fit_height: false,
        },
    });
    let (_app, ctrl) =
        crate::ShellController::headless_for_test(hub.clone(), vec![panel_stub], false);

    // Announce a 3840x2160 Wayland output (`DP-1`, global 42) while Hyprland is disconnected.
    ctrl.handle_output_event(OutputChangeEvent::Added(OutputInfo {
        global_name: 42,
        connector_name: "DP-1".to_owned(),
        logical_width: 3840.0,
        logical_height: 2160.0,
        scale: 1.0,
    }));

    // Record live captured bar widget bounding boxes on the 4K top bar.
    let anchors = ctrl.bar_anchors();
    for (owner, section, order, has_panel, local_rect) in [
        (
            "omarchy.workspaces",
            BarSection::Left,
            0,
            false,
            LogicalRect {
                x: 12.0,
                y: 0.0,
                width: 96.0,
                height: 26.0,
            },
        ),
        (
            "omarchy.clock",
            BarSection::Center,
            0,
            true,
            LogicalRect {
                x: 1860.0,
                y: 0.0,
                width: 120.0,
                height: 26.0,
            },
        ),
        (
            "omarchy.weather",
            BarSection::CenterEnd,
            0,
            true,
            LogicalRect {
                x: 2010.0,
                y: 0.0,
                width: 64.0,
                height: 26.0,
            },
        ),
        (
            "omarchy.tray",
            BarSection::Right,
            0,
            true,
            LogicalRect {
                x: 3700.0,
                y: 0.0,
                width: 27.0,
                height: 26.0,
            },
        ),
        (
            "omarchy.power",
            BarSection::Right,
            1,
            true,
            LogicalRect {
                x: 3800.0,
                y: 0.0,
                width: 27.0,
                height: 26.0,
            },
        ),
    ] {
        let translated =
            translate_bar_rect_to_monitor(local_rect, BarEdge::Top, 26.0, None, (3840.0, 2160.0));
        anchors.record(BarWidgetAnchor {
            owner_id: owner.to_owned(),
            monitor_name: "DP-1".to_owned(),
            monitor_global_id: Some(42),
            section,
            order,
            rect: translated,
            has_panel,
        });
    }

    // 1. Centered clock (`omarchy.clock`, 560px wide) opens dead-centered at x=1640 (center=1920),
    //    NEVER at ~x=440..500 from a 1440x900 fallback!
    ctrl.open_luau_popout("omarchy.clock", Some("omarchy.clock"), false, None);
    {
        let popups = ctrl.popup_coordinator();
        let coord = popups.lock().expect("lock");
        let active = coord.active().expect("clock active");
        assert_eq!(active.kind.section(), BarSection::Center);
        assert_eq!(active.kind.monitor_global_id(), Some(42));
        let rect = coord.active_rect().expect("clock rect");
        assert_eq!(rect.width, 560.0);
        assert_eq!(rect.x, 1640.0); // 1860 + 60 - 280
        assert_eq!(rect.y, 38.0); // 30 + 8 (gaps_out)
    }

    // 2. CenterEnd weather widget (480px wide) aligns directly under x=2010..2074 (center=2042).
    ctrl.open_luau_popout("omarchy.weather", Some("omarchy.weather"), false, None);
    {
        let popups = ctrl.popup_coordinator();
        let coord = popups.lock().expect("lock");
        let active = coord.active().expect("weather active");
        assert_eq!(active.kind.section(), BarSection::CenterEnd);
        let rect = coord.active_rect().expect("weather rect");
        assert_eq!(rect.x, 1802.0); // 2010 + 32 - 240
        assert_eq!(rect.y, 38.0);
    }

    // 3. Left widget near x=12 clamps cleanly to left edge `gaps_out` (8.0).
    ctrl.open_luau_popout("omarchy.workspaces", None, false, None);
    {
        let popups = ctrl.popup_coordinator();
        let coord = popups.lock().expect("lock");
        let active = coord.active().expect("left widget active");
        assert_eq!(active.kind.section(), BarSection::Left);
        let rect = coord.active_rect().expect("left rect");
        assert_eq!(rect.x, 8.0);
        assert_eq!(rect.y, 38.0);
    }

    // 4. Right widget (`omarchy.power`, 380px wide) clamps cleanly to right edge `3840 - 380 - 8`.
    ctrl.open_luau_popout("omarchy.power", Some("omarchy.power"), false, None);
    {
        let popups = ctrl.popup_coordinator();
        let coord = popups.lock().expect("lock");
        let active = coord.active().expect("power active");
        assert_eq!(active.kind.section(), BarSection::Right);
        let rect = coord.active_rect().expect("power rect");
        assert_eq!(rect.x, 3840.0 - 380.0 - 8.0);
        assert_eq!(rect.y, 38.0);
    }

    // 5. Embedded `bar.layout.tray` widget without its own anchor inherits `omarchy.tray`'s rect.
    ctrl.open_luau_popout("omarchy.mv7plus", Some("omarchy.mv7plus"), false, None);
    {
        let popups = ctrl.popup_coordinator();
        let coord = popups.lock().expect("lock");
        let active = coord.active().expect("tray widget active");
        assert_eq!(active.kind.section(), BarSection::Right);
        let rect = coord.active_rect().expect("tray widget rect");
        assert_eq!(rect.x, 3840.0 - 380.0 - 8.0);
        assert_eq!(rect.y, 38.0);
    }

    hub.stop();
}

#[test]
fn open_luau_popout_fallback_aligns_by_bar_layout_zone_and_real_monitor_size_without_captured_rects()
 {
    let dir = tempfile::tempdir().expect("tempdir");
    let shell_json = dir.path().join("shell.json");
    let shell_toml = dir.path().join("shell.toml");
    let theme_dir = dir.path().join("theme");

    let mut cfg = runeshell_services::ShellConfig::default();
    cfg.bar
        .layout
        .left
        .push(runeshell_services::WidgetEntry::new("omarchy.workspaces"));
    cfg.bar
        .layout
        .center
        .push(runeshell_services::WidgetEntry::new("omarchy.clock"));
    cfg.bar
        .layout
        .right
        .push(runeshell_services::WidgetEntry::new("omarchy.power"));
    cfg.save_atomic(&shell_json).expect("write shell.json");

    let hub = runeshell_services::ServiceHub::with_explicit_paths(
        runeshell_services::ThemeSource::Bundled {
            id: "tokyo-night".to_owned(),
        },
        false,
        shell_json,
        shell_toml,
        theme_dir,
    );

    let (_app, ctrl) = crate::ShellController::headless_for_test(hub.clone(), Vec::new(), false);
    ctrl.handle_output_event(OutputChangeEvent::Added(OutputInfo {
        global_name: 55,
        connector_name: "DP-1".to_owned(),
        logical_width: 3840.0,
        logical_height: 2160.0,
        scale: 1.0,
    }));

    // No anchors recorded yet (e.g. IPC summon before layout): fallback must use real 3840x2160
    // monitor size AND align by `bar.layout` zone.
    assert!(ctrl.bar_anchors().is_empty());

    ctrl.open_luau_popout("omarchy.clock", Some("omarchy.clock"), false, None);
    {
        let popups = ctrl.popup_coordinator();
        let coord = popups.lock().expect("lock");
        let rect = coord.active_rect().expect("fallback clock rect");
        assert_eq!(rect.x, 1640.0); // centered on 3840px: 1920 - 280
        assert_eq!(rect.y, 38.0);
    }

    ctrl.open_luau_popout("omarchy.workspaces", None, false, None);
    {
        let popups = ctrl.popup_coordinator();
        let coord = popups.lock().expect("lock");
        let rect = coord.active_rect().expect("fallback left rect");
        assert_eq!(rect.x, 8.0); // flush left on 3840px
    }

    ctrl.open_luau_popout("omarchy.power", Some("omarchy.power"), false, None);
    {
        let popups = ctrl.popup_coordinator();
        let coord = popups.lock().expect("lock");
        let rect = coord.active_rect().expect("fallback right rect");
        assert_eq!(rect.x, 3840.0 - 380.0 - 8.0); // flush right on 3840px
    }

    // Multi-monitor targeting: explicitly targeting a 1920x1080 secondary monitor centers on 1920.
    ctrl.handle_output_event(OutputChangeEvent::Added(OutputInfo {
        global_name: 56,
        connector_name: "HDMI-A-1".to_owned(),
        logical_width: 1920.0,
        logical_height: 1080.0,
        scale: 1.0,
    }));
    ctrl.open_luau_popout(
        "omarchy.clock",
        Some("omarchy.clock"),
        false,
        Some("HDMI-A-1"),
    );
    {
        let popups = ctrl.popup_coordinator();
        let coord = popups.lock().expect("lock");
        let active = coord.active().expect("hdmi clock active");
        assert_eq!(active.kind.monitor_global_id(), Some(56));
        let rect = coord.active_rect().expect("hdmi clock rect");
        assert_eq!(rect.x, 680.0); // centered on 1920px: 960 - 280
        assert_eq!(rect.y, 38.0);
    }

    hub.stop();
}

#[test]
fn popout_alignment_and_bar_origin_translation_cover_bottom_left_right_and_floating_bars() {
    use crate::overlay_host::{
        BarWidgetAnchor, fallback_anchor_for_section, translate_bar_rect_to_monitor,
    };

    let mon_4k = (3840.0, 2160.0);

    // 1. Bottom bar (docked): bar-local y=0 translates to monitor y = 2160 - 26 = 2134;
    //    clock card (560x560) lands directly above the bar centered on x=1920.
    let bottom_anchor = translate_bar_rect_to_monitor(
        LogicalRect {
            x: 1860.0,
            y: 0.0,
            width: 120.0,
            height: 26.0,
        },
        BarEdge::Bottom,
        26.0,
        None,
        mon_4k,
    );
    assert_eq!(bottom_anchor.x, 1860.0);
    assert_eq!(bottom_anchor.y, 2134.0);
    let bottom_card = compute_popup_rect(
        bottom_anchor,
        (560.0, 560.0),
        BarEdge::Bottom,
        26.0,
        8.0,
        mon_4k,
    );
    assert_eq!(bottom_card.x, 1640.0);
    assert_eq!(bottom_card.y, 2160.0 - 26.0 - 8.0 - 560.0); // 1566.0

    // 2. Left vertical bar (docked, thickness=28): bar-local widget at y=1060..1100 (center 1080)
    //    opens card to the right of the bar (x = 28 + 8 = 36), centered at y=1080 (y = 880).
    let left_anchor = translate_bar_rect_to_monitor(
        LogicalRect {
            x: 0.0,
            y: 1060.0,
            width: 28.0,
            height: 40.0,
        },
        BarEdge::Left,
        28.0,
        None,
        mon_4k,
    );
    assert_eq!(left_anchor.x, 0.0);
    assert_eq!(left_anchor.y, 1060.0);
    let left_card = compute_popup_rect(
        left_anchor,
        (380.0, 400.0),
        BarEdge::Left,
        28.0,
        8.0,
        mon_4k,
    );
    assert_eq!(left_card.x, 36.0);
    assert_eq!(left_card.y, 880.0);

    // 3. Right vertical bar (docked, thickness=28): bar-local x=0 translates to monitor x=3812;
    //    opens card to the left of the bar (x = 3840 - 28 - 8 - 380 = 3424), centered at y=1080.
    let right_anchor = translate_bar_rect_to_monitor(
        LogicalRect {
            x: 0.0,
            y: 1060.0,
            width: 28.0,
            height: 40.0,
        },
        BarEdge::Right,
        28.0,
        None,
        mon_4k,
    );
    assert_eq!(right_anchor.x, 3812.0);
    assert_eq!(right_anchor.y, 1060.0);
    let right_card = compute_popup_rect(
        right_anchor,
        (380.0, 400.0),
        BarEdge::Right,
        28.0,
        8.0,
        mon_4k,
    );
    assert_eq!(right_card.x, 3424.0);
    assert_eq!(right_card.y, 880.0);

    // 4. Vertical bar fallback anchors align Top (`Left` section) vs Bottom (`Right` section).
    let left_top_fb =
        fallback_anchor_for_section(BarSection::Left, BarEdge::Left, 28.0, None, 8.0, mon_4k);
    let left_bot_fb =
        fallback_anchor_for_section(BarSection::Right, BarEdge::Left, 28.0, None, 8.0, mon_4k);
    assert_eq!(
        compute_popup_rect(
            left_top_fb,
            (380.0, 400.0),
            BarEdge::Left,
            28.0,
            8.0,
            mon_4k
        )
        .y,
        8.0
    );
    assert_eq!(
        compute_popup_rect(
            left_bot_fb,
            (380.0, 400.0),
            BarEdge::Left,
            28.0,
            8.0,
            mon_4k
        )
        .y,
        2160.0 - 400.0 - 8.0
    );

    // 5. Floating top bar translates bar-local X by floating_margin_x and clears `bar + fy + gaps`.
    let floating_clock = translate_bar_rect_to_monitor(
        LogicalRect {
            x: 1850.0,
            y: 0.0,
            width: 120.0,
            height: 26.0,
        },
        BarEdge::Top,
        26.0,
        Some((10.0, 8.0)),
        mon_4k,
    );
    assert_eq!(floating_clock.x, 1860.0);
    assert_eq!(floating_clock.y, 8.0);

    let dir = tempfile::tempdir().expect("tempdir");
    let shell_json = dir.path().join("shell.json");
    let mut cfg = runeshell_services::ShellConfig::default();
    cfg.bar
        .layout
        .center
        .push(runeshell_services::WidgetEntry::new("omarchy.clock"));
    cfg.save_atomic(&shell_json).expect("write shell.json");
    let hub = runeshell_services::ServiceHub::with_explicit_paths(
        runeshell_services::ThemeSource::Bundled {
            id: "tokyo-night".to_owned(),
        },
        false,
        shell_json,
        dir.path().join("shell.toml"),
        dir.path().join("theme"),
    );
    let (_app, ctrl) = crate::ShellController::headless_for_test(hub.clone(), Vec::new(), false);
    ctrl.handle_output_event(OutputChangeEvent::Added(OutputInfo {
        global_name: 70,
        connector_name: "DP-1".to_owned(),
        logical_width: 3840.0,
        logical_height: 2160.0,
        scale: 1.0,
    }));
    ctrl.set_bar_floating(true);
    ctrl.bar_anchors().record(BarWidgetAnchor {
        owner_id: "omarchy.clock".to_owned(),
        monitor_name: "DP-1".to_owned(),
        monitor_global_id: Some(70),
        section: BarSection::Center,
        order: 0,
        rect: floating_clock,
        has_panel: true,
    });
    ctrl.open_luau_popout("omarchy.clock", Some("omarchy.clock"), false, None);
    {
        let popups = ctrl.popup_coordinator();
        let coord = popups.lock().expect("lock");
        let rect = coord.active_rect().expect("floating clock rect");
        assert_eq!(rect.x, 1640.0);
        // bar_thickness(30) + floating_margin_y(8) + gaps_out(8) = 46
        assert_eq!(rect.y, 46.0);
    }

    // 6. Tall panel on a short monitor clamps height to stay clear of the top bar.
    let short_card = compute_popup_rect(
        LogicalRect {
            x: 600.0,
            y: 0.0,
            width: 80.0,
            height: 26.0,
        },
        (380.0, 760.0),
        BarEdge::Top,
        26.0,
        8.0,
        (1280.0, 720.0),
    );
    assert_eq!(short_card.y, 34.0);
    assert_eq!(short_card.height, 720.0 - 26.0 - 16.0);

    hub.stop();
}

#[test]
fn bar_anchor_registry_prefers_concrete_monitor_over_stale_primary_entries() {
    use crate::overlay_host::{BarAnchorRegistry, BarWidgetAnchor};

    let reg = BarAnchorRegistry::new();

    // 1. Pre-identification startup: only `"primary"` entries exist -> fallback works cleanly.
    reg.record(BarWidgetAnchor {
        owner_id: "omarchy.clock".to_owned(),
        monitor_name: "primary".to_owned(),
        monitor_global_id: None,
        section: BarSection::Center,
        order: 0,
        rect: LogicalRect {
            x: 660.0,
            y: 0.0,
            width: 120.0,
            height: 26.0,
        },
        has_panel: true,
    });
    assert_eq!(
        reg.get(Some("DP-1"), Some(42), "omarchy.clock")
            .expect("pre-id primary fallback")
            .rect
            .x,
        660.0
    );
    assert_eq!(reg.anchors_for_monitor(Some("DP-1"), Some(42)).len(), 1);

    // 2. Once concrete monitor `"DP-1"` records its real 4K anchor, `"DP-1"` MUST NOT be
    //    overwritten by the lexicographically-later stale `"primary"` entry!
    reg.record(BarWidgetAnchor {
        owner_id: "omarchy.clock".to_owned(),
        monitor_name: "DP-1".to_owned(),
        monitor_global_id: Some(42),
        section: BarSection::Center,
        order: 0,
        rect: LogicalRect {
            x: 1860.0,
            y: 0.0,
            width: 120.0,
            height: 26.0,
        },
        has_panel: true,
    });
    assert_eq!(
        reg.get(Some("DP-1"), Some(42), "omarchy.clock")
            .expect("exact DP-1 match")
            .rect
            .x,
        1860.0
    );
    let dp1_anchors = reg.anchors_for_monitor(Some("DP-1"), Some(42));
    assert_eq!(dp1_anchors.len(), 1);
    assert_eq!(dp1_anchors[0].monitor_name, "DP-1");
    assert_eq!(dp1_anchors[0].rect.x, 1860.0);

    // 3. Explicitly requesting another concrete monitor (`"HDMI-A-1"`) while `"DP-1"` exists
    //    must return `None` / empty rather than borrowing stale `"primary"` coordinates.
    assert!(
        reg.get(Some("HDMI-A-1"), Some(43), "omarchy.clock")
            .is_none()
    );
    assert!(
        reg.anchors_for_monitor(Some("HDMI-A-1"), Some(43))
            .is_empty()
    );
}

#[test]
fn tab_panel_cycling_through_shell_controller_skips_panel_less_widgets_and_keeps_keyboard_panel_open()
 {
    use crate::overlay_host::BarWidgetAnchor;

    let dir = tempfile::tempdir().expect("tempdir");
    let shell_json = dir.path().join("shell.json");
    let mut cfg = runeshell_services::ShellConfig::default();
    cfg.bar
        .layout
        .center
        .push(runeshell_services::WidgetEntry::new("omarchy.clock"));
    cfg.bar
        .layout
        .center
        .push(runeshell_services::WidgetEntry::new("omarchy.spacer"));
    cfg.bar
        .layout
        .center
        .push(runeshell_services::WidgetEntry::new("omarchy.weather"));
    cfg.save_atomic(&shell_json).expect("write shell.json");

    let hub = runeshell_services::ServiceHub::with_explicit_paths(
        runeshell_services::ThemeSource::Bundled {
            id: "tokyo-night".to_owned(),
        },
        false,
        shell_json,
        dir.path().join("shell.toml"),
        dir.path().join("theme"),
    );

    let panel_stub = Box::new(StubComponent {
        spec: crate::surface::SurfaceSpec {
            id: crate::LUAU_PANEL_SURFACE_ID,
            namespace: "runeshell-luau-panel",
            placement: SurfacePlacement::FullScreen,
            level: OverlayLevel::AboveStatus,
            keys: KeyPolicy::OnDemand,
            input: OverlayInput::All,
            visible_on_start: false,
            fit_height: false,
        },
    });
    let (_app, ctrl) =
        crate::ShellController::headless_for_test(hub.clone(), vec![panel_stub], false);

    ctrl.handle_output_event(OutputChangeEvent::Added(OutputInfo {
        global_name: 88,
        connector_name: "DP-1".to_owned(),
        logical_width: 3840.0,
        logical_height: 2160.0,
        scale: 1.0,
    }));

    // Record 3 center-zone widgets: clock (has_panel=true), spacer (has_panel=false), weather (has_panel=true).
    let anchors = ctrl.bar_anchors();
    anchors.record(BarWidgetAnchor {
        owner_id: "omarchy.clock".to_owned(),
        monitor_name: "DP-1".to_owned(),
        monitor_global_id: Some(88),
        section: BarSection::Center,
        order: 0,
        rect: LogicalRect {
            x: 1800.0,
            y: 0.0,
            width: 120.0,
            height: 26.0,
        },
        has_panel: true,
    });
    anchors.record(BarWidgetAnchor {
        owner_id: "omarchy.spacer".to_owned(),
        monitor_name: "DP-1".to_owned(),
        monitor_global_id: Some(88),
        section: BarSection::Center,
        order: 1,
        rect: LogicalRect {
            x: 1930.0,
            y: 0.0,
            width: 24.0,
            height: 26.0,
        },
        has_panel: false,
    });
    anchors.record(BarWidgetAnchor {
        owner_id: "omarchy.weather".to_owned(),
        monitor_name: "DP-1".to_owned(),
        monitor_global_id: Some(88),
        section: BarSection::Center,
        order: 2,
        rect: LogicalRect {
            x: 1970.0,
            y: 0.0,
            width: 64.0,
            height: 26.0,
        },
        has_panel: true,
    });

    // Open clock panel.
    ctrl.open_luau_popout("omarchy.clock", Some("omarchy.clock"), false, None);
    assert!(ctrl.visible_set().contains(crate::LUAU_PANEL_SURFACE_ID));
    assert_eq!(ctrl.active_popout_owner().as_deref(), Some("omarchy.clock"));

    // Simulate `LuauPanelSurface::handle_key_event(Key::Tab)` cycling forward:
    // must skip panel-less `omarchy.spacer` and select `omarchy.weather`, then dispatch
    // `ShellAction::RequestPopout` to `ShellController` without toggling off or downgrading to Card!
    let peer = {
        let popups = ctrl.popup_coordinator();
        let mut coord = popups.lock().expect("lock");
        let next_peer = coord
            .cycle_same_section_panel(true)
            .cloned()
            .expect("next panel-capable peer");
        assert_eq!(
            next_peer.owner_id, "omarchy.weather",
            "Tab must skip panel-less `omarchy.spacer`"
        );
        coord.request_popout(
            PopoutKind::KeyboardPanel(KeyboardPanelSpec {
                owner_id: next_peer.owner_id.clone(),
                namespace: format!("runeshell-panel-{}", next_peer.owner_id),
                section: next_peer.section,
                anchor_rect: next_peer.rect,
                card_size: (380.0, 360.0),
                bar_edge: BarEdge::Top,
                bar_thickness: 26.0,
                gaps_out: 8.0,
                monitor_size: (3840.0, 2160.0),
                monitor_global_id: next_peer.monitor_global_id,
                focus_prime_duration: FOCUS_PRIME_DURATION,
            }),
            false,
            Instant::now(),
        );
        next_peer
    };

    ctrl.execute_action_for_test(crate::ShellAction::RequestPopout {
        owner_id: peer.owner_id,
        anchor_rect: peer.rect.to_array(),
        monitor_global_id: peer.monitor_global_id,
    });

    // Must remain visible, owned by `omarchy.weather`, remain a `KeyboardPanel`, and align
    // with `omarchy.weather`'s 480px preferred width centered over x=1970..2034 (center=2002)!
    assert!(
        ctrl.visible_set().contains(crate::LUAU_PANEL_SURFACE_ID),
        "Tab cycling must NOT toggle luau-panel off"
    );
    assert_eq!(
        ctrl.active_popout_owner().as_deref(),
        Some("omarchy.weather")
    );
    {
        let popups = ctrl.popup_coordinator();
        let coord = popups.lock().expect("lock");
        let active = coord.active().expect("weather active");
        assert!(
            matches!(active.kind, PopoutKind::KeyboardPanel(_)),
            "Tab cycling must preserve KeyboardPanel kind, got {:?}",
            active.kind
        );
        let rect = coord.active_rect().expect("weather rect");
        assert_eq!(rect.width, 480.0);
        assert_eq!(rect.x, 1970.0 + 32.0 - 240.0); // 1762.0
        assert_eq!(rect.y, 38.0);
    }

    hub.stop();
}

#[test]
fn tooltip_placement_avoids_double_offset_sizes_tightly_and_tracks_corner_radius() {
    // 1. Docked Top bar (30px exclusive zone): monitor-local y = 30 + 6 = 36, but Wayland's
    //    `exclusive_zone = 0` Rect overlay shifts down by the 30px strut, so placement margin_y
    //    must be 6.0 (never 36.0!).
    let top_rect = compute_tooltip_rect(
        LogicalRect {
            x: 40.0,
            y: 0.0,
            width: 30.0,
            height: 30.0,
        },
        estimate_tooltip_size("Workspace 1 (dwindle)"),
        BarEdge::Top,
        (1920.0, 1080.0),
        TOOLTIP_OFFSET_PX,
    );
    assert_eq!(top_rect.y, 36.0);
    assert_eq!(
        tooltip_overlay_placement(top_rect, BarEdge::Top, 30.0),
        OverlayPlacement::Rect {
            x: top_rect.x,
            y: TOOLTIP_OFFSET_PX,
            width: top_rect.width,
            height: top_rect.height,
        }
    );

    // Floating Top bar (30px bar + 8px margin = 38px exclusive zone): anchor sits at y=8..38,
    // tooltip monitor y=44 -> Wayland margin_y = 44 - 38 = 6px below the bar.
    let floating_top = compute_tooltip_rect(
        LogicalRect {
            x: 500.0,
            y: 8.0,
            width: 30.0,
            height: 30.0,
        },
        (120.0, 24.0),
        BarEdge::Top,
        (1920.0, 1080.0),
        TOOLTIP_OFFSET_PX,
    );
    assert_eq!(floating_top.y, 44.0);
    assert_eq!(
        tooltip_overlay_placement(floating_top, BarEdge::Top, 38.0),
        OverlayPlacement::Rect {
            x: floating_top.x,
            y: TOOLTIP_OFFSET_PX,
            width: 120.0,
            height: 24.0,
        }
    );

    // Left bar (32px exclusive zone): subtracts 32px from x.
    let left_rect = compute_tooltip_rect(
        LogicalRect {
            x: 0.0,
            y: 200.0,
            width: 32.0,
            height: 30.0,
        },
        (100.0, 24.0),
        BarEdge::Left,
        (1920.0, 1080.0),
        TOOLTIP_OFFSET_PX,
    );
    assert_eq!(left_rect.x, 38.0);
    assert_eq!(
        tooltip_overlay_placement(left_rect, BarEdge::Left, 32.0),
        OverlayPlacement::Rect {
            x: TOOLTIP_OFFSET_PX,
            y: left_rect.y,
            width: 100.0,
            height: 24.0,
        }
    );

    // Bottom and Right bars anchor to Top|Left with zero top/left strut offset, so coordinates
    // stay unmodified.
    let bottom_rect = compute_tooltip_rect(
        LogicalRect {
            x: 500.0,
            y: 1050.0,
            width: 30.0,
            height: 30.0,
        },
        (100.0, 24.0),
        BarEdge::Bottom,
        (1920.0, 1080.0),
        TOOLTIP_OFFSET_PX,
    );
    assert_eq!(
        tooltip_overlay_placement(bottom_rect, BarEdge::Bottom, 30.0),
        bottom_rect.to_overlay_placement()
    );
    let right_rect = compute_tooltip_rect(
        LogicalRect {
            x: 1888.0,
            y: 200.0,
            width: 32.0,
            height: 30.0,
        },
        (100.0, 24.0),
        BarEdge::Right,
        (1920.0, 1080.0),
        TOOLTIP_OFFSET_PX,
    );
    assert_eq!(
        tooltip_overlay_placement(right_rect, BarEdge::Right, 32.0),
        right_rect.to_overlay_placement()
    );

    // 2. Tight tooltip sizing without excessive right whitespace.
    assert_eq!(TOOLTIP_PAD_X, 8.0);
    assert_eq!(TOOLTIP_PAD_Y, 4.0);
    let (ws_w, ws_h) = estimate_tooltip_size("Workspace 1 (dwindle)");
    assert!(
        (150.0..=162.0).contains(&ws_w),
        "expected tight width for 21-char tooltip, got {ws_w}"
    );
    assert_eq!(ws_h, 24.0);
    let (short_w, short_h) = estimate_tooltip_size("92%");
    assert!(
        (36.0..=44.0).contains(&short_w),
        "expected compact width for short label, got {short_w}"
    );
    assert_eq!(short_h, 24.0);

    // 3. Corner radius tracks Hyprland rounding (0.0 stays square; positive rounds cleanly).
    let look = runeshell_services::ShellTheme::load(&runeshell_services::ThemeSource::Bundled {
        id: "tokyo-night".to_owned(),
    })
    .look;
    let mgr = TooltipManager::headless();
    mgr.set_style(look.clone(), TOOLTIP_BORDER_WIDTH, 0.0);
    assert_eq!(mgr.style(), (TOOLTIP_BORDER_WIDTH, 0.0));
    mgr.set_style(look.clone(), TOOLTIP_BORDER_WIDTH, 6.0);
    assert_eq!(mgr.style(), (TOOLTIP_BORDER_WIDTH, 6.0));
    mgr.set_style(look, TOOLTIP_BORDER_WIDTH, -4.0);
    assert_eq!(mgr.style(), (TOOLTIP_BORDER_WIDTH, 0.0));
}

#[test]
fn preferred_luau_panel_size_gives_network_440px_width() {
    assert_eq!(
        preferred_luau_panel_size("omarchy.network", None, false),
        (440.0, 680.0)
    );
    assert_eq!(
        preferred_luau_panel_size("omarchy.network", Some("omarchy.network"), false),
        (440.0, 680.0)
    );
}

#[test]
fn active_popout_owner_clears_cleanly_on_switch_and_dismiss() {
    let dir = tempfile::tempdir().expect("tempdir");
    let hub = runeshell_services::ServiceHub::with_explicit_paths(
        runeshell_services::ThemeSource::Bundled {
            id: "tokyo-night".to_owned(),
        },
        false,
        dir.path().join("shell.json"),
        dir.path().join("shell.toml"),
        dir.path().join("theme"),
    );

    let (_app, ctrl) = crate::ShellController::headless_for_test(hub.clone(), Vec::new(), false);

    // Open weather -> weather owns active popout.
    ctrl.open_luau_popout("omarchy.weather", Some("omarchy.weather"), false, None);
    assert_eq!(
        ctrl.active_popout_owner().as_deref(),
        Some("omarchy.weather")
    );

    // Switch to elsewhen -> elsewhen replaces weather as sole owner.
    ctrl.open_luau_popout("omarchy.elsewhen", Some("omarchy.elsewhen"), false, None);
    assert_eq!(
        ctrl.active_popout_owner().as_deref(),
        Some("omarchy.elsewhen")
    );

    // Dismiss via backdrop / Escape -> no active owner remains.
    ctrl.execute_action_for_test(crate::ShellAction::DismissPopout);
    assert_eq!(ctrl.active_popout_owner(), None);

    // Re-open weather and close via close_luau_popout -> clears cleanly.
    ctrl.open_luau_popout("omarchy.weather", Some("omarchy.weather"), false, None);
    assert_eq!(
        ctrl.active_popout_owner().as_deref(),
        Some("omarchy.weather")
    );
    ctrl.close_luau_popout(Some("omarchy.weather"));
    assert_eq!(ctrl.active_popout_owner(), None);

    hub.stop();
}

#[test]
fn surface_host_rewrites_non_bar_show_tooltip_to_show_panel_tooltip() {
    use crate::surface::{ShellAction, ShellDispatcher, SurfaceContext, SurfaceHost};

    let dir = tempfile::tempdir().expect("tempdir");
    let hub = runeshell_services::ServiceHub::with_explicit_paths(
        runeshell_services::ThemeSource::Bundled {
            id: "tokyo-night".to_owned(),
        },
        false,
        dir.path().join("shell.json"),
        dir.path().join("shell.toml"),
        dir.path().join("theme"),
    );
    let snap = hub.snapshot();

    let captured = std::sync::Arc::new(std::sync::Mutex::new(Vec::<ShellAction>::new()));
    let cap_clone = std::sync::Arc::clone(&captured);
    let dispatcher = ShellDispatcher::new(move |action| {
        cap_clone.lock().expect("lock").push(action);
    });

    let make_ctx = |surface_id: &'static str| SurfaceContext {
        surface_id,
        snapshot: snap.clone(),
        prefs: ShellPrefs::default(),
        visible_surfaces: Default::default(),
        preview_mode: false,
        socket_label: "test".to_owned(),
        monitor_name: Some("DP-1".to_owned()),
        monitor_global_id: Some(11),
        monitor_size: (1920.0, 1080.0),
        floating_margins: (10.0, 8.0),
        bar_hidden: false,
        under_fullscreen: false,
        active_popout_owner: None,
    };

    // Fullscreen `luau-panel` surface rewrites `ShowTooltip` -> `ShowPanelTooltip`.
    let panel_host = SurfaceHost {
        component: Box::new(StubComponent {
            spec: crate::surface::SurfaceSpec {
                id: crate::LUAU_PANEL_SURFACE_ID,
                namespace: "runeshell-luau-panel",
                placement: SurfacePlacement::FullScreen,
                level: OverlayLevel::AboveStatus,
                keys: KeyPolicy::OnDemand,
                input: OverlayInput::All,
                visible_on_start: false,
                fit_height: false,
            },
        }),
        ctx: make_ctx(crate::LUAU_PANEL_SURFACE_ID),
        dispatcher: dispatcher.clone(),
    };
    panel_host.dispatch(ShellAction::ShowTooltip {
        owner_id: "omarchy.weather:refresh_btn".to_owned(),
        text: "Refresh".to_owned(),
        anchor_rect: [1480.0, 420.0, 28.0, 28.0],
        monitor_global_id: Some(11),
    });

    // Bar surface keeps `ShowTooltip` unchanged.
    let bar_host = SurfaceHost {
        component: Box::new(StubComponent {
            spec: crate::surface::SurfaceSpec {
                id: "status-bar",
                namespace: "runeshell-bar",
                placement: SurfacePlacement::Bar {
                    edge: ScreenEdge::Top,
                    height: 30.0,
                    floating_margin_x: 12.0,
                    floating_margin_y: 8.0,
                },
                level: OverlayLevel::Status,
                keys: KeyPolicy::None,
                input: OverlayInput::All,
                visible_on_start: true,
                fit_height: false,
            },
        }),
        ctx: make_ctx("status-bar"),
        dispatcher,
    };
    bar_host.dispatch(ShellAction::ShowTooltip {
        owner_id: "omarchy.weather:bar_btn".to_owned(),
        text: "Weather".to_owned(),
        anchor_rect: [960.0, 0.0, 24.0, 30.0],
        monitor_global_id: Some(11),
    });

    let actions = captured.lock().expect("lock");
    assert_eq!(actions.len(), 2);
    assert_eq!(
        actions[0],
        ShellAction::ShowPanelTooltip {
            owner_id: "omarchy.weather:refresh_btn".to_owned(),
            text: "Refresh".to_owned(),
            anchor_rect: [1480.0, 420.0, 28.0, 28.0],
            monitor_global_id: Some(11),
        }
    );
    assert_eq!(
        actions[1],
        ShellAction::ShowTooltip {
            owner_id: "omarchy.weather:bar_btn".to_owned(),
            text: "Weather".to_owned(),
            anchor_rect: [960.0, 0.0, 24.0, 30.0],
            monitor_global_id: Some(11),
        }
    );

    hub.stop();
}

#[test]
fn panel_tooltips_stay_anchored_to_panel_controls_on_top_and_left_bars_with_exclusive_zone() {
    // 1. Top bar (30px exclusive zone): panel button at monitor-local (1480, 420, 28, 28)
    //    must anchor tooltip directly below the button (y = 454), compensated by -30px -> 424.
    let dir_top = tempfile::tempdir().expect("tempdir");
    let hub_top = runeshell_services::ServiceHub::with_explicit_paths(
        runeshell_services::ThemeSource::Bundled {
            id: "tokyo-night".to_owned(),
        },
        false,
        dir_top.path().join("shell.json"),
        dir_top.path().join("shell.toml"),
        dir_top.path().join("theme"),
    );
    let (_app_top, ctrl_top) =
        crate::ShellController::headless_for_test(hub_top.clone(), Vec::new(), false);
    ctrl_top.handle_output_event(OutputChangeEvent::Added(OutputInfo {
        global_name: 11,
        connector_name: "DP-1".to_owned(),
        logical_width: 1920.0,
        logical_height: 1080.0,
        scale: 1.0,
    }));

    ctrl_top.execute_action_for_test(crate::ShellAction::ShowPanelTooltip {
        owner_id: "omarchy.weather:refresh_btn".to_owned(),
        text: "Refresh".to_owned(),
        anchor_rect: [1480.0, 420.0, 28.0, 28.0],
        monitor_global_id: Some(11),
    });

    let req_top = ctrl_top
        .latest_tooltip_request_for_test()
        .expect("pending panel tooltip on top bar");
    assert!(req_top.is_panel);
    assert_eq!(req_top.owner_id, "omarchy.weather:refresh_btn");
    assert_eq!(
        req_top.anchor_rect,
        LogicalRect {
            x: 1480.0,
            y: 420.0,
            width: 28.0,
            height: 28.0,
        },
        "panel tooltip anchor must NOT be snapped onto the bar edge"
    );
    assert_eq!(req_top.bar_edge, BarEdge::Top);
    assert_eq!(req_top.bar_exclusive_zone, 30.0);

    let est_top = estimate_tooltip_size(&req_top.text);
    let mon_rect_top = compute_request_tooltip_rect(&req_top, est_top, TOOLTIP_OFFSET_PX);
    assert_eq!(mon_rect_top.y, 420.0 + 28.0 + TOOLTIP_OFFSET_PX);
    assert_eq!(
        tooltip_overlay_placement(mon_rect_top, req_top.bar_edge, req_top.bar_exclusive_zone),
        OverlayPlacement::Rect {
            x: mon_rect_top.x,
            y: mon_rect_top.y - 30.0,
            width: mon_rect_top.width,
            height: mon_rect_top.height,
        }
    );

    // Near bottom of monitor -> panel tooltip flips cleanly above the hovered button.
    let flipped = compute_panel_tooltip_rect(
        LogicalRect {
            x: 1480.0,
            y: 1040.0,
            width: 28.0,
            height: 28.0,
        },
        (100.0, 24.0),
        (1920.0, 1080.0),
        TOOLTIP_OFFSET_PX,
    );
    assert_eq!(flipped.y, 1040.0 - TOOLTIP_OFFSET_PX - 24.0);
    hub_top.stop();

    // 2. Left bar (32px exclusive zone): panel button at monitor-local (220, 420, 28, 28)
    //    must anchor below the button (not sideways off the left bar!) and subtract 32px from x.
    let dir_left = tempfile::tempdir().expect("tempdir");
    let shell_json_left = dir_left.path().join("shell.json");
    let mut cfg_left = runeshell_services::ShellConfig::default();
    cfg_left.bar.position = runeshell_services::BarPosition::Left;
    cfg_left.save_atomic(&shell_json_left).expect("save config");

    let hub_left = runeshell_services::ServiceHub::with_explicit_paths(
        runeshell_services::ThemeSource::Bundled {
            id: "tokyo-night".to_owned(),
        },
        false,
        shell_json_left,
        dir_left.path().join("shell.toml"),
        dir_left.path().join("theme"),
    );
    let (_app_left, ctrl_left) =
        crate::ShellController::headless_for_test(hub_left.clone(), Vec::new(), false);
    ctrl_left.handle_output_event(OutputChangeEvent::Added(OutputInfo {
        global_name: 12,
        connector_name: "DP-1".to_owned(),
        logical_width: 1920.0,
        logical_height: 1080.0,
        scale: 1.0,
    }));

    ctrl_left.execute_action_for_test(crate::ShellAction::ShowPanelTooltip {
        owner_id: "omarchy.network:scan_btn".to_owned(),
        text: "Rescan Wi-Fi".to_owned(),
        anchor_rect: [220.0, 420.0, 28.0, 28.0],
        monitor_global_id: Some(12),
    });

    let req_left = ctrl_left
        .latest_tooltip_request_for_test()
        .expect("pending panel tooltip on left bar");
    assert!(req_left.is_panel);
    assert_eq!(req_left.bar_edge, BarEdge::Left);
    assert_eq!(req_left.bar_exclusive_zone, 32.0);
    assert_eq!(req_left.anchor_rect.x, 220.0);
    assert_eq!(req_left.anchor_rect.y, 420.0);

    let est_left = estimate_tooltip_size(&req_left.text);
    let mon_rect_left = compute_request_tooltip_rect(&req_left, est_left, TOOLTIP_OFFSET_PX);
    assert_eq!(mon_rect_left.y, 420.0 + 28.0 + TOOLTIP_OFFSET_PX);
    assert_eq!(
        tooltip_overlay_placement(
            mon_rect_left,
            req_left.bar_edge,
            req_left.bar_exclusive_zone
        ),
        OverlayPlacement::Rect {
            x: mon_rect_left.x - 32.0,
            y: mon_rect_left.y,
            width: mon_rect_left.width,
            height: mon_rect_left.height,
        }
    );
    hub_left.stop();
}

#[test]
fn show_tooltip_pre_layout_fallback_resolves_composite_ext_node_owner_id() {
    use crate::overlay_host::BarWidgetAnchor;

    let dir = tempfile::tempdir().expect("tempdir");
    let shell_json = dir.path().join("shell.json");
    let mut cfg = runeshell_services::ShellConfig::default();
    cfg.bar
        .layout
        .right
        .push(runeshell_services::WidgetEntry::new("omarchy.network"));
    cfg.bar
        .layout
        .left
        .push(runeshell_services::WidgetEntry::new("omarchy.workspaces"));
    cfg.save_atomic(&shell_json).expect("write shell.json");

    let hub = runeshell_services::ServiceHub::with_explicit_paths(
        runeshell_services::ThemeSource::Bundled {
            id: "tokyo-night".to_owned(),
        },
        false,
        shell_json,
        dir.path().join("shell.toml"),
        dir.path().join("theme"),
    );

    let (_app, ctrl) = crate::ShellController::headless_for_test(hub.clone(), Vec::new(), false);
    ctrl.handle_output_event(OutputChangeEvent::Added(OutputInfo {
        global_name: 21,
        connector_name: "DP-1".to_owned(),
        logical_width: 1920.0,
        logical_height: 1080.0,
        scale: 1.0,
    }));

    // 1. Pre-layout (`0x0`) without recorded anchors: composite `"omarchy.network:network_bar_btn"`
    //    must resolve `bar.layout` section `Right` (near x = 1872), NOT default `Center` (x = 940).
    ctrl.execute_action_for_test(crate::ShellAction::ShowTooltip {
        owner_id: "omarchy.network:network_bar_btn".to_owned(),
        text: "Ethernet".to_owned(),
        anchor_rect: [0.0, 0.0, 0.0, 0.0],
        monitor_global_id: Some(21),
    });
    let fallback_req = ctrl
        .latest_tooltip_request_for_test()
        .expect("fallback tooltip request");
    assert_eq!(fallback_req.owner_id, "omarchy.network:network_bar_btn");
    assert!(
        fallback_req.anchor_rect.x > 1800.0,
        "expected Right-zone fallback anchor for composite owner_id, got {:?}",
        fallback_req.anchor_rect
    );

    // 2. Pre-layout (`0x0`) with a recorded bar anchor under extension ID `"omarchy.network"`:
    //    composite `"omarchy.network:network_bar_btn"` must find that recorded anchor!
    ctrl.bar_anchors().record(BarWidgetAnchor {
        owner_id: "omarchy.network".to_owned(),
        monitor_name: "DP-1".to_owned(),
        monitor_global_id: Some(21),
        section: BarSection::Right,
        order: 0,
        rect: LogicalRect {
            x: 1742.0,
            y: 0.0,
            width: 30.0,
            height: 30.0,
        },
        has_panel: true,
    });
    ctrl.execute_action_for_test(crate::ShellAction::ShowTooltip {
        owner_id: "omarchy.network:network_bar_btn".to_owned(),
        text: "Ethernet · 1000 Mbps".to_owned(),
        anchor_rect: [0.0, 0.0, 0.0, 0.0],
        monitor_global_id: Some(21),
    });
    let anchored_req = ctrl
        .latest_tooltip_request_for_test()
        .expect("anchored tooltip request");
    assert_eq!(anchored_req.owner_id, "omarchy.network:network_bar_btn");
    assert_eq!(anchored_req.anchor_rect.x, 1742.0);
    assert_eq!(anchored_req.anchor_rect.width, 30.0);

    hub.stop();
}

#[test]
fn tooltip_manager_sync_owner_texts_updates_visible_pending_noop_and_empty_dismiss() {
    let t0 = Instant::now();
    let mgr = TooltipManager::headless();

    // 1. Idle -> no-op.
    assert!(!mgr.sync_owner_texts(&[(
        "omarchy.workspaces:ws-2".to_owned(),
        "Workspace 2 (dwindle)".to_owned(),
    )]));
    assert_eq!(mgr.active_rect(), None);

    // 2. Pending (pre-delay) tooltip updates in place without resetting the 400ms delay so when
    //    the reveal timer fires it displays the refreshed text immediately.
    let pending_req = sample_tooltip("omarchy.workspaces:ws-2", "Workspace 2 (master)", 500.0);
    assert_eq!(
        mgr.hover_enter(pending_req, t0),
        TooltipCommand::ScheduleTick(t0 + TOOLTIP_INITIAL_DELAY)
    );
    assert_eq!(mgr.active_rect(), None);

    // Unrelated owner or unchanged trimmed text -> no-op.
    assert!(!mgr.sync_owner_texts(&[("omarchy.clock:btn".to_owned(), "12:00".to_owned(),)]));
    assert!(!mgr.sync_owner_texts(&[(
        "omarchy.workspaces:ws-2".to_owned(),
        "  Workspace 2 (master)  ".to_owned(),
    )]));

    // Updated text while still pending -> returns true, updates request text, stays pending.
    assert!(mgr.sync_owner_texts(&[(
        "omarchy.workspaces:ws-2".to_owned(),
        "Workspace 2 (dwindle)".to_owned(),
    )]));
    assert_eq!(
        mgr.pending_or_visible_request()
            .as_ref()
            .map(|r| r.text.as_str()),
        Some("Workspace 2 (dwindle)")
    );
    assert_eq!(mgr.active_rect(), None);

    // Reveal at t0 + 400ms -> shows updated `"Workspace 2 (dwindle)"`.
    let t_show = t0 + TOOLTIP_INITIAL_DELAY;
    let shown = mgr.tick(t_show);
    match &shown {
        TooltipCommand::Show(req) => assert_eq!(req.text, "Workspace 2 (dwindle)"),
        other => panic!("expected Show with updated pending text, got {other:?}"),
    }
    let rect_dwindle = mgr.active_rect().expect("visible rect after reveal");
    let expected_dwindle = compute_request_tooltip_rect(
        &mgr.pending_or_visible_request().expect("visible request"),
        estimate_tooltip_size("Workspace 2 (dwindle)"),
        TOOLTIP_OFFSET_PX,
    );
    assert_eq!(rect_dwindle, expected_dwindle);

    // 3. Visible tooltip unchanged -> returns false (zero redraws).
    assert!(!mgr.sync_owner_texts(&[(
        "omarchy.workspaces:ws-2".to_owned(),
        "Workspace 2 (dwindle)".to_owned(),
    )]));
    assert!(!mgr.sync_owner_texts(&[(
        "omarchy.workspaces:ws-3".to_owned(),
        "Workspace 3".to_owned(),
    )]));

    // 4. Visible tooltip text changes to a shorter string ("Workspace 2 (master)") and then to a
    //    longer string -> updates text in place AND resizes/recenters overlay rect & placement.
    assert!(mgr.sync_owner_texts(&[(
        "omarchy.workspaces:ws-2".to_owned(),
        "Workspace 2 (master)".to_owned(),
    )]));
    let rect_master = mgr.active_rect().expect("visible rect after shrink");
    assert_eq!(
        mgr.pending_or_visible_request()
            .as_ref()
            .map(|r| r.text.as_str()),
        Some("Workspace 2 (master)")
    );
    assert!(
        rect_master.width < rect_dwindle.width,
        "shorter tooltip should shrink width ({} < {})",
        rect_master.width,
        rect_dwindle.width
    );
    assert_eq!(
        rect_master,
        compute_request_tooltip_rect(
            &mgr.pending_or_visible_request().expect("visible request"),
            estimate_tooltip_size("Workspace 2 (master)"),
            TOOLTIP_OFFSET_PX,
        )
    );

    let long_label = "Workspace 2 (scrolling layout with extra status)";
    assert!(mgr.sync_owner_texts(&[("omarchy.workspaces:ws-2".to_owned(), long_label.to_owned())]));
    let rect_long = mgr.active_rect().expect("visible rect after widen");
    assert!(
        rect_long.width > rect_dwindle.width,
        "longer tooltip should widen box ({} > {})",
        rect_long.width,
        rect_dwindle.width
    );
    assert!(
        rect_long.x < rect_master.x,
        "widened tooltip centered over anchor x=500 should shift x left ({} < {})",
        rect_long.x,
        rect_master.x
    );
    assert_eq!(
        mgr.active_placement(),
        Some(tooltip_overlay_placement(rect_long, BarEdge::Top, 30.0))
    );

    // Surface/monitor filtering protects against cross-monitor / panel clobbering.
    assert!(!mgr.sync_owner_texts_for_surface(
        Some(99),
        false,
        &[(
            "omarchy.workspaces:ws-2".to_owned(),
            "Wrong monitor".to_owned()
        )],
    ));
    assert!(!mgr.sync_owner_texts_for_surface(
        Some(7),
        true,
        &[(
            "omarchy.workspaces:ws-2".to_owned(),
            "Wrong surface kind".to_owned()
        )],
    ));
    assert_eq!(
        mgr.pending_or_visible_request()
            .as_ref()
            .map(|r| r.text.as_str()),
        Some(long_label)
    );

    // 5. Empty or whitespace-only updated text dismisses cleanly.
    assert!(mgr.sync_owner_texts(&[("omarchy.workspaces:ws-2".to_owned(), "   ".to_owned())]));
    assert_eq!(mgr.pending_or_visible_request(), None);
    assert_eq!(mgr.active_rect(), None);
    assert_eq!(mgr.active_placement(), None);

    // Single-owner helper dismisses pending tooltip cleanly when text becomes empty.
    assert_eq!(
        mgr.hover_enter(sample_tooltip("omarchy.power:btn", "92%", 1600.0), t_show),
        TooltipCommand::ScheduleTick(t_show + TOOLTIP_INITIAL_DELAY)
    );
    assert!(mgr.sync_owner_text("omarchy.power:btn", ""));
    assert_eq!(mgr.pending_or_visible_request(), None);
}

#[test]
fn tooltip_manager_sync_end_to_end_with_omarchy_workspaces_owner_id_parity() {
    use std::path::PathBuf;
    use std::sync::Arc;

    use runeshell_luau::{
        ExtensionManager, HostBridge, HostResult, ManifestSource, MonitorCtx, ProcessRunOutput,
        ProcessRunRequest, ServiceDomain, ViewNode,
    };

    struct WorkspacesMockBridge;
    impl HostBridge for WorkspacesMockBridge {
        fn fs_exists(&self, _ext_id: &str, _path: &str) -> HostResult<bool> {
            Ok(false)
        }

        fn fs_write_atomic(&self, _ext_id: &str, _path: &str, _data: &[u8]) -> HostResult<()> {
            Ok(())
        }

        fn process_run(
            &self,
            _ext_id: &str,
            request: ProcessRunRequest,
        ) -> HostResult<ProcessRunOutput> {
            if request.program == "omarchy-hyprland-workspace-layout-current" {
                return Ok(ProcessRunOutput {
                    exit_code: 0,
                    stdout: "master\n".to_owned(),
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

        fn service_call(
            &self,
            _ext_id: &str,
            domain: ServiceDomain,
            method: &str,
            _params: serde_json::Value,
        ) -> HostResult<serde_json::Value> {
            if domain == ServiceDomain::Hyprland {
                return match method {
                    "workspaces" => Ok(serde_json::json!([
                        { "id": 1, "name": "1", "windows": 2, "monitor": "DP-1" },
                        { "id": 2, "name": "2", "windows": 1, "monitor": "DP-1" },
                    ])),
                    "monitors" => Ok(serde_json::json!([
                        { "name": "DP-1", "active_workspace_id": 1 }
                    ])),
                    "eval" => Ok(serde_json::json!("ok")),
                    _ => Ok(serde_json::Value::Null),
                };
            }
            Ok(serde_json::Value::Null)
        }
    }

    fn collect_node_tooltips(
        node: &ViewNode,
        ext_id: &str,
        path: &str,
        out: &mut Vec<(String, String)>,
    ) {
        let props = match node {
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
            | ViewNode::Canvas { props, .. } => props,
        };
        if let Some(tip) = &props.events.tooltip {
            let owner_id = match props.events.key.as_deref() {
                Some(k) if !k.is_empty() => format!("{ext_id}:{k}"),
                _ => format!("{ext_id}:n{path}"),
            };
            out.push((owner_id, tip.clone()));
        }
        if let ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. }
        | ViewNode::Box { children, .. } = node
        {
            for (idx, child) in children.iter().enumerate() {
                collect_node_tooltips(child, ext_id, &format!("{path}.{idx}"), out);
            }
        }
    }

    let ext_dir =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions/omarchy.workspaces");
    let mut mgr = ExtensionManager::new(Arc::new(WorkspacesMockBridge));
    mgr.load_extension_dir(&ext_dir, ManifestSource::Bundled)
        .expect("load bundled omarchy.workspaces");

    let mon_ctx = MonitorCtx {
        monitor_name: "DP-1".to_owned(),
        width: 1920,
        height: 1080,
        scale: 1.0,
        bar_position: "top".to_owned(),
        bar_thickness: 30.0,
        font_scale: 1.0,
        vertical: false,
        panel_open: false,
        fullscreen: false,
        reduce_motion: false,
    };

    let initial_node = mgr
        .render_bar("omarchy.workspaces", &mon_ctx)
        .expect("initial workspace bar node");
    let mut initial_tips = Vec::new();
    collect_node_tooltips(&initial_node, "omarchy.workspaces", "0", &mut initial_tips);

    let (ws1_owner, ws1_initial_text) = initial_tips
        .iter()
        .find(|(owner, _)| owner == "omarchy.workspaces:ws-1")
        .expect("workspace 1 tooltip entry")
        .clone();
    assert_eq!(ws1_owner, "omarchy.workspaces:ws-1");
    assert_eq!(ws1_initial_text, "Workspace 1 (master)");

    let tooltips = TooltipManager::headless();
    let t0 = Instant::now();
    let _ = tooltips.hover_enter(sample_tooltip(&ws1_owner, &ws1_initial_text, 40.0), t0);
    let _ = tooltips.tick(t0 + TOOLTIP_INITIAL_DELAY);
    let rect_before = tooltips.active_rect().expect("visible tooltip rect");

    // Clicking active workspace 1 cycles layout from `master` -> `dwindle` while still hovered.
    mgr.on_action(
        "omarchy.workspaces",
        "toggle_layout",
        serde_json::json!({ "id": 1, "monitor": "DP-1" }),
    )
    .expect("toggle_layout action");
    let updated_node = mgr
        .render_bar("omarchy.workspaces", &mon_ctx)
        .expect("updated workspace bar node");
    let mut updated_tips = Vec::new();
    collect_node_tooltips(&updated_node, "omarchy.workspaces", "0", &mut updated_tips);

    assert!(tooltips.sync_owner_texts(&updated_tips));
    assert_eq!(
        tooltips
            .pending_or_visible_request()
            .as_ref()
            .map(|r| r.text.as_str()),
        Some("Workspace 1 (dwindle)")
    );
    let rect_after = tooltips.active_rect().expect("resized tooltip rect");
    assert!(
        rect_after.width > rect_before.width,
        "switching master -> dwindle should widen tooltip ({} > {})",
        rect_after.width,
        rect_before.width
    );
}

#[test]
fn appearance_settings_changed_hook_reloads_theme_and_syncs_surfaces() {
    let dir = tempfile::tempdir().expect("tempdir");
    let hub = runeshell_services::ServiceHub::with_explicit_paths(
        runeshell_services::ThemeSource::Bundled {
            id: "tokyo-night".to_owned(),
        },
        false,
        dir.path().join("shell.json"),
        dir.path().join("shell.toml"),
        dir.path().join("theme"),
    );

    let (_app, ctrl) = crate::ShellController::headless_for_test(hub.clone(), Vec::new(), false);
    let before = hub.snapshot();

    let on_changed = ctrl.appearance_settings_changed_hook();
    on_changed(&startmenu_style::LauncherSettings::default());

    let after = hub.snapshot();
    assert!(
        after.slices.theme > before.slices.theme,
        "Appearance settings change must reload ServiceHub theme slice ({} > {})",
        after.slices.theme,
        before.slices.theme
    );
    assert!(after.revision > before.revision);

    hub.stop();
}

#[test]
fn bar_shadow_bleed_preserves_exclusive_zone_switches_input_and_translates_all_edges() {
    use crate::host::effective_bar_input_with_bleed;
    use crate::overlay_host::translate_bar_rect_to_monitor_with_bleed;
    use crate::surface::compute_bar_bleed_insets;

    let mon = (1920.0, 1080.0);
    let docked = ShellPrefs {
        floating_bar: false,
    };
    let floating = ShellPrefs { floating_bar: true };
    let bleed = 24.0;
    let small_bleed = 6.0;

    // 1. Exclusive zone stays strictly at thickness (30px docked, None floating) even with bleed.
    let top_bar = SurfacePlacement::Bar {
        edge: ScreenEdge::Top,
        height: 30.0,
        floating_margin_x: 12.0,
        floating_margin_y: 8.0,
    };
    assert_eq!(
        top_bar.exclusive_zone_edge(&docked),
        Some((BarEdge::Top, 30))
    );
    assert_eq!(top_bar.exclusive_zone_edge(&floating), None);

    // Docked Top with bleed: height expands to 30 + 24 = 54, native margin stays 0.0.
    let (size_top_d, place_top_d) = top_bar.resolve_with_bleed(mon, &docked, bleed);
    assert_eq!(size_top_d, (1920.0, 54.0));
    assert_eq!(
        place_top_d,
        OverlayPlacement::Edge {
            edge: ScreenEdge::Top,
            margin: 0.0,
            align: Align::Center,
            inset: 0.0,
        }
    );

    // Floating Top with large bleed (24 > margins 12/8): expands outer by 8, side by 12, inward by 24.
    // Surface = (1896 + 24, 30 + 8 + 24) = (1920, 62), margin = 8 - 8 = 0, inset = 12 - 12 = 0.
    let (size_top_f, place_top_f) = top_bar.resolve_with_bleed(mon, &floating, bleed);
    assert_eq!(size_top_f, (1920.0, 62.0));
    assert_eq!(
        place_top_f,
        OverlayPlacement::Edge {
            edge: ScreenEdge::Top,
            margin: 0.0,
            align: Align::Center,
            inset: 0.0,
        }
    );

    // Floating Top with small bleed (6 < margins 12/8): expands 6px on all 4 sides.
    // Surface = (1896 + 12, 30 + 6 + 6) = (1908, 42), margin = 8 - 6 = 2, inset = 12 - 6 = 6.
    let (size_top_fs, place_top_fs) = top_bar.resolve_with_bleed(mon, &floating, small_bleed);
    assert_eq!(size_top_fs, (1908.0, 42.0));
    assert_eq!(
        place_top_fs,
        OverlayPlacement::Edge {
            edge: ScreenEdge::Top,
            margin: 2.0,
            align: Align::Center,
            inset: 6.0,
        }
    );

    // Bottom bar (docked & floating) with bleed: exclusive zone docked-only, 4-sided expansion when floating.
    let bottom_bar = SurfacePlacement::Bar {
        edge: ScreenEdge::Bottom,
        height: 30.0,
        floating_margin_x: 12.0,
        floating_margin_y: 8.0,
    };
    assert_eq!(bottom_bar.exclusive_zone_edge(&floating), None);
    let (size_bot_d, place_bot_d) = bottom_bar.resolve_with_bleed(mon, &docked, bleed);
    assert_eq!(size_bot_d, (1920.0, 54.0));
    assert_eq!(
        place_bot_d,
        OverlayPlacement::Edge {
            edge: ScreenEdge::Bottom,
            margin: 0.0,
            align: Align::Center,
            inset: 0.0,
        }
    );
    let (size_bot_f, place_bot_f) = bottom_bar.resolve_with_bleed(mon, &floating, small_bleed);
    assert_eq!(size_bot_f, (1908.0, 42.0));
    assert_eq!(
        place_bot_f,
        OverlayPlacement::Edge {
            edge: ScreenEdge::Bottom,
            margin: 2.0,
            align: Align::Center,
            inset: 6.0,
        }
    );

    // Left / Right vertical bars (docked & floating) with bleed now use native `ScreenEdge::{Left, Right}`.
    let left_bar = SurfacePlacement::BarEdge {
        edge: BarEdge::Left,
        thickness: 32.0,
        floating_margin_x: 8.0,
        floating_margin_y: 12.0,
    };
    assert_eq!(
        left_bar.exclusive_zone_edge(&docked),
        Some((BarEdge::Left, 32))
    );
    assert_eq!(left_bar.exclusive_zone_edge(&floating), None);
    let (size_l_d, place_l_d) = left_bar.resolve_with_bleed(mon, &docked, bleed);
    assert_eq!(size_l_d, (56.0, 1080.0));
    assert_eq!(
        place_l_d,
        OverlayPlacement::Edge {
            edge: ScreenEdge::Left,
            margin: 0.0,
            align: Align::Center,
            inset: 0.0,
        }
    );
    // Floating Left with small_bleed=6: outer=6, side=6, inward=6 -> w=44, h=1068, margin=8-6=2, inset=12-6=6.
    let (size_l_f, place_l_f) = left_bar.resolve_with_bleed(mon, &floating, small_bleed);
    assert_eq!(size_l_f, (44.0, 1068.0));
    assert_eq!(
        place_l_f,
        OverlayPlacement::Edge {
            edge: ScreenEdge::Left,
            margin: 2.0,
            align: Align::Center,
            inset: 6.0,
        }
    );

    let right_bar = SurfacePlacement::BarEdge {
        edge: BarEdge::Right,
        thickness: 32.0,
        floating_margin_x: 8.0,
        floating_margin_y: 12.0,
    };
    assert_eq!(
        right_bar.exclusive_zone_edge(&docked),
        Some((BarEdge::Right, 32))
    );
    assert_eq!(right_bar.exclusive_zone_edge(&floating), None);
    let (size_r_d, place_r_d) = right_bar.resolve_with_bleed(mon, &docked, bleed);
    assert_eq!(size_r_d, (56.0, 1080.0));
    assert_eq!(
        place_r_d,
        OverlayPlacement::Edge {
            edge: ScreenEdge::Right,
            margin: 0.0,
            align: Align::Center,
            inset: 0.0,
        }
    );
    // Floating Right with bleed=24: outer=8, side=12, inward=24 -> w=64, h=1080, margin=0, inset=0.
    let (size_r_f, place_r_f) = right_bar.resolve_with_bleed(mon, &floating, bleed);
    assert_eq!(size_r_f, (64.0, 1080.0));
    assert_eq!(
        place_r_f,
        OverlayPlacement::Edge {
            edge: ScreenEdge::Right,
            margin: 0.0,
            align: Align::Center,
            inset: 0.0,
        }
    );

    // 2. Input policy switches All -> Regions when bleed > 0, preserves None under fullscreen.
    assert_eq!(
        effective_bar_input_with_bleed(OverlayInput::All, false, false, 0.0),
        OverlayInput::All
    );
    assert_eq!(
        effective_bar_input_with_bleed(OverlayInput::All, false, false, 24.0),
        OverlayInput::Regions
    );
    assert_eq!(
        effective_bar_input_with_bleed(OverlayInput::All, true, false, 24.0),
        OverlayInput::None
    );
    assert_eq!(
        effective_bar_input_with_bleed(OverlayInput::All, true, true, 24.0),
        OverlayInput::Regions
    );

    // 3. Coordinate translation stays pixel-accurate across all 4 edges in docked & floating modes.
    let top_rect = translate_bar_rect_to_monitor_with_bleed(
        LogicalRect {
            x: 900.0,
            y: 0.0,
            width: 120.0,
            height: 30.0,
        },
        BarEdge::Top,
        30.0,
        None,
        mon,
        bleed,
    );
    assert_eq!(top_rect.x, 900.0);
    assert_eq!(top_rect.y, 0.0);

    let bot_rect = translate_bar_rect_to_monitor_with_bleed(
        LogicalRect {
            x: 900.0,
            y: bleed,
            width: 120.0,
            height: 30.0,
        },
        BarEdge::Bottom,
        30.0,
        None,
        mon,
        bleed,
    );
    assert_eq!(bot_rect.x, 900.0);
    assert_eq!(bot_rect.y, 1050.0);

    let left_rect = translate_bar_rect_to_monitor_with_bleed(
        LogicalRect {
            x: 0.0,
            y: 400.0,
            width: 32.0,
            height: 40.0,
        },
        BarEdge::Left,
        32.0,
        None,
        mon,
        bleed,
    );
    assert_eq!(left_rect.x, 0.0);
    assert_eq!(left_rect.y, 400.0);

    let right_rect = translate_bar_rect_to_monitor_with_bleed(
        LogicalRect {
            x: bleed,
            y: 400.0,
            width: 32.0,
            height: 40.0,
        },
        BarEdge::Right,
        32.0,
        None,
        mon,
        bleed,
    );
    assert_eq!(right_rect.x, 1888.0);
    assert_eq!(right_rect.y, 400.0);

    // Floating Top/Bottom/Left/Right (both small_bleed < margins and bleed > margins).
    let fm = Some((12.0, 8.0));
    for b in [small_bleed, bleed] {
        let ins_top = compute_bar_bleed_insets(BarEdge::Top, mon, fm, b);
        let f_top = translate_bar_rect_to_monitor_with_bleed(
            LogicalRect {
                x: ins_top.side + 900.0,
                y: ins_top.outer,
                width: 120.0,
                height: 30.0,
            },
            BarEdge::Top,
            30.0,
            fm,
            mon,
            b,
        );
        assert_eq!(f_top.x, 912.0, "floating Top x with bleed={b}");
        assert_eq!(f_top.y, 8.0, "floating Top y with bleed={b}");

        let ins_bot = compute_bar_bleed_insets(BarEdge::Bottom, mon, fm, b);
        let f_bot = translate_bar_rect_to_monitor_with_bleed(
            LogicalRect {
                x: ins_bot.side + 900.0,
                y: ins_bot.inward,
                width: 120.0,
                height: 30.0,
            },
            BarEdge::Bottom,
            30.0,
            fm,
            mon,
            b,
        );
        assert_eq!(f_bot.x, 912.0, "floating Bottom x with bleed={b}");
        assert_eq!(f_bot.y, 1042.0, "floating Bottom y with bleed={b}");

        let ins_l = compute_bar_bleed_insets(BarEdge::Left, mon, Some((8.0, 12.0)), b);
        let f_left = translate_bar_rect_to_monitor_with_bleed(
            LogicalRect {
                x: ins_l.outer,
                y: ins_l.side + 400.0,
                width: 32.0,
                height: 40.0,
            },
            BarEdge::Left,
            32.0,
            Some((8.0, 12.0)),
            mon,
            b,
        );
        assert_eq!(f_left.x, 8.0, "floating Left x with bleed={b}");
        assert_eq!(f_left.y, 412.0, "floating Left y with bleed={b}");

        let ins_r = compute_bar_bleed_insets(BarEdge::Right, mon, Some((8.0, 12.0)), b);
        let f_right = translate_bar_rect_to_monitor_with_bleed(
            LogicalRect {
                x: ins_r.inward,
                y: ins_r.side + 400.0,
                width: 32.0,
                height: 40.0,
            },
            BarEdge::Right,
            32.0,
            Some((8.0, 12.0)),
            mon,
            b,
        );
        assert_eq!(f_right.x, 1880.0, "floating Right x with bleed={b}");
        assert_eq!(f_right.y, 412.0, "floating Right y with bleed={b}");
    }
}

#[test]
fn show_tooltip_aligns_pixel_accurately_on_floating_bottom_bar_with_shadow_bleed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let shell_json = dir.path().join("shell.json");
    let mut cfg = runeshell_services::ShellConfig::default();
    cfg.bar.position = runeshell_services::BarPosition::Bottom;
    cfg.save_atomic(&shell_json).expect("write shell.json");

    let settings_path = dir.path().join("settings.toml");
    let settings = startmenu_style::LauncherSettings {
        element_shadow: true,
        bar_shadow: true,
        shadow_blur: 20.0,
        shadow_spread: 0.0,
        shadow_offset_x: 0.0,
        shadow_offset_y: 8.0,
        ..startmenu_style::LauncherSettings::default()
    };
    settings.save_to(&settings_path).expect("save settings");

    let hub = runeshell_services::ServiceHub::with_explicit_paths_and_settings(
        runeshell_services::ThemeSource::Bundled {
            id: "tokyo-night".to_owned(),
        },
        false,
        shell_json,
        dir.path().join("shell.toml"),
        dir.path().join("theme"),
        Some(settings_path),
    );
    let (_app, ctrl) = crate::ShellController::headless_for_test(hub.clone(), Vec::new(), false);
    ctrl.set_bar_floating(true);
    {
        let rt_lock = ctrl.runtime_settings();
        let mut rt = rt_lock.lock().expect("lock runtime settings");
        rt.floating_margin_x = 16.0;
        rt.floating_margin_y = 10.0;
    }

    let snap = hub.snapshot();
    let bleed = snap.theme.effects.for_bar().max_bleed_px();
    assert_eq!(bleed, 38.0);
    // On default 1440x900 monitor with floating margins (16, 10) and bleed 38:
    // side_bleed = min(38, 16) = 16, inward_bleed = 38.
    // A widget at bar-strip-relative x=600 sits at surface-local (16 + 600, 38) -> monitor (616, 900 - 30 - 10 = 860).
    ctrl.execute_action_for_test(crate::ShellAction::ShowTooltip {
        owner_id: "omarchy.clock:btn".to_owned(),
        text: "12:00".to_owned(),
        anchor_rect: [616.0, 38.0, 80.0, 30.0],
        monitor_global_id: None,
    });

    let req = ctrl
        .latest_tooltip_request_for_test()
        .expect("floating bottom tooltip request");
    assert_eq!(req.bar_edge, BarEdge::Bottom);
    assert_eq!(req.anchor_rect.x, 616.0);
    assert_eq!(req.anchor_rect.y, 860.0);
    assert_eq!(req.anchor_rect.height, 30.0);

    hub.stop();
}

#[test]
fn shell_controller_live_syncs_bar_bleed_size_input_and_preserves_launcher_inset() {
    struct StubBar;
    impl crate::ShellComponent for StubBar {
        fn spec(&self) -> crate::SurfaceSpec {
            crate::SurfaceSpec {
                id: "status-bar",
                namespace: "runeshell-bar",
                placement: SurfacePlacement::Bar {
                    edge: ScreenEdge::Top,
                    height: 30.0,
                    floating_margin_x: 10.0,
                    floating_margin_y: 8.0,
                },
                level: OverlayLevel::Status,
                keys: KeyPolicy::None,
                input: OverlayInput::All,
                visible_on_start: true,
                fit_height: false,
            }
        }

        fn view(
            &self,
            _ctx: &crate::SurfaceContext,
            _cx: &mut rune::Cx<crate::SurfaceHost>,
        ) -> rune::El {
            rune::el()
        }
    }

    let dir = tempfile::tempdir().expect("tempdir");
    let settings_path = dir.path().join("settings.toml");
    let initial_settings = startmenu_style::LauncherSettings::default();
    initial_settings
        .save_to(&settings_path)
        .expect("save initial settings");

    let hub = runeshell_services::ServiceHub::with_explicit_paths_and_settings(
        runeshell_services::ThemeSource::Bundled {
            id: "tokyo-night".to_owned(),
        },
        false,
        dir.path().join("shell.json"),
        dir.path().join("shell.toml"),
        dir.path().join("theme"),
        Some(settings_path.clone()),
    );

    let (_app, ctrl) =
        crate::ShellController::headless_for_test(hub.clone(), vec![Box::new(StubBar)], false);

    // Initially bar_glow=false, bar_shadow=false -> 30px height and OverlayInput::All.
    let snap_off = hub.snapshot();
    ctrl.sync_all_surfaces(&snap_off);
    assert_eq!(
        ctrl.surface_last_size_for_test("status-bar"),
        Some((1440.0, 30.0))
    );
    assert_eq!(
        ctrl.surface_last_exclusive_zone_for_test("status-bar"),
        Some(ExclusiveZone::Reserve(30))
    );
    assert_eq!(
        ctrl.surface_last_input_for_test("status-bar"),
        Some(OverlayInput::All)
    );
    let base_inset = ctrl.compute_launcher_top_inset(&snap_off);
    assert_eq!(base_inset, 30.0 + snap_off.geometry.gaps_out.max(0.0));

    // Enable bar drop shadow (blur=20, offset_y=12 -> bleed=42px) and reload live.
    let enabled = startmenu_style::LauncherSettings {
        element_shadow: true,
        bar_shadow: true,
        shadow_blur: 20.0,
        shadow_spread: 0.0,
        shadow_offset_x: 0.0,
        shadow_offset_y: 12.0,
        ..startmenu_style::LauncherSettings::default()
    };
    enabled.save_to(&settings_path).expect("save bar_shadow");
    hub.reload_theme();
    let snap_on = hub.snapshot();
    assert_eq!(snap_on.theme.effects.for_bar().max_bleed_px(), 42.0);
    ctrl.sync_all_surfaces(&snap_on);

    assert_eq!(
        ctrl.surface_last_size_for_test("status-bar"),
        Some((1440.0, 72.0)),
        "bar surface must expand by 42px shadow bleed"
    );
    assert_eq!(
        ctrl.surface_last_exclusive_zone_for_test("status-bar"),
        Some(ExclusiveZone::Reserve(30)),
        "42px shadow bleed must NOT inflate ExclusiveZone::Reserve past bar thickness"
    );
    assert_eq!(
        ctrl.surface_last_input_for_test("status-bar"),
        Some(OverlayInput::Regions),
        "bar surface must switch to OverlayInput::Regions when bleed > 0"
    );
    assert_eq!(
        ctrl.compute_launcher_top_inset(&snap_on),
        base_inset,
        "launcher top_inset must NOT be pushed down by shadow bleed"
    );

    // Turn bar_shadow back off -> surface shrinks to 30px and restores OverlayInput::All.
    initial_settings
        .save_to(&settings_path)
        .expect("restore default settings");
    hub.reload_theme();
    let snap_restored = hub.snapshot();
    ctrl.sync_all_surfaces(&snap_restored);
    assert_eq!(
        ctrl.surface_last_size_for_test("status-bar"),
        Some((1440.0, 30.0))
    );
    assert_eq!(
        ctrl.surface_last_input_for_test("status-bar"),
        Some(OverlayInput::All)
    );

    hub.stop();
}

#[test]
fn real_host_bridge_timer_floors_cap_ownership_and_lifecycle_reaping() {
    use std::fs;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use runeshell_luau::{
        ExtensionManager, HostBridge, MAX_TIMER_MS, MAX_TIMERS_PER_EXT, MIN_AFTER_MS, MIN_EVERY_MS,
        MIN_WALL_CLOCK_MS, ManifestSource, TimerSpec,
    };
    use runeshell_services::{ServiceHub, ThemeSource};

    let tmp = tempfile::tempdir().expect("tempdir");
    let hub = ServiceHub::with_explicit_paths(
        ThemeSource::Bundled {
            id: "catppuccin-mocha".to_owned(),
        },
        false,
        tmp.path().join("shell.json"),
        tmp.path().join("shell.toml"),
        tmp.path().join("theme"),
    );
    let bridge = Arc::new(crate::RealHostBridge::new(hub.clone()));

    // 1. TimerSpec::clamp_with_warn clamps sub-floor durations cleanly.
    assert_eq!(
        TimerSpec::EveryMs {
            interval_ms: 16,
            topic: "t".to_owned(),
        }
        .clamp_with_warn("ext.a"),
        TimerSpec::EveryMs {
            interval_ms: MIN_EVERY_MS,
            topic: "t".to_owned(),
        }
    );
    assert_eq!(
        TimerSpec::WallClock {
            step_ms: 100,
            topic: "t".to_owned(),
        }
        .clamp_with_warn("ext.a"),
        TimerSpec::WallClock {
            step_ms: MIN_WALL_CLOCK_MS,
            topic: "t".to_owned(),
        }
    );
    assert_eq!(
        TimerSpec::AfterMs {
            delay_ms: 10,
            topic: "t".to_owned(),
        }
        .clamp_with_warn("ext.a"),
        TimerSpec::AfterMs {
            delay_ms: MIN_AFTER_MS,
            topic: "t".to_owned(),
        }
    );
    // Upper-bound clamping (u64::MAX must clamp to MAX_TIMER_MS and never panic tokio::time::sleep).
    assert_eq!(
        TimerSpec::AfterMs {
            delay_ms: u64::MAX,
            topic: "t".to_owned(),
        }
        .clamp_with_warn("ext.a"),
        TimerSpec::AfterMs {
            delay_ms: MAX_TIMER_MS,
            topic: "t".to_owned(),
        }
    );
    assert_eq!(
        TimerSpec::EveryMs {
            interval_ms: u64::MAX,
            topic: "t".to_owned(),
        }
        .clamp_with_warn("ext.a"),
        TimerSpec::EveryMs {
            interval_ms: MAX_TIMER_MS,
            topic: "t".to_owned(),
        }
    );
    assert_eq!(
        TimerSpec::WallClock {
            step_ms: u64::MAX,
            topic: "t".to_owned(),
        }
        .clamp_with_warn("ext.a"),
        TimerSpec::WallClock {
            step_ms: MAX_TIMER_MS,
            topic: "t".to_owned(),
        }
    );
    // Scheduling u64::MAX directly on RealHostBridge must succeed without panicking Tokio's sleep wheel.
    let max_after = bridge
        .timer_schedule(
            "ext.max",
            TimerSpec::AfterMs {
                delay_ms: u64::MAX,
                topic: "t.max".to_owned(),
            },
        )
        .expect("u64::MAX after_ms clamped safely");
    let max_wall = bridge
        .timer_schedule(
            "ext.max",
            TimerSpec::WallClock {
                step_ms: u64::MAX,
                topic: "t.wall_max".to_owned(),
            },
        )
        .expect("u64::MAX wall_clock clamped safely");
    assert!(bridge.timer_cancel("ext.max", &max_after).expect("cancel"));
    assert!(bridge.timer_cancel("ext.max", &max_wall).expect("cancel"));

    // 2. Per-extension cap: 8 simultaneous timers succeed, 9th fails, while another extension can still schedule.
    let mut ext_a_ids = Vec::new();
    for i in 0..MAX_TIMERS_PER_EXT {
        let id = bridge
            .timer_schedule(
                "ext.a",
                TimerSpec::EveryMs {
                    interval_ms: 60_000,
                    topic: format!("topic.{i}"),
                },
            )
            .expect("within per-ext cap");
        ext_a_ids.push(id);
    }
    assert_eq!(bridge.active_timer_count_for("ext.a"), MAX_TIMERS_PER_EXT);
    let err = bridge
        .timer_schedule(
            "ext.a",
            TimerSpec::EveryMs {
                interval_ms: 60_000,
                topic: "topic.overflow".to_owned(),
            },
        )
        .expect_err("9th simultaneous timer for ext.a must be rejected");
    assert!(err.to_string().contains("maximum active timers"), "{err}");

    let ext_b_id = bridge
        .timer_schedule(
            "ext.b",
            TimerSpec::EveryMs {
                interval_ms: 60_000,
                topic: "topic.b".to_owned(),
            },
        )
        .expect("ext.b has its own quota");
    assert_eq!(bridge.active_timer_count_for("ext.b"), 1);

    // 3. Cross-extension cancel is blocked; owner cancel succeeds.
    assert!(
        !bridge
            .timer_cancel("ext.a", &ext_b_id)
            .expect("cross-ext cancel returns Ok(false)"),
        "ext.a must not cancel ext.b's timer"
    );
    assert_eq!(bridge.active_timer_count_for("ext.b"), 1);
    assert!(
        bridge
            .timer_cancel("ext.b", &ext_b_id)
            .expect("owner cancel succeeds")
    );
    assert_eq!(bridge.active_timer_count_for("ext.b"), 0);

    // 4. Completed one-shot after_ms frees its slot automatically.
    assert!(bridge.timer_cancel("ext.a", &ext_a_ids[0]).expect("cancel"));
    let _oneshot = bridge
        .timer_schedule(
            "ext.a",
            TimerSpec::AfterMs {
                delay_ms: 50,
                topic: "oneshot".to_owned(),
            },
        )
        .expect("schedule 8th timer as one-shot");
    assert_eq!(bridge.active_timer_count_for("ext.a"), MAX_TIMERS_PER_EXT);
    let deadline = Instant::now() + Duration::from_secs(2);
    while bridge.active_timer_count_for("ext.a") == MAX_TIMERS_PER_EXT && Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(15));
    }
    assert_eq!(
        bridge.active_timer_count_for("ext.a"),
        MAX_TIMERS_PER_EXT - 1,
        "completed one-shot after_ms must free its cap slot"
    );

    // 5. timer_cancel_all cancels only ext.a's remaining timers.
    let reaped = bridge.timer_cancel_all("ext.a").expect("cancel all");
    assert_eq!(reaped, MAX_TIMERS_PER_EXT - 1);
    assert_eq!(bridge.active_timer_count_for("ext.a"), 0);

    // 6. Lifecycle reaping via ExtensionManager::set_enabled(_, false) and reload_extension.
    let ext_dir = tmp.path().join("timer_ext");
    fs::create_dir_all(&ext_dir).expect("mkdir");
    fs::write(
        ext_dir.join("manifest.toml"),
        r#"
id = "test.timer_reap"
name = "Timer Reap"
version = "0.1.0"
kind = "bar_widget"
entry = "init.luau"
capabilities = ["timer"]
"#,
    )
    .expect("manifest");
    fs::write(
        ext_dir.join("init.luau"),
        r#"
local M = {}
function M.init()
    -- Intentionally do NOT implement destroy() to verify host auto-reaps leaked timers!
    shell.timer.every_ms(10, "leaked.tick")
    shell.timer.after_ms(5, "leaked.after")
    return {}
end
function M.render_bar()
    return ui.text("ok")
end
return M
"#,
    )
    .expect("init.luau");

    let ext_mgr = Arc::new(Mutex::new(ExtensionManager::new(bridge.clone())));
    bridge.attach_extensions(Arc::downgrade(&ext_mgr));
    {
        let mut mgr = ext_mgr.lock().expect("lock");
        mgr.load_extension_dir(&ext_dir, ManifestSource::Bundled)
            .expect("load timer_reap");
    }
    assert!(
        bridge.active_timer_count_for("test.timer_reap") >= 1,
        "extension must have active timers after init"
    );

    // Disable -> host automatically reaps all timers even without M.destroy().
    {
        let mut mgr = ext_mgr.lock().expect("lock");
        mgr.set_enabled("test.timer_reap", false)
            .expect("disable ext");
    }
    assert_eq!(
        bridge.active_timer_count_for("test.timer_reap"),
        0,
        "set_enabled(false) must reap all extension timers"
    );

    // Re-enable -> re-instantiates M.init() so recurring timers restart immediately!
    {
        let mut mgr = ext_mgr.lock().expect("lock");
        mgr.set_enabled("test.timer_reap", true).expect("enable");
    }
    assert!(
        bridge.active_timer_count_for("test.timer_reap") >= 1,
        "set_enabled(true) must restart extension recurring timers via M.init()"
    );

    // Reload -> old timers reaped and replaced cleanly without accumulating.
    {
        let mut mgr = ext_mgr.lock().expect("lock");
        mgr.reload_extension("test.timer_reap").expect("reload 1");
        mgr.reload_extension("test.timer_reap").expect("reload 2");
        mgr.reload_extension("test.timer_reap").expect("reload 3");
    }
    assert!(
        bridge.active_timer_count_for("test.timer_reap") <= 2,
        "repeated reload_extension must reap prior timers instead of leaking (got {})",
        bridge.active_timer_count_for("test.timer_reap")
    );

    bridge.shutdown();
    assert_eq!(bridge.active_timer_count(), 0);
    hub.stop();
}

#[test]
fn shell_controller_modal_lifecycle_mutual_exclusion_ipc_and_theme_service() {
    use std::fs;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use runeshell_luau::{ExtensionManager, ManifestSource, ServiceDomain};
    use runeshell_services::{ServiceHub, ThemeCatalogPaths, ThemeSource};

    let tmp = tempfile::tempdir().expect("tempdir");
    let catalog_paths = ThemeCatalogPaths::isolated(tmp.path(), tmp.path().join("current"));
    let nord_dir = catalog_paths.system_themes_dir.join("nord");
    let nord_bgs = nord_dir.join("backgrounds");
    fs::create_dir_all(&nord_bgs).expect("mkdir nord backgrounds");
    fs::create_dir_all(catalog_paths.current_dir.join("theme")).expect("mkdir current theme");
    let colors_toml = r##"
accent = "#88c0d0"
cursor = "#d8dee9"
foreground = "#d8dee9"
background = "#2e3440"
selection_foreground = "#2e3440"
selection_background = "#d8dee9"
color0 = "#3b4252"
color1 = "#bf616a"
color2 = "#a3be8c"
color3 = "#ebcb8b"
color4 = "#81a1c1"
color5 = "#b48ead"
color6 = "#88c0d0"
color7 = "#e5e9f0"
"##;
    fs::write(nord_dir.join("colors.toml"), colors_toml).expect("write nord colors");
    fs::write(catalog_paths.current_dir.join("theme.name"), "nord\n").expect("write theme.name");
    fs::write(
        catalog_paths.current_dir.join("theme/colors.toml"),
        colors_toml,
    )
    .expect("write current colors");
    let bg_file = nord_bgs.join("01-aurora.png");
    // Minimal 1x1 PNG bytes.
    const TINY_PNG: &[u8] = &[
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 6,
        0, 0, 0, 31, 21, 196, 137, 0, 0, 0, 13, 73, 68, 65, 84, 120, 156, 99, 248, 207, 192, 240,
        31, 0, 5, 0, 1, 255, 137, 153, 61, 29, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
    ];
    fs::write(&bg_file, TINY_PNG).expect("write bg png");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&bg_file, catalog_paths.current_dir.join("background"))
        .expect("symlink bg");

    let hub = ServiceHub::with_explicit_paths_and_catalog(
        ThemeSource::OmarchyLive,
        false,
        tmp.path().join("shell.json"),
        tmp.path().join("shell.toml"),
        None,
        catalog_paths.clone(),
    );
    let bridge = Arc::new(crate::RealHostBridge::new(hub.clone()));
    crate::wire_service_events_to_bridge(&hub, Arc::clone(&bridge));

    // Create two Luau modal extensions:
    // 1) `test.theme-picker` with command alias `picker.theme`, listening to theme/catalog events.
    // 2) `test.bg-picker` with optional `cancel = true` on_open and re-entrant `shell.ui.close_modal()`.
    let ext_root = tmp.path().join("extensions");
    let ext_a = ext_root.join("test.theme-picker");
    let ext_b = ext_root.join("test.bg-picker");
    fs::create_dir_all(&ext_a).expect("mkdir ext_a");
    fs::create_dir_all(&ext_b).expect("mkdir ext_b");
    fs::write(
        ext_a.join("manifest.toml"),
        r#"
id = "test.theme-picker"
name = "Test Theme Picker"
version = "1.0.0"
kinds = ["modal"]
capabilities = ["theme", "ui", "ipc"]

[modal]
placement = "center"
width = 800
height = 420
commands = ["picker.theme"]
"#,
    )
    .expect("write ext_a manifest");
    fs::write(
        ext_a.join("init.luau"),
        r#"
local M = {}

function M.init(_ctx)
    local s = {
        opens = 0,
        last_args = nil,
        last_gen = 0,
        closes = {},
        events = {},
    }
    shell.on("theme.changed", function(_payload)
        table.insert(s.events, "theme.changed")
    end)
    shell.on("theme.catalog_changed", function(_payload)
        table.insert(s.events, "theme.catalog_changed")
    end)
    shell.on("theme.thumbnail_ready", function(payload)
        table.insert(s.events, "thumb:" .. tostring(payload.thumbnail_path))
    end)
    return s
end

function M.on_open(state, args, modal_ctx)
    state.opens = state.opens + 1
    state.last_args = args
    state.last_gen = modal_ctx.open_generation
    return { cancel = false }
end

function M.on_close(state, reason)
    table.insert(state.closes, reason)
end

function M.on_action(_state, action_id, _payload)
    if action_id == "self_close" then
        shell.ui.close_modal("test.theme-picker", "apply")
    end
end

function M.render_modal(_state, _modal_ctx)
    return ui.text({ text = "Theme Picker" })
end

function M.on_ipc(state, action, _args)
    if action == "inspect" then
        return {
            opens = state.opens,
            last_args = state.last_args,
            last_gen = state.last_gen,
            closes = state.closes,
            events = state.events,
        }
    end
    return nil
end

return M
"#,
    )
    .expect("write ext_a init.luau");

    fs::write(
        ext_b.join("manifest.toml"),
        r#"
id = "test.bg-picker"
name = "Test Background Picker"
version = "1.0.0"
kinds = ["modal"]
capabilities = ["theme", "ui"]

[modal]
placement = "center"
commands = ["picker.bg"]
"#,
    )
    .expect("write ext_b manifest");
    fs::write(
        ext_b.join("init.luau"),
        r#"
local M = {}
function M.init(_ctx) return { closes = {} } end
function M.on_open(_state, args, _ctx)
    if type(args) == "table" and args.reject == true then
        return { cancel = true, notify = "no backgrounds" }
    end
    return { cancel = false }
end
function M.on_close(state, reason)
    table.insert(state.closes, reason)
end
function M.render_modal(_state, _ctx)
    return ui.text({ text = "Background Picker" })
end
function M.on_ipc(state, action, _args)
    if action == "closes" then return state.closes end
    return nil
end
return M
"#,
    )
    .expect("write ext_b init.luau");

    let mut mgr = ExtensionManager::new(Arc::clone(&bridge) as Arc<dyn runeshell_luau::HostBridge>);
    mgr.load_extension_dir(&ext_a, ManifestSource::Bundled)
        .expect("load ext_a");
    mgr.load_extension_dir(&ext_b, ManifestSource::Bundled)
        .expect("load ext_b");
    let extensions = Arc::new(Mutex::new(mgr));
    bridge.attach_extensions(Arc::downgrade(&extensions));

    let modal_stub = Box::new(StubComponent {
        spec: crate::surface::SurfaceSpec {
            id: crate::LUAU_MODAL_SURFACE_ID,
            namespace: "runeshell-modal",
            placement: SurfacePlacement::FullScreen,
            level: OverlayLevel::AboveStatus,
            keys: KeyPolicy::Exclusive,
            input: OverlayInput::All,
            visible_on_start: false,
            fit_height: false,
        },
    });
    let panel_stub = Box::new(StubComponent {
        spec: crate::surface::SurfaceSpec {
            id: "quick-panel",
            namespace: "runeshell-panel",
            placement: SurfacePlacement::Edge {
                edge: ScreenEdge::Top,
                margin: 34.0,
                align: Align::End,
                inset: 12.0,
                size: (320.0, 360.0),
            },
            level: OverlayLevel::AboveStatus,
            keys: KeyPolicy::OnDemand,
            input: OverlayInput::All,
            visible_on_start: false,
            fit_height: true,
        },
    });
    let active_modal = Arc::new(Mutex::new(None));
    let (_app, ctrl) = crate::ShellController::headless_for_test_with_modal(
        hub.clone(),
        vec![modal_stub, panel_stub],
        true,
        Arc::clone(&extensions),
        Arc::clone(&active_modal),
    );
    bridge.attach_controller(Arc::downgrade(&ctrl));

    // 1. Verify `RealHostBridge` `ServiceDomain::Theme` queries & live preview/catalog events.
    let listed = runeshell_luau::HostBridge::service_call(
        bridge.as_ref(),
        "test.theme-picker",
        ServiceDomain::Theme,
        "list",
        serde_json::Value::Null,
    )
    .expect("theme.list");
    assert_eq!(listed.as_array().map(Vec::len), Some(1));
    assert_eq!(listed[0]["slug"], "nord");

    let bgs = runeshell_luau::HostBridge::service_call(
        bridge.as_ref(),
        "test.theme-picker",
        ServiceDomain::Theme,
        "backgrounds",
        serde_json::json!({ "theme": "nord" }),
    )
    .expect("theme.backgrounds");
    assert_eq!(bgs.as_array().map(Vec::len), Some(1));

    let cur_bg = runeshell_luau::HostBridge::service_call(
        bridge.as_ref(),
        "test.theme-picker",
        ServiceDomain::Theme,
        "current_background",
        serde_json::Value::Null,
    )
    .expect("theme.current_background");
    assert!(cur_bg.as_str().is_some());

    let preview_ok = runeshell_luau::HostBridge::service_call(
        bridge.as_ref(),
        "test.theme-picker",
        ServiceDomain::Theme,
        "preview_colors",
        serde_json::json!("nord"),
    )
    .expect("theme.preview_colors");
    assert_eq!(preview_ok, serde_json::Value::Bool(true));
    assert_eq!(hub.preview_theme_slug().as_deref(), Some("nord"));

    // Revert preview and invalidate catalog -> verify events fan out to subscribed extension.
    let _ = runeshell_luau::HostBridge::service_call(
        bridge.as_ref(),
        "test.theme-picker",
        ServiceDomain::Theme,
        "preview_colors",
        serde_json::Value::Null,
    )
    .expect("revert preview");
    let _ = hub.theme_catalog().invalidate_cache();

    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let info = extensions
            .lock()
            .expect("lock")
            .on_ipc("test.theme-picker", "inspect", vec![])
            .expect("inspect");
        let events = info["events"].as_array().cloned().unwrap_or_default();
        if events.iter().any(|e| e == "theme.changed")
            && events.iter().any(|e| e == "theme.catalog_changed")
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for theme.changed + theme.catalog_changed events: {events:?}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    // 2. Mutual exclusion: open Start Menu + quick-panel + popout, then IPC `shell open-modal picker.theme`.
    assert!(ctrl.show_launcher_route("root"));
    assert!(ctrl.is_launcher_visible());
    assert!(
        ctrl.set_surface_visible("quick-panel", true)
            .expect("show qp")
    );
    ctrl.execute_action_for_test(crate::ShellAction::RequestPopout {
        owner_id: "omarchy.clock".to_owned(),
        anchor_rect: [900.0, 0.0, 80.0, 26.0],
        monitor_global_id: None,
    });
    assert_eq!(ctrl.active_popout_owner().as_deref(), Some("omarchy.clock"));

    let open_resp = ctrl.dispatch_ipc_for_test(runeshell_ipc::Request::Dispatch {
        target: "shell".to_owned(),
        action: "open-modal".to_owned(),
        args: vec!["picker.theme".to_owned(), r#"{"filter":"ever"}"#.to_owned()],
    });
    assert!(
        matches!(open_resp, runeshell_ipc::Response::Ok { .. }),
        "open-modal should succeed: {open_resp:?}"
    );
    assert!(
        !ctrl.is_launcher_visible(),
        "open-modal must hide Start Menu"
    );
    assert!(
        !ctrl.visible_set().contains("quick-panel"),
        "open-modal must dismiss quick-panel"
    );
    assert_eq!(
        ctrl.active_popout_owner(),
        None,
        "open-modal must dismiss active bar popout"
    );
    assert!(
        ctrl.visible_set().contains(crate::LUAU_MODAL_SURFACE_ID),
        "luau-modal must be visible"
    );
    let active = ctrl.active_modal().expect("active modal");
    assert_eq!(active.ext_id, "test.theme-picker");
    assert_eq!(active.open_generation, 1);
    assert_eq!(active.args["filter"], "ever");

    // 3. Opening a second modal replaces the first with `on_close("replaced")`.
    let open_b = ctrl.dispatch_ipc_for_test(runeshell_ipc::Request::Dispatch {
        target: "shell".to_owned(),
        action: "open-modal".to_owned(),
        args: vec!["picker.bg".to_owned()],
    });
    assert!(matches!(open_b, runeshell_ipc::Response::Ok { .. }));
    assert_eq!(
        ctrl.active_modal().map(|m| m.ext_id),
        Some("test.bg-picker".to_owned())
    );
    let info_a = extensions
        .lock()
        .expect("lock")
        .on_ipc("test.theme-picker", "inspect", vec![])
        .expect("inspect a");
    assert_eq!(info_a["closes"], serde_json::json!(["replaced"]));

    // 4. Showing Start Menu closes the active modal with `"replaced"`.
    assert!(ctrl.show_launcher_route("root"));
    assert!(ctrl.is_launcher_visible());
    assert!(ctrl.active_modal().is_none());
    assert!(!ctrl.visible_set().contains(crate::LUAU_MODAL_SURFACE_ID));
    let closes_b = extensions
        .lock()
        .expect("lock")
        .on_ipc("test.bg-picker", "closes", vec![])
        .expect("closes b");
    assert_eq!(closes_b, serde_json::json!(["replaced"]));

    // 5. `on_open` returning `{ cancel = true }` aborts without showing `luau-modal`.
    let cancel_resp = ctrl.dispatch_ipc_for_test(runeshell_ipc::Request::Dispatch {
        target: "shell".to_owned(),
        action: "open-modal".to_owned(),
        args: vec!["picker.bg".to_owned(), r#"{"reject":true}"#.to_owned()],
    });
    assert!(matches!(
        cancel_resp,
        runeshell_ipc::Response::Ok {
            data: Some(ref d),
            ..
        } if d["open"] == false
    ));
    assert!(ctrl.active_modal().is_none());
    assert!(!ctrl.visible_set().contains(crate::LUAU_MODAL_SURFACE_ID));

    // 6. `toggle-modal` opens on first call and closes with `"ipc"` on second call.
    let t1 = ctrl.dispatch_ipc_for_test(runeshell_ipc::Request::Dispatch {
        target: "shell".to_owned(),
        action: "toggle-modal".to_owned(),
        args: vec!["picker.theme".to_owned()],
    });
    assert!(matches!(
        t1,
        runeshell_ipc::Response::Ok {
            data: Some(ref d),
            ..
        } if d["open"] == true
    ));
    assert!(ctrl.visible_set().contains(crate::LUAU_MODAL_SURFACE_ID));

    let t2 = ctrl.dispatch_ipc_for_test(runeshell_ipc::Request::Dispatch {
        target: "shell".to_owned(),
        action: "toggle-modal".to_owned(),
        args: vec!["picker.theme".to_owned()],
    });
    assert!(matches!(
        t2,
        runeshell_ipc::Response::Ok {
            data: Some(ref d),
            ..
        } if d["open"] == false
    ));
    assert!(ctrl.active_modal().is_none());
    assert!(!ctrl.visible_set().contains(crate::LUAU_MODAL_SURFACE_ID));

    // 7. Re-entrant `shell.ui.close_modal()` called from inside Luau `on_action` never deadlocks.
    assert_eq!(
        ctrl.open_modal("test.theme-picker", serde_json::json!({}), None),
        Ok(true)
    );
    extensions
        .lock()
        .expect("lock")
        .on_action("test.theme-picker", "self_close", serde_json::Value::Null)
        .expect("re-entrant self_close action");
    let close_deadline = Instant::now() + Duration::from_secs(2);
    while ctrl.active_modal().is_some() {
        assert!(
            Instant::now() < close_deadline,
            "re-entrant shell.ui.close_modal() must complete cleanly without deadlock"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!ctrl.visible_set().contains(crate::LUAU_MODAL_SURFACE_ID));

    bridge.shutdown();
}

#[test]
fn modal_reentrant_actions_cancel_sync_and_monitor_removal() {
    use std::fs;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use runeshell_luau::{ExtensionManager, ManifestSource};

    let tmp = tempfile::tempdir().expect("tempdir");
    let hub = runeshell_services::ServiceHub::with_explicit_paths(
        runeshell_services::ThemeSource::Bundled {
            id: "tokyo-night".to_owned(),
        },
        false,
        tmp.path().join("shell.json"),
        tmp.path().join("shell.toml"),
        tmp.path().join("theme"),
    );
    let bridge = Arc::new(crate::RealHostBridge::new(hub.clone()));

    let ext_root = tmp.path().join("extensions");
    let ext_a = ext_root.join("test.reentrant-a");
    let ext_b = ext_root.join("test.reentrant-b");
    fs::create_dir_all(&ext_a).expect("mkdir ext_a");
    fs::create_dir_all(&ext_b).expect("mkdir ext_b");

    fs::write(
        ext_a.join("manifest.toml"),
        r#"
id = "test.reentrant-a"
name = "Reentrant Modal A"
version = "1.0.0"
kinds = ["modal"]
capabilities = ["ui", "launcher", "ipc"]

[modal]
placement = "center"
width = 600
height = 360
commands = ["picker.reentrant-a"]
"#,
    )
    .expect("write ext_a manifest");
    fs::write(
        ext_a.join("init.luau"),
        r#"
local M = {}
function M.init(_ctx) return { closes = {} } end
function M.on_open(_state, _args, _ctx) return { cancel = false } end
function M.on_close(state, reason)
    table.insert(state.closes, reason)
end
function M.on_action(_state, action_id, _payload)
    if action_id == "reentrant_toggle_panel" then
        shell.ui.toggle_panel("omarchy.clock")
    elseif action_id == "reentrant_launcher_toggle" then
        shell.launcher.toggle()
    elseif action_id == "reentrant_ipc_open_modal" then
        shell.ipc.call("shell", "open-modal", { "picker.reentrant-b" })
    end
end
function M.render_modal(_state, _ctx)
    return ui.text({ text = "Modal A" })
end
function M.on_ipc(state, action, _args)
    if action == "closes" then return state.closes end
    return nil
end
return M
"#,
    )
    .expect("write ext_a init.luau");

    fs::write(
        ext_b.join("manifest.toml"),
        r#"
id = "test.reentrant-b"
name = "Reentrant Modal B"
version = "1.0.0"
kinds = ["modal"]
capabilities = ["ui"]

[modal]
placement = "center"
commands = ["picker.reentrant-b"]
"#,
    )
    .expect("write ext_b manifest");
    fs::write(
        ext_b.join("init.luau"),
        r#"
local M = {}
function M.init(_ctx) return { closes = {} } end
function M.on_open(_state, args, _ctx)
    if type(args) == "table" and args.cancel == true then
        return { cancel = true }
    end
    return { cancel = false }
end
function M.on_close(state, reason)
    table.insert(state.closes, reason)
end
function M.render_modal(_state, _ctx)
    return ui.text({ text = "Modal B" })
end
return M
"#,
    )
    .expect("write ext_b init.luau");

    let mut mgr = ExtensionManager::new(Arc::clone(&bridge) as Arc<dyn runeshell_luau::HostBridge>);
    mgr.load_extension_dir(&ext_a, ManifestSource::Bundled)
        .expect("load ext_a");
    mgr.load_extension_dir(&ext_b, ManifestSource::Bundled)
        .expect("load ext_b");
    let extensions = Arc::new(Mutex::new(mgr));
    bridge.attach_extensions(Arc::downgrade(&extensions));

    // Spy bar surface recording the latest synced `active_popout_owner`.
    let synced_popout_owner: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    struct BarSpy {
        synced_popout_owner: Arc<Mutex<Option<String>>>,
    }
    impl crate::ShellComponent for BarSpy {
        fn spec(&self) -> crate::SurfaceSpec {
            crate::SurfaceSpec {
                id: "status-bar",
                namespace: "runeshell-bar",
                placement: SurfacePlacement::Bar {
                    edge: ScreenEdge::Top,
                    height: 30.0,
                    floating_margin_x: 0.0,
                    floating_margin_y: 0.0,
                },
                level: OverlayLevel::Status,
                keys: KeyPolicy::None,
                input: OverlayInput::All,
                visible_on_start: true,
                fit_height: false,
            }
        }
        fn view(
            &self,
            ctx: &crate::SurfaceContext,
            _cx: &mut rune::Cx<crate::SurfaceHost>,
        ) -> rune::El {
            *self.synced_popout_owner.lock().expect("lock") = ctx.active_popout_owner.clone();
            rune::el()
        }
    }

    let modal_stub = Box::new(StubComponent {
        spec: crate::surface::SurfaceSpec {
            id: crate::LUAU_MODAL_SURFACE_ID,
            namespace: "runeshell-modal",
            placement: SurfacePlacement::FullScreen,
            level: OverlayLevel::AboveStatus,
            keys: KeyPolicy::Exclusive,
            input: OverlayInput::All,
            visible_on_start: false,
            fit_height: false,
        },
    });
    let panel_stub = Box::new(StubComponent {
        spec: crate::surface::SurfaceSpec {
            id: crate::LUAU_PANEL_SURFACE_ID,
            namespace: "runeshell-panel",
            placement: SurfacePlacement::FullScreen,
            level: OverlayLevel::AboveStatus,
            keys: KeyPolicy::OnDemand,
            input: OverlayInput::All,
            visible_on_start: false,
            fit_height: false,
        },
    });
    let active_modal = Arc::new(Mutex::new(None));
    let (_app, ctrl) = crate::ShellController::headless_for_test_with_modal(
        hub.clone(),
        vec![
            Box::new(BarSpy {
                synced_popout_owner: Arc::clone(&synced_popout_owner),
            }),
            modal_stub,
            panel_stub,
        ],
        true,
        Arc::clone(&extensions),
        Arc::clone(&active_modal),
    );
    bridge.attach_controller(Arc::downgrade(&ctrl));

    ctrl.handle_output_event(OutputChangeEvent::Added(OutputInfo {
        global_name: 101,
        connector_name: "DP-1".to_owned(),
        logical_width: 1920.0,
        logical_height: 1080.0,
        scale: 1.0,
    }));
    ctrl.handle_output_event(OutputChangeEvent::Added(OutputInfo {
        global_name: 202,
        connector_name: "HDMI-A-1".to_owned(),
        logical_width: 1920.0,
        logical_height: 1080.0,
        scale: 1.0,
    }));

    // 1. Re-entrant `shell.ui.toggle_panel("omarchy.clock")` from inside `on_action` while
    //    `ExtensionManager` is locked and modal is active must offload without deadlocking.
    assert_eq!(
        ctrl.open_modal("test.reentrant-a", serde_json::json!({}), Some("DP-1")),
        Ok(true)
    );
    extensions
        .lock()
        .expect("lock")
        .on_action(
            "test.reentrant-a",
            "reentrant_toggle_panel",
            serde_json::Value::Null,
        )
        .expect("reentrant toggle_panel");
    let deadline = Instant::now() + Duration::from_secs(2);
    while ctrl.active_modal().is_some()
        || ctrl.active_popout_owner().as_deref() != Some("test.reentrant-a")
    {
        assert!(
            Instant::now() < deadline,
            "reentrant shell.ui.toggle_panel timed out (modal={:?}, popout={:?})",
            ctrl.active_modal().map(|m| m.ext_id),
            ctrl.active_popout_owner()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(ctrl.visible_set().contains(crate::LUAU_PANEL_SURFACE_ID));
    ctrl.close_luau_popout(None);

    // 2. Re-entrant `shell.launcher.toggle()` from inside `on_action` opens Start Menu and
    //    closes the active modal without deadlocking.
    assert_eq!(
        ctrl.open_modal("test.reentrant-a", serde_json::json!({}), Some("DP-1")),
        Ok(true)
    );
    assert!(!ctrl.is_launcher_visible());
    extensions
        .lock()
        .expect("lock")
        .on_action(
            "test.reentrant-a",
            "reentrant_launcher_toggle",
            serde_json::Value::Null,
        )
        .expect("reentrant launcher.toggle");
    let deadline = Instant::now() + Duration::from_secs(2);
    while ctrl.active_modal().is_some() || !ctrl.is_launcher_visible() {
        assert!(
            Instant::now() < deadline,
            "reentrant shell.launcher.toggle timed out (modal={:?}, launcher={})",
            ctrl.active_modal().map(|m| m.ext_id),
            ctrl.is_launcher_visible()
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    // 3. Re-entrant `shell.ipc.call("shell", "open-modal", {"picker.reentrant-b"})` replaces
    //    modal A with modal B cleanly without deadlocking.
    assert_eq!(
        ctrl.open_modal("test.reentrant-a", serde_json::json!({}), Some("DP-1")),
        Ok(true)
    );
    extensions
        .lock()
        .expect("lock")
        .on_action(
            "test.reentrant-a",
            "reentrant_ipc_open_modal",
            serde_json::Value::Null,
        )
        .expect("reentrant ipc.call open-modal");
    let deadline = Instant::now() + Duration::from_secs(2);
    while ctrl.active_modal().map(|m| m.ext_id).as_deref() != Some("test.reentrant-b") {
        assert!(
            Instant::now() < deadline,
            "reentrant shell.ipc.call open-modal timed out (modal={:?})",
            ctrl.active_modal().map(|m| m.ext_id)
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(ctrl.close_active_modal(None, "test"));

    // 4. Cancelled `open_modal` still syncs surfaces so a dismissed bar popout clears cleanly.
    ctrl.open_luau_popout("omarchy.clock", Some("omarchy.clock"), false, None);
    assert_eq!(ctrl.active_popout_owner().as_deref(), Some("omarchy.clock"));
    assert_eq!(
        ctrl.open_modal(
            "test.reentrant-b",
            serde_json::json!({ "cancel": true }),
            Some("DP-1"),
        ),
        Ok(false)
    );
    assert_eq!(ctrl.active_popout_owner(), None);
    assert!(ctrl.active_modal().is_none());
    assert!(!ctrl.visible_set().contains(crate::LUAU_PANEL_SURFACE_ID));
    assert!(!ctrl.visible_set().contains(crate::LUAU_MODAL_SURFACE_ID));

    // 5. Removing an unrelated monitor preserves the active modal; removing the modal's target
    //    monitor closes it cleanly.
    assert_eq!(
        ctrl.open_modal("test.reentrant-a", serde_json::json!({}), Some("DP-1")),
        Ok(true)
    );
    assert_eq!(
        ctrl.active_modal().and_then(|m| m.monitor_global_id),
        Some(101)
    );
    ctrl.handle_output_event(OutputChangeEvent::Removed {
        global_name: 202,
        connector_name: "HDMI-A-1".to_owned(),
    });
    assert!(
        ctrl.active_modal().is_some(),
        "removing unrelated HDMI-A-1 must not close DP-1 modal"
    );

    ctrl.handle_output_event(OutputChangeEvent::Removed {
        global_name: 101,
        connector_name: "DP-1".to_owned(),
    });
    assert!(
        ctrl.active_modal().is_none(),
        "removing DP-1 must close active modal targeted at DP-1"
    );
    assert!(!ctrl.visible_set().contains(crate::LUAU_MODAL_SURFACE_ID));

    bridge.shutdown();
}

#[test]
fn surface_spec_disables_prewarm_for_hidden_fullscreen_overlays_only() {
    use crate::surface::SurfaceSpec;

    let status_bar = SurfaceSpec {
        id: "status-bar",
        namespace: "runeshell-bar",
        placement: SurfacePlacement::Bar {
            edge: ScreenEdge::Top,
            height: 28.0,
            floating_margin_x: 12.0,
            floating_margin_y: 8.0,
        },
        level: OverlayLevel::Status,
        keys: KeyPolicy::None,
        input: OverlayInput::All,
        visible_on_start: true,
        fit_height: false,
    };
    assert!(status_bar.should_prewarm());
    let (_, bar_opts) =
        status_bar.overlay_options_for_size((3840.0, 2160.0), &ShellPrefs::default());
    assert!(
        bar_opts.prewarm,
        "always-visible status-bar must remain prewarmed"
    );

    let luau_modal = SurfaceSpec {
        id: crate::LUAU_MODAL_SURFACE_ID,
        namespace: "runeshell-modal",
        placement: SurfacePlacement::FullScreen,
        level: OverlayLevel::AboveStatus,
        keys: KeyPolicy::Exclusive,
        input: OverlayInput::All,
        visible_on_start: false,
        fit_height: false,
    };
    assert!(!luau_modal.should_prewarm());
    let (_, modal_opts) =
        luau_modal.overlay_options_for_size((3840.0, 2160.0), &ShellPrefs::default());
    assert!(
        !modal_opts.prewarm,
        "hidden fullscreen luau-modal must not prewarm idle 4K buffers"
    );

    let luau_panel = SurfaceSpec {
        id: crate::LUAU_PANEL_SURFACE_ID,
        namespace: "runeshell-luau-panel",
        placement: SurfacePlacement::FullScreen,
        level: OverlayLevel::AboveStatus,
        keys: KeyPolicy::OnDemand,
        input: OverlayInput::All,
        visible_on_start: false,
        fit_height: false,
    };
    assert!(!luau_panel.should_prewarm());
    let (_, panel_opts) =
        luau_panel.overlay_options_for_size((3840.0, 2160.0), &ShellPrefs::default());
    assert!(
        !panel_opts.prewarm,
        "hidden fullscreen luau-panel must not prewarm idle buffers"
    );

    let hidden_hud = SurfaceSpec {
        id: crate::LUAU_HUD_SURFACE_ID,
        namespace: "runeshell-luau-hud",
        placement: SurfacePlacement::FullScreen,
        level: OverlayLevel::AboveStatus,
        keys: KeyPolicy::None,
        input: OverlayInput::Regions,
        visible_on_start: false,
        fit_height: false,
    };
    assert!(!hidden_hud.should_prewarm());
    let (_, hidden_hud_opts) =
        hidden_hud.overlay_options_for_size((3840.0, 2160.0), &ShellPrefs::default());
    assert!(
        !hidden_hud_opts.prewarm,
        "hidden fullscreen luau-hud must not prewarm idle buffers"
    );

    let visible_hud = SurfaceSpec {
        visible_on_start: true,
        ..hidden_hud
    };
    assert!(visible_hud.should_prewarm());
    let (_, visible_hud_opts) =
        visible_hud.overlay_options_for_size((3840.0, 2160.0), &ShellPrefs::default());
    assert!(
        visible_hud_opts.prewarm,
        "visible-on-start HUD surface should remain prewarmed"
    );
}

#[test]
fn shell_controller_implements_omarchy_compat_backend_and_polkit_auto_modal() {
    use std::sync::{Arc, Mutex};

    use runeshell_ipc::{OmarchyCompatReply, OmarchyCompatRequest};
    use runeshell_luau::{ExtensionManager, ManifestSource, NoopHostBridge};
    use runeshell_services::{PolkitIdentity, ServiceHub, ThemeSource};

    let tmp = tempfile::tempdir().expect("tempdir");
    let shell_json = tmp.path().join("shell.json");
    let shell_toml = tmp.path().join("shell.toml");
    let theme_dir = tmp.path().join("current");
    std::fs::write(
        &shell_json,
        r#"{
          "bar": {
            "layout": {
              "right": [
                { "id": "omarchy.audio" }
              ]
            }
          },
          "idle": { "screensaver": 150, "lock": 300 }
        }"#,
    )
    .expect("write shell.json");
    std::fs::write(&shell_toml, "").expect("write shell.toml");
    std::fs::create_dir_all(&theme_dir).expect("mkdir theme");

    let bundled_dir = tmp.path().join("bundled");
    let user_dir = tmp.path().join("user");
    std::fs::create_dir_all(&bundled_dir).expect("mkdir bundled");
    std::fs::create_dir_all(&user_dir).expect("mkdir user");

    let write_modal = |root: &std::path::Path, id: &str, script: &str| {
        let ext_dir = root.join(id);
        std::fs::create_dir_all(&ext_dir).expect("mkdir ext");
        std::fs::write(
            ext_dir.join("manifest.toml"),
            format!(
                r#"
id = "{id}"
name = "{id}"
version = "0.1.0"
kinds = ["modal"]
capabilities = ["ui", "ipc", "polkit", "clipboard"]

[modal]
placement = "center"
"#
            ),
        )
        .expect("write manifest");
        std::fs::write(ext_dir.join("init.luau"), script).expect("write init.luau");
    };

    let modal_script = r#"
local M = {}
function M.init(_ctx) return { opened = 0, last_args = nil } end
function M.on_open(state, args, _ctx)
    state.opened = state.opened + 1
    state.last_args = args
end
function M.render_modal(_state, _ctx) return ui.text("modal") end
return M
"#;

    // Bundled first-party `runeshell.*` modals & panels
    write_modal(&bundled_dir, "runeshell.clipboard", modal_script);
    write_modal(&bundled_dir, "runeshell.reminders", modal_script);
    write_modal(&bundled_dir, "runeshell.emojis", modal_script);
    write_modal(&bundled_dir, "runeshell.menu-dialog", modal_script);
    write_modal(&bundled_dir, "runeshell.polkit", modal_script);

    // Panel extension: `runeshell.audio` + `runeshell.agents`
    for panel_id in ["runeshell.audio", "runeshell.agents"] {
        let ext_dir = bundled_dir.join(panel_id);
        std::fs::create_dir_all(&ext_dir).expect("mkdir panel");
        std::fs::write(
            ext_dir.join("manifest.toml"),
            format!(
                r#"
id = "{panel_id}"
name = "{panel_id}"
version = "0.1.0"
kinds = ["bar-widget", "panel"]
capabilities = ["ui", "ipc"]
"#
            ),
        )
        .expect("write panel manifest");
        std::fs::write(
            ext_dir.join("init.luau"),
            r#"
local M = {}
function M.init(_ctx) return {} end
function M.render_bar(_state, _ctx) return ui.text("bar") end
function M.render_panel(_state, _ctx) return ui.text("panel") end
return M
"#,
        )
        .expect("write panel init.luau");
    }

    // OSD overlay extension tracking both `osd.show`/`osd.close` events and `runeshell.osd` IPC.
    {
        let ext_dir = bundled_dir.join("runeshell.osd");
        std::fs::create_dir_all(&ext_dir).expect("mkdir osd");
        std::fs::write(
            ext_dir.join("manifest.toml"),
            r#"
id = "runeshell.osd"
name = "OSD"
version = "0.1.0"
kinds = ["overlay"]
capabilities = ["ui", "ipc"]
"#,
        )
        .expect("write osd manifest");
        std::fs::write(
            ext_dir.join("init.luau"),
            r#"
local M = {}
function M.init(_ctx)
    shell.on("osd.show")
    shell.on("osd.close")
    shell.ipc.register("runeshell.osd")
    return { events = 0, ipc_calls = 0 }
end
function M.on_event(state, topic, _payload)
    if topic == "osd.show" or topic == "osd.close" then
        state.events = state.events + 1
    end
end
function M.on_ipc(state, action, _args)
    if action == "stats" then
        return tostring(state.events) .. ":" .. tostring(state.ipc_calls)
    end
    state.ipc_calls = state.ipc_calls + 1
    return "ok"
end
function M.render_overlay(_state, _ctx) return nil end
return M
"#,
        )
        .expect("write osd init.luau");
    }

    let mut ext_mgr = ExtensionManager::with_dirs(
        Arc::new(NoopHostBridge),
        Some(bundled_dir.clone()),
        Some(user_dir.clone()),
    );
    let errs = ext_mgr.discover_and_load();
    assert!(errs.is_empty(), "load errors: {errs:?}");
    let extensions = Arc::new(Mutex::new(ext_mgr));

    let hub = ServiceHub::with_explicit_paths(
        ThemeSource::Bundled {
            id: "tokyo-night".to_owned(),
        },
        false,
        shell_json,
        shell_toml,
        theme_dir,
    );
    let active_modal = Arc::new(Mutex::new(None));
    let (_app, ctrl) = crate::ShellController::headless_for_test_with_modal(
        hub.clone(),
        Vec::new(),
        true,
        Arc::clone(&extensions),
        active_modal,
    );
    ctrl.attach_polkit_auto_modal();

    let router = crate::OmarchyCompatRouter::new(Arc::clone(&ctrl));
    let call = |target: &str, method: &str, args: &[&str]| {
        router.dispatch(&OmarchyCompatRequest::new(
            target,
            method,
            args.iter().map(|s| (*s).to_owned()).collect(),
        ))
    };

    // 1. Core shell health & metadata
    assert_eq!(call("shell", "ping", &[]), OmarchyCompatReply::ok("ok"));
    assert_eq!(
        call("shell", "desktopReady", &[]),
        OmarchyCompatReply::ok("true")
    );
    assert_eq!(
        call("shell", "reloadConfig", &[]),
        OmarchyCompatReply::ok("ok")
    );
    assert_eq!(
        call("shell", "applyTheme", &["", ""]),
        OmarchyCompatReply::ok("ok")
    );
    if let OmarchyCompatReply::Ok(plugins_json) = call("shell", "listPlugins", &[]) {
        let plugins: Vec<serde_json::Value> = serde_json::from_str(&plugins_json).expect("json");
        assert!(plugins.iter().any(|p| p["id"] == "runeshell.audio"));
        assert!(plugins.iter().any(|p| p["id"] == "runeshell.clipboard"));
    } else {
        panic!("expected Ok from shell.listPlugins");
    }

    // 2. Canonical `omarchy.* -> runeshell.*` modal & panel routing
    assert_eq!(
        call("shell", "toggle", &["omarchy.audio", "{}"]),
        OmarchyCompatReply::ok_empty()
    );
    assert_eq!(
        ctrl.active_popout_owner().as_deref(),
        Some("runeshell.audio")
    );
    assert_eq!(
        call("shell", "hide", &["omarchy.audio"]),
        OmarchyCompatReply::ok_empty()
    );
    assert_eq!(ctrl.active_popout_owner(), None);

    assert_eq!(
        call("shell", "toggle", &["omarchy.clipboard", "{}"]),
        OmarchyCompatReply::ok_empty()
    );
    assert_eq!(
        ctrl.active_modal().map(|m| m.ext_id).as_deref(),
        Some("runeshell.clipboard")
    );
    assert_eq!(
        call("shell", "toggle", &["omarchy.clipboard", "{}"]),
        OmarchyCompatReply::ok_empty()
    );
    assert!(ctrl.active_modal().is_none());

    assert_eq!(
        call("shell", "summon", &["omarchy.reminders", "{}"]),
        OmarchyCompatReply::ok("ok")
    );
    assert_eq!(
        ctrl.active_modal().map(|m| m.ext_id).as_deref(),
        Some("runeshell.reminders")
    );

    assert_eq!(
        call("shell", "toggle", &["omarchy.emojis", "{}"]),
        OmarchyCompatReply::ok_empty()
    );
    assert_eq!(
        ctrl.active_modal().map(|m| m.ext_id).as_deref(),
        Some("runeshell.emojis")
    );

    assert_eq!(
        call("shell", "toggle", &["omarchy.agents", "{}"]),
        OmarchyCompatReply::ok_empty()
    );
    assert_eq!(
        ctrl.active_popout_owner().as_deref(),
        Some("runeshell.agents")
    );

    // 3. `omarchy.menu` dialog payload -> `runeshell.menu-dialog` modal, route payload -> Start Menu
    assert_eq!(
        call(
            "shell",
            "summon",
            &["omarchy.menu", r#"{"mode":"select","items":["A","B"]}"#]
        ),
        OmarchyCompatReply::ok("ok")
    );
    assert_eq!(
        ctrl.active_modal().map(|m| m.ext_id).as_deref(),
        Some("runeshell.menu-dialog")
    );
    // `shell summon omarchy.menu {"mode":"keybindings"}` also opens `runeshell.menu-dialog`,
    // and `shell hide omarchy.menu` closes both launcher and active `runeshell.menu-dialog`!
    assert_eq!(
        call(
            "shell",
            "summon",
            &["omarchy.menu", r#"{"mode":"keybindings"}"#]
        ),
        OmarchyCompatReply::ok("ok")
    );
    assert_eq!(
        ctrl.active_modal().map(|m| m.ext_id).as_deref(),
        Some("runeshell.menu-dialog")
    );
    assert_eq!(
        call("shell", "hide", &["omarchy.menu"]),
        OmarchyCompatReply::ok_empty()
    );
    assert!(
        ctrl.active_modal().is_none(),
        "shell hide omarchy.menu must close active runeshell.menu-dialog modal"
    );
    assert_eq!(
        call("shell", "summon", &["omarchy.menu", r#"{"menu":"apps"}"#]),
        OmarchyCompatReply::ok("ok")
    );
    assert!(ctrl.active_modal().is_none());
    assert!(ctrl.is_launcher_visible());
    assert_eq!(
        call("shell", "hide", &["omarchy.menu"]),
        OmarchyCompatReply::ok_empty()
    );
    assert!(!ctrl.is_launcher_visible());

    // 3b. `shell toggleBarTransparency` and `shell disablePlugin`/`enablePlugin` persist to disk!
    let initial_bg = hub.snapshot().config.bar.background;
    let toggled_reply = call("shell", "toggleBarTransparency", &[]);
    let expected_bg = if initial_bg == runeshell_services::BarBackground::Glassy {
        runeshell_services::BarBackground::Opaque
    } else {
        runeshell_services::BarBackground::Glassy
    };
    assert_eq!(
        toggled_reply,
        OmarchyCompatReply::ok(
            if expected_bg == runeshell_services::BarBackground::Opaque {
                "opaque"
            } else {
                "glassy"
            }
        )
    );
    assert_eq!(hub.snapshot().config.bar.background, expected_bg);
    let persisted_cfg =
        runeshell_services::ShellConfig::load_from_path(&tmp.path().join("shell.json"))
            .expect("load shell.json");
    assert_eq!(persisted_cfg.bar.background, expected_bg);

    assert_eq!(
        call("shell", "setPluginEnabled", &["omarchy.audio", "false"]),
        OmarchyCompatReply::ok("ok")
    );
    assert!(
        hub.snapshot().config.is_plugin_disabled("runeshell.audio"),
        "setPluginEnabled(false) must persist disabledPlugins in ServiceHub config"
    );
    let persisted_disabled =
        runeshell_services::ShellConfig::load_from_path(&tmp.path().join("shell.json"))
            .expect("load disabled shell.json");
    assert!(persisted_disabled.is_plugin_disabled("runeshell.audio"));
    assert_eq!(
        call("shell", "setPluginEnabled", &["omarchy.audio", "true"]),
        OmarchyCompatReply::ok("ok")
    );
    assert!(!hub.snapshot().config.is_plugin_disabled("runeshell.audio"));
    assert!(!hub.snapshot().config.is_plugin_disabled("omarchy.audio"));
    let persisted_enabled =
        runeshell_services::ShellConfig::load_from_path(&tmp.path().join("shell.json"))
            .expect("load enabled shell.json");
    assert!(!persisted_enabled.is_plugin_disabled("runeshell.audio"));
    assert!(!persisted_enabled.is_plugin_disabled("omarchy.audio"));

    // 4. User override fallback: if user installed `omarchy.audio`, `shell toggle omarchy.audio`
    //    prefers user's `omarchy.audio` override over bundled `runeshell.audio`!
    {
        let user_audio = user_dir.join("omarchy.audio");
        std::fs::create_dir_all(&user_audio).expect("mkdir user audio");
        std::fs::write(
            user_audio.join("manifest.toml"),
            r#"
id = "omarchy.audio"
name = "User Audio Override"
version = "0.1.0"
kinds = ["bar-widget", "panel"]
capabilities = ["ui", "ipc"]
"#,
        )
        .expect("write user audio manifest");
        std::fs::write(
            user_audio.join("init.luau"),
            r#"
local M = {}
function M.init(_ctx) return {} end
function M.render_bar(_state, _ctx) return ui.text("user") end
function M.render_panel(_state, _ctx) return ui.text("user-panel") end
return M
"#,
        )
        .expect("write user audio init");
        extensions
            .lock()
            .expect("lock")
            .load_extension_dir(&user_audio, ManifestSource::User)
            .expect("load user audio override");
    }
    assert_eq!(
        call("shell", "toggle", &["omarchy.audio", "{}"]),
        OmarchyCompatReply::ok_empty()
    );
    assert_eq!(ctrl.active_popout_owner().as_deref(), Some("omarchy.audio"));
    assert_eq!(
        call("shell", "hide", &["omarchy.audio"]),
        OmarchyCompatReply::ok_empty()
    );

    // 5. Lock target (offline-safe read queries; never opens Wayland)
    assert_eq!(
        call("lock", "isLocked", &[]),
        OmarchyCompatReply::ok("false")
    );
    assert_eq!(
        call("lock", "wake", &[]),
        OmarchyCompatReply::ok("unlocked")
    );
    if let OmarchyCompatReply::Ok(lock_json) = call("lock", "status", &[]) {
        let parsed: serde_json::Value = serde_json::from_str(&lock_json).expect("lock json");
        assert_eq!(parsed["locked"], serde_json::json!(false));
        assert_eq!(parsed["secure"], serde_json::json!(false));
    } else {
        panic!("expected Ok from lock.status");
    }

    // 6. Idle target
    assert_eq!(
        call("idle", "disable", &[]),
        OmarchyCompatReply::ok("disabled")
    );
    if let OmarchyCompatReply::Ok(st_json) = call("idle", "status", &[]) {
        let parsed: serde_json::Value = serde_json::from_str(&st_json).expect("idle json");
        assert_eq!(parsed["enabled"], serde_json::json!(false));
    } else {
        panic!("expected Ok from idle.status");
    }
    assert_eq!(
        call("idle", "enable", &[]),
        OmarchyCompatReply::ok("enabled")
    );
    assert_eq!(
        call("idle", "toggle", &[]),
        OmarchyCompatReply::ok("disabled")
    );
    assert_eq!(
        call("idle", "toggle", &[]),
        OmarchyCompatReply::ok("enabled")
    );

    // 7. Background target
    let wp = tmp.path().join("bg.png");
    std::fs::write(&wp, b"png").expect("write wp");
    let wp_str = wp.to_string_lossy().into_owned();
    assert_eq!(
        call("background", "set", &[&wp_str]),
        OmarchyCompatReply::ok_empty()
    );
    assert_eq!(
        call("shell", "selectedBackground", &[]),
        OmarchyCompatReply::ok(wp.canonicalize().expect("canon").to_string_lossy())
    );
    assert_eq!(
        call("background", "setSuspended", &["true"]),
        OmarchyCompatReply::ok_empty()
    );
    assert!(hub.background().snapshot().suspended);
    assert_eq!(
        call("background", "setSuspended", &["false"]),
        OmarchyCompatReply::ok_empty()
    );
    assert!(!hub.background().snapshot().suspended);

    // 8. Media & Notifications targets
    assert_eq!(call("media", "ping", &[]), OmarchyCompatReply::ok("ok"));
    assert!(matches!(
        call("media", "status", &[]),
        OmarchyCompatReply::Ok(_)
    ));
    assert_eq!(
        call("notifications", "ping", &[]),
        OmarchyCompatReply::ok("ok")
    );
    assert_eq!(
        call("notifications", "isDnd", &[]),
        OmarchyCompatReply::ok("off")
    );
    assert_eq!(
        call("notifications", "dismissAll", &[]),
        OmarchyCompatReply::ok("ok")
    );

    // 9. OSD target -> emits `osd.show`/`osd.close` AND calls `runeshell.osd` IPC
    assert_eq!(call("osd", "ping", &[]), OmarchyCompatReply::ok("ok"));
    assert_eq!(call("osd", "state", &[]), OmarchyCompatReply::ok("closed"));
    assert_eq!(
        call("osd", "show", &[r#"{"icon":"volume","value":75}"#]),
        OmarchyCompatReply::ok("ok")
    );
    assert_eq!(call("osd", "state", &[]), OmarchyCompatReply::ok("open"));
    assert_eq!(call("osd", "close", &[]), OmarchyCompatReply::ok("ok"));
    assert_eq!(call("osd", "state", &[]), OmarchyCompatReply::ok("closed"));
    assert_eq!(
        call("omarchy.osd", "stats", &[]),
        OmarchyCompatReply::ok("2:2")
    );

    // 10. Nightlight & Battery targets
    assert_eq!(
        call("nightlight", "enable", &[]),
        OmarchyCompatReply::ok("enabled")
    );
    assert_eq!(
        call("nightlight", "toggle", &[]),
        OmarchyCompatReply::ok("disabled")
    );
    assert_eq!(
        call("battery", "refreshPowerProfile", &[]),
        OmarchyCompatReply::ok_empty()
    );
    assert_eq!(
        call("battery", "refreshChargeLimit", &[]),
        OmarchyCompatReply::ok_empty()
    );

    // 11. `omarchy.polkit unlockDrive` opens `runeshell.polkit` modal with drive_unlock args
    assert_eq!(
        call(
            "omarchy.polkit",
            "unlockDrive",
            &["/dev/nvme0n1p2", "Vault"]
        ),
        OmarchyCompatReply::ok("ok")
    );
    let drive_modal = ctrl
        .active_modal()
        .expect("polkit modal open for drive unlock");
    assert_eq!(drive_modal.ext_id, "runeshell.polkit");
    assert_eq!(drive_modal.args["mode"], serde_json::json!("drive_unlock"));
    assert_eq!(
        drive_modal.args["device"],
        serde_json::json!("/dev/nvme0n1p2")
    );
    assert_eq!(drive_modal.args["label"], serde_json::json!("Vault"));

    // Cancelling drive unlock clears queue -> auto-modal closes `runeshell.polkit`!
    assert!(hub.polkit().cancel("drive-unlock:/dev/nvme0n1p2"));
    assert!(
        ctrl.active_modal().is_none(),
        "polkit modal must auto-close when prompt queue empties"
    );

    // 12. System PolkitPrompt arrival auto-opens `runeshell.polkit` modal and auto-closes on cancel!
    let _rx = hub.polkit().enqueue_test_prompt(
        "sys-cookie-42",
        "org.freedesktop.systemd1.manage-units",
        "Authenticate to restart service",
        "dialog-password",
        vec![PolkitIdentity {
            kind: "unix-user".to_owned(),
            uid: Some(1000),
            username: "alice".to_owned(),
        }],
    );
    let sys_modal = ctrl
        .active_modal()
        .expect("polkit modal must auto-open on incoming system prompt");
    assert_eq!(sys_modal.ext_id, "runeshell.polkit");
    assert_eq!(sys_modal.args["mode"], serde_json::json!("polkit"));
    assert_eq!(sys_modal.args["cookie"], serde_json::json!("sys-cookie-42"));

    assert!(hub.polkit().cancel("sys-cookie-42"));
    assert!(
        ctrl.active_modal().is_none(),
        "polkit modal must auto-close after system prompt cancellation"
    );

    hub.stop();
}

#[test]
fn real_host_bridge_dispatches_wave2_domains_and_fans_out_slice_events() {
    use std::sync::{Arc, Mutex};

    use runeshell_luau::{ExtensionManager, HostBridge, ServiceDomain};
    use runeshell_services::{ServiceHub, ThemeSource};

    let tmp = tempfile::tempdir().expect("tempdir");
    let shell_json = tmp.path().join("shell.json");
    let shell_toml = tmp.path().join("shell.toml");
    let theme_dir = tmp.path().join("current");
    std::fs::write(&shell_json, "{}").expect("write shell.json");
    std::fs::write(&shell_toml, "").expect("write shell.toml");
    std::fs::create_dir_all(&theme_dir).expect("mkdir theme");

    let hub = ServiceHub::with_explicit_paths(
        ThemeSource::Bundled {
            id: "tokyo-night".to_owned(),
        },
        false,
        shell_json,
        shell_toml,
        theme_dir,
    );
    let bridge = Arc::new(crate::RealHostBridge::new(hub.clone()));

    let ext_root = tmp.path().join("exts");
    let ext_dir = ext_root.join("test.wave2_events");
    std::fs::create_dir_all(&ext_dir).expect("mkdir ext");
    std::fs::write(
        ext_dir.join("manifest.toml"),
        r#"
id = "test.wave2_events"
name = "Wave 2 Events"
version = "0.1.0"
kinds = ["bar-widget"]
capabilities = ["bluetooth", "clipboard", "polkit", "background", "lock", "pipewire", "idle"]
"#,
    )
    .expect("manifest");
    std::fs::write(
        ext_dir.join("init.luau"),
        r#"
local M = {}
function M.init(_ctx)
    shell.clipboard.on_change()
    shell.polkit.on_change()
    shell.background.on_change()
    shell.bluetooth.on_change()
    return { seen = {} }
end
function M.on_event(state, topic, _payload)
    state.seen[topic] = (state.seen[topic] or 0) + 1
end
function M.render_bar(state, _ctx)
    local out = {}
    for _, k in ipairs({ "clipboard.changed", "polkit.changed", "background.changed" }) do
        table.insert(out, k .. "=" .. tostring(state.seen[k] or 0))
    end
    return ui.text(table.concat(out, ","))
end
return M
"#,
    )
    .expect("init.luau");

    let host: Arc<dyn HostBridge> = Arc::clone(&bridge) as Arc<dyn HostBridge>;
    let mut mgr = ExtensionManager::with_dirs(host, Some(ext_root), None);
    assert!(mgr.discover_and_load().is_empty());
    let ext_arc = Arc::new(Mutex::new(mgr));
    bridge.attach_extensions(Arc::downgrade(&ext_arc));
    crate::wire_service_events_to_bridge(&hub, Arc::clone(&bridge));

    // Verify RealHostBridge service_call for all new Wave 2 domains offline.
    assert_eq!(
        bridge
            .service_call(
                "test.wave2_events",
                ServiceDomain::Lock,
                "is_locked",
                serde_json::Value::Null
            )
            .expect("lock.is_locked"),
        serde_json::json!(false)
    );
    assert_eq!(
        bridge
            .service_call(
                "test.wave2_events",
                ServiceDomain::Bluetooth,
                "status",
                serde_json::Value::Null
            )
            .expect("bluetooth.status")["available"],
        serde_json::json!(false)
    );

    // Trigger Clipboard, Polkit, and Background mutations and verify event fan-out.
    let entry = hub
        .clipboard()
        .record_text("bridge-test", &["text/plain"])
        .expect("record")
        .expect("entry");
    assert_eq!(
        bridge
            .service_call(
                "test.wave2_events",
                ServiceDomain::Clipboard,
                "list",
                serde_json::Value::Null
            )
            .expect("clipboard.list")
            .as_array()
            .map(Vec::len),
        Some(1)
    );
    // Copying by entry ID via UiCommand::ClipboardCopy resolves stored clipboard entry offline!
    assert_eq!(
        bridge
            .ui_command(
                "test.wave2_events",
                runeshell_luau::UiCommand::ClipboardCopy {
                    text: entry.id.clone(),
                },
            )
            .expect("clipboard copy by id"),
        serde_json::json!(true)
    );
    assert_eq!(
        bridge
            .ui_command(
                "test.wave2_events",
                runeshell_luau::UiCommand::ClipboardRead
            )
            .expect("clipboard read"),
        serde_json::json!("bridge-test")
    );
    // Direct `ServiceDomain::Clipboard` `"copy"` ALSO stays inside the offline sandbox (never
    // spawning host `wl-copy`) and returns InvalidArgument for unknown entry IDs.
    let entry2 = hub
        .clipboard()
        .record_text("sandbox-entry-2", &["text/plain"])
        .expect("record 2")
        .expect("entry 2");
    assert_eq!(
        bridge
            .service_call(
                "test.wave2_events",
                ServiceDomain::Clipboard,
                "copy",
                serde_json::json!({ "id": entry2.id }),
            )
            .expect("service_call clipboard.copy offline"),
        serde_json::json!(true)
    );
    assert_eq!(
        bridge
            .ui_command(
                "test.wave2_events",
                runeshell_luau::UiCommand::ClipboardRead
            )
            .expect("clipboard read after service_call"),
        serde_json::json!("sandbox-entry-2")
    );
    assert!(matches!(
        bridge.service_call(
            "test.wave2_events",
            ServiceDomain::Clipboard,
            "copy",
            serde_json::json!({ "id": "nonexistent-id" }),
        ),
        Err(runeshell_luau::HostError::InvalidArgument(_))
    ));

    let _cookie = bridge
        .service_call(
            "test.wave2_events",
            ServiceDomain::Polkit,
            "unlock_drive",
            serde_json::json!(["/dev/sda2", "Data"]),
        )
        .expect("polkit.unlock_drive");

    let wall = tmp.path().join("wall2.png");
    std::fs::write(&wall, b"png").expect("wall");
    let _bg = bridge
        .service_call(
            "test.wave2_events",
            ServiceDomain::Background,
            "set",
            serde_json::json!(wall.to_string_lossy()),
        )
        .expect("background.set");

    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        let rendered = {
            let mut m = ext_arc.lock().expect("lock");
            m.render_bar("test.wave2_events", &runeshell_luau::MonitorCtx::default())
        };
        if let Some(runeshell_luau::ViewNode::Text { text, .. }) = rendered
            && text.contains("clipboard.changed=2")
            && text.contains("polkit.changed=1")
            && text.contains("background.changed=1")
        {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for clipboard/polkit/background events on RealHostBridge"
        );
        std::thread::sleep(Duration::from_millis(15));
    }

    bridge.shutdown();
    hub.stop();
}

#[test]
fn polkit_auto_modal_cancel_and_submit_from_luau_on_action_never_deadlocks() {
    use std::sync::{Arc, Mutex};

    use runeshell_luau::{ExtensionManager, HostBridge};
    use runeshell_services::{PolkitIdentity, ServiceHub, ThemeSource};

    let tmp = tempfile::tempdir().expect("tempdir");
    let shell_json = tmp.path().join("shell.json");
    let shell_toml = tmp.path().join("shell.toml");
    let theme_dir = tmp.path().join("current");
    std::fs::write(&shell_json, "{}").expect("write shell.json");
    std::fs::write(&shell_toml, "").expect("write shell.toml");
    std::fs::create_dir_all(&theme_dir).expect("mkdir theme");

    let ext_root = tmp.path().join("exts");
    let polkit_dir = ext_root.join("runeshell.polkit");
    std::fs::create_dir_all(&polkit_dir).expect("mkdir polkit");
    std::fs::write(
        polkit_dir.join("manifest.toml"),
        r#"
id = "runeshell.polkit"
name = "Polkit"
version = "0.1.0"
kinds = ["modal"]
capabilities = ["polkit", "ui"]

[modal]
id = "runeshell.polkit"
"#,
    )
    .expect("write manifest");
    std::fs::write(
        polkit_dir.join("init.luau"),
        r#"
local M = {}
function M.init(_ctx)
    return { cookie = "" }
end
function M.on_open(state, args)
    state.cookie = (type(args) == "table" and args.cookie) or ""
end
function M.on_action(state, action_id, _payload)
    if action_id == "cancel_prompt" then
        shell.polkit.cancel(state.cookie)
    elseif action_id == "submit_prompt" then
        shell.polkit.submit(state.cookie, "test-secret")
    end
end
function M.render_modal(_state, _ctx)
    return ui.text("polkit-modal")
end
return M
"#,
    )
    .expect("write init.luau");

    let hub = ServiceHub::with_explicit_paths(
        ThemeSource::Bundled {
            id: "tokyo-night".to_owned(),
        },
        false,
        shell_json,
        shell_toml,
        theme_dir,
    );
    let bridge = Arc::new(crate::RealHostBridge::new(hub.clone()));
    let host: Arc<dyn HostBridge> = Arc::clone(&bridge) as Arc<dyn HostBridge>;
    let mut mgr = ExtensionManager::with_dirs(host, Some(ext_root), None);
    assert!(mgr.discover_and_load().is_empty());
    let ext_arc = Arc::new(Mutex::new(mgr));
    let active_modal = crate::ActiveModalState::default();
    let (_app, ctrl) = crate::ShellController::headless_for_test_with_modal(
        hub.clone(),
        Vec::new(),
        false,
        Arc::clone(&ext_arc),
        active_modal,
    );
    bridge.attach_controller(Arc::downgrade(&ctrl));
    bridge.attach_extensions(Arc::downgrade(&ext_arc));
    ctrl.attach_polkit_auto_modal();

    // 1. Enqueue prompt -> auto-opens `runeshell.polkit`, then invoke `shell.polkit.cancel` from
    //    INSIDE `M.on_action` while `ExtensionManager`'s mutex is held: MUST NOT deadlock!
    let _rx1 = hub.polkit().enqueue_test_prompt(
        "deadlock-cookie-1",
        "org.freedesktop.systemd1.manage-units",
        "Auth 1",
        "dialog-password",
        vec![PolkitIdentity {
            kind: "unix-user".to_owned(),
            uid: Some(1000),
            username: "alice".to_owned(),
        }],
    );
    assert_eq!(
        ctrl.active_modal().map(|m| m.ext_id).as_deref(),
        Some("runeshell.polkit")
    );
    {
        let mut guard = ext_arc.lock().expect("lock extensions");
        guard
            .on_action("runeshell.polkit", "cancel_prompt", serde_json::Value::Null)
            .expect("cancel_prompt on_action");
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while ctrl.active_modal().is_some() {
        assert!(
            std::time::Instant::now() < deadline,
            "polkit modal did not close after cancel inside Luau on_action"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    // 2. Enqueue second prompt -> invoke `shell.polkit.submit` from INSIDE `M.on_action`:
    //    MUST NOT deadlock!
    let _rx2 = hub.polkit().enqueue_test_prompt(
        "deadlock-cookie-2",
        "org.freedesktop.systemd1.manage-units",
        "Auth 2",
        "dialog-password",
        vec![PolkitIdentity {
            kind: "unix-user".to_owned(),
            uid: Some(1000),
            username: "alice".to_owned(),
        }],
    );
    assert_eq!(
        ctrl.active_modal().map(|m| m.ext_id).as_deref(),
        Some("runeshell.polkit")
    );
    {
        let mut guard = ext_arc.lock().expect("lock extensions");
        guard
            .on_action("runeshell.polkit", "submit_prompt", serde_json::Value::Null)
            .expect("submit_prompt on_action");
    }
    let _ = hub.polkit().cancel("deadlock-cookie-2");
    bridge.shutdown();
    hub.stop();
}

#[test]
fn lock_state_sync_updates_idle_monitor_and_emits_lock_changed() {
    use std::sync::{Arc, Mutex};

    use runeshell_luau::{ExtensionManager, HostBridge};
    use runeshell_services::{ServiceHub, ThemeSource};

    let tmp = tempfile::tempdir().expect("tempdir");
    let shell_json = tmp.path().join("shell.json");
    let shell_toml = tmp.path().join("shell.toml");
    let theme_dir = tmp.path().join("current");
    std::fs::write(&shell_json, "{}").expect("write shell.json");
    std::fs::write(&shell_toml, "").expect("write shell.toml");
    std::fs::create_dir_all(&theme_dir).expect("mkdir theme");

    let ext_root = tmp.path().join("exts");
    let ext_dir = ext_root.join("test.lock_listener");
    std::fs::create_dir_all(&ext_dir).expect("mkdir lock ext");
    std::fs::write(
        ext_dir.join("manifest.toml"),
        r#"
id = "test.lock_listener"
name = "Lock Listener"
version = "0.1.0"
kinds = ["bar-widget"]
capabilities = ["lock"]
"#,
    )
    .expect("manifest");
    std::fs::write(
        ext_dir.join("init.luau"),
        r#"
local M = {}
function M.init(_ctx)
    shell.lock.on_change()
    return { history = {} }
end
function M.on_event(state, topic, payload)
    if topic == "lock.changed" then
        table.insert(state.history, tostring(payload.locked))
    end
end
function M.render_bar(state, _ctx)
    return ui.text(table.concat(state.history, ","))
end
return M
"#,
    )
    .expect("init.luau");

    let hub = ServiceHub::with_explicit_paths(
        ThemeSource::Bundled {
            id: "tokyo-night".to_owned(),
        },
        false,
        shell_json,
        shell_toml,
        theme_dir,
    );
    let bridge = Arc::new(crate::RealHostBridge::new(hub.clone()));
    let host: Arc<dyn HostBridge> = Arc::clone(&bridge) as Arc<dyn HostBridge>;
    let mut mgr = ExtensionManager::with_dirs(host, Some(ext_root), None);
    assert!(mgr.discover_and_load().is_empty());
    let ext_arc = Arc::new(Mutex::new(mgr));
    let (_app, ctrl) = crate::ShellController::headless_for_test_with_modal(
        hub.clone(),
        Vec::new(),
        false,
        Arc::clone(&ext_arc),
        crate::ActiveModalState::default(),
    );
    bridge.attach_controller(Arc::downgrade(&ctrl));
    bridge.attach_extensions(Arc::downgrade(&ext_arc));

    assert!(!hub.idle_monitor_status().in_idle_cycle);

    ctrl.session_locker()
        .simulate_lock_transition_for_test(true);
    let locked_status = hub.idle_monitor_status();
    assert!(
        locked_status.in_idle_cycle && locked_status.last_event == "locked",
        "IdleMonitor must reflect locked=true on lock transition, got {locked_status:?}"
    );

    ctrl.session_locker()
        .simulate_lock_transition_for_test(false);
    let unlocked_status = hub.idle_monitor_status();
    assert!(
        !unlocked_status.in_idle_cycle && unlocked_status.last_event == "unlocked",
        "IdleMonitor must clear locked=false on unlock transition, got {unlocked_status:?}"
    );

    let rendered = {
        let mut m = ext_arc.lock().expect("lock");
        m.render_bar("test.lock_listener", &runeshell_luau::MonitorCtx::default())
    };
    assert!(
        matches!(
            rendered,
            Some(runeshell_luau::ViewNode::Text { ref text, .. }) if text == "true,false"
        ),
        "lock.changed must emit for both lock (true) and unlock (false) transitions, got {rendered:?}"
    );

    bridge.shutdown();
    hub.stop();
}

#[test]
fn config_update_self_persists_to_aliased_legacy_bar_layout_entry() {
    use runeshell_luau::HostBridge;
    use runeshell_services::{ServiceHub, ShellConfig, ThemeSource};

    let tmp = tempfile::tempdir().expect("tempdir");
    let shell_json = tmp.path().join("shell.json");
    let shell_toml = tmp.path().join("shell.toml");
    let theme_dir = tmp.path().join("current");
    std::fs::write(
        &shell_json,
        r#"{
  "bar": {
    "layout": {
      "right": [
        { "id": "omarchy.audio", "showPercent": false }
      ]
    }
  }
}"#,
    )
    .expect("write shell.json");
    std::fs::write(&shell_toml, "").expect("write shell.toml");
    std::fs::create_dir_all(&theme_dir).expect("mkdir theme");

    let hub = ServiceHub::with_explicit_paths(
        ThemeSource::Bundled {
            id: "tokyo-night".to_owned(),
        },
        false,
        shell_json.clone(),
        shell_toml,
        theme_dir,
    );
    let bridge = crate::RealHostBridge::new(hub.clone());

    assert_eq!(
        bridge
            .config_get("runeshell.audio")
            .expect("initial config")["showPercent"],
        serde_json::json!(false)
    );

    let updated = bridge
        .config_update_self(
            "runeshell.audio",
            serde_json::json!({ "showPercent": true }),
        )
        .expect("update_self");
    assert_eq!(updated["showPercent"], serde_json::json!(true));
    assert_eq!(
        bridge
            .config_get("runeshell.audio")
            .expect("updated config")["showPercent"],
        serde_json::json!(true),
        "inline legacy bar entry must be updated rather than shadowed"
    );

    let disk = ShellConfig::load_from_path(&shell_json).expect("load shell.json");
    let (_, entry) = disk
        .bar
        .layout
        .find_entry("omarchy.audio")
        .expect("legacy bar entry preserved");
    assert_eq!(
        entry.settings.get("showPercent"),
        Some(&serde_json::json!(true))
    );

    hub.stop();
}

#[test]
fn notification_toast_surface_zero_idle_lifecycle_monitor_pinning_and_keyboard_mode() {
    use rune::{KeyPolicy, OverlayInput, OverlayLevel};
    use runeshell_services::{ServiceHub, ThemeSource};

    use crate::{
        NOTIFICATION_TOAST_SURFACE_ID, ShellComponent, ShellController, SurfaceContext,
        SurfaceHost, SurfacePlacement, SurfaceSpec,
    };

    struct StubToastSurface;
    impl ShellComponent for StubToastSurface {
        fn spec(&self) -> SurfaceSpec {
            SurfaceSpec {
                id: NOTIFICATION_TOAST_SURFACE_ID,
                namespace: "runeshell-notifications",
                placement: SurfacePlacement::FullScreen,
                level: OverlayLevel::AboveStatus,
                keys: KeyPolicy::None,
                input: OverlayInput::Regions,
                visible_on_start: false,
                fit_height: false,
            }
        }

        fn view(&self, _ctx: &SurfaceContext, _cx: &mut rune::Cx<SurfaceHost>) -> rune::El {
            rune::el()
        }
    }

    let dir = tempfile::tempdir().expect("tempdir");
    let hub = ServiceHub::with_explicit_paths(
        ThemeSource::Bundled {
            id: "tokyo-night".to_owned(),
        },
        true,
        dir.path().join("shell.json"),
        dir.path().join("shell.toml"),
        dir.path().join("theme"),
    );

    let (_app, ctrl) =
        ShellController::headless_for_test(hub.clone(), vec![Box::new(StubToastSurface)], true);

    // Initially 0 active toasts -> surface is hidden, monitor unpinned, keyboard mode off.
    assert!(
        !ctrl.visible_set().contains(NOTIFICATION_TOAST_SURFACE_ID),
        "toast surface must start hidden for zero-idle unmap"
    );
    assert!(ctrl.pinned_notification_monitor().is_none());
    assert!(!ctrl.is_notification_keyboard_mode());
    assert_eq!(ctrl.toggle_notification_keyboard_mode(), None);

    // 0 -> 1 active toast shows surface, pins focused monitor, and does NOT steal keyboard focus.
    let id1 = hub.notifications().send_test();
    assert_eq!(id1, 1);
    ctrl.sync_notification_toast_surface(&hub.snapshot());
    assert!(ctrl.visible_set().contains(NOTIFICATION_TOAST_SURFACE_ID));
    let pinned_mon = ctrl.pinned_notification_monitor();
    assert!(
        pinned_mon.is_some(),
        "focused Hyprland monitor must be pinned while toasts are live"
    );
    assert!(!ctrl.is_notification_keyboard_mode());

    // Keyboard mode activates cleanly when toasts are visible, and toggles back off.
    assert_eq!(ctrl.toggle_notification_keyboard_mode(), Some(true));
    assert!(ctrl.is_notification_keyboard_mode());
    assert!(!ctrl.set_notification_keyboard_mode(false));
    assert!(!ctrl.is_notification_keyboard_mode());

    // Re-enable keyboard mode, then dismiss last toast -> >0 -> 0 immediately hides surface,
    // releases keyboard mode, and clears monitor pin!
    assert!(ctrl.set_notification_keyboard_mode(true));
    assert!(ctrl.is_notification_keyboard_mode());
    let _ = hub.notifications().dismiss_all();
    ctrl.sync_notification_toast_surface(&hub.snapshot());
    assert!(
        !ctrl.visible_set().contains(NOTIFICATION_TOAST_SURFACE_ID),
        "toast surface must unmap immediately when 0 toasts remain"
    );
    assert!(ctrl.pinned_notification_monitor().is_none());
    assert!(!ctrl.is_notification_keyboard_mode());

    hub.stop();
}

#[test]
fn notifications_omarchy_compat_and_native_ipc_full_parity() {
    use runeshell_ipc::{OmarchyCompatReply, OmarchyCompatRequest, Response};
    use runeshell_services::{IncomingNotification, NotificationUrgency, ServiceHub, ThemeSource};

    use crate::{ShellController, dispatch_omarchy_compat};

    let dir = tempfile::tempdir().expect("tempdir");
    let hub = ServiceHub::with_explicit_paths(
        ThemeSource::Bundled {
            id: "tokyo-night".to_owned(),
        },
        true,
        dir.path().join("shell.json"),
        dir.path().join("shell.toml"),
        dir.path().join("theme"),
    );
    let (_app, ctrl) = ShellController::headless_for_test(hub.clone(), Vec::new(), false);

    let compat = |target: &str, method: &str, args: &[&str]| {
        dispatch_omarchy_compat(
            &ctrl,
            &OmarchyCompatRequest {
                target: target.to_owned(),
                method: method.to_owned(),
                args: args.iter().map(|s| (*s).to_owned()).collect(),
            },
        )
    };

    // 1. All 15 Omarchy compat `notifications` methods.
    assert_eq!(
        compat("notifications", "ping", &[]),
        OmarchyCompatReply::ok("ok")
    );
    assert_eq!(
        compat("notifications", "isDnd", &[]),
        OmarchyCompatReply::ok("off")
    );
    assert_eq!(
        compat("notifications", "setDnd", &["true"]),
        OmarchyCompatReply::ok("on")
    );
    assert_eq!(
        compat("notifications", "toggleDnd", &[]),
        OmarchyCompatReply::ok("off")
    );
    assert_eq!(
        compat("notifications", "count", &[]),
        OmarchyCompatReply::ok("0")
    );
    assert_eq!(
        compat("notifications", "keyboard", &[]),
        OmarchyCompatReply::ok("none")
    );
    assert_eq!(
        compat("notifications", "dismissOne", &[]),
        OmarchyCompatReply::ok("none")
    );
    assert_eq!(
        compat("notifications", "act", &[]),
        OmarchyCompatReply::ok("none")
    );

    // Seed two notifications with actions.
    let n1 = hub.notifications().ingest(IncomingNotification {
        app_name: "Mail".to_owned(),
        summary: "Quarterly Report".to_owned(),
        body: "Ready for review".to_owned(),
        actions: vec![
            "default".to_owned(),
            "Open".to_owned(),
            "archive".to_owned(),
            "Archive".to_owned(),
        ],
        urgency: NotificationUrgency::Normal,
        ..IncomingNotification::default()
    });
    let n2 = hub.notifications().ingest(IncomingNotification {
        app_name: "Chat".to_owned(),
        summary: "Deploy Complete".to_owned(),
        body: "All checks green".to_owned(),
        actions: vec!["reply".to_owned(), "Reply".to_owned()],
        urgency: NotificationUrgency::Normal,
        ..IncomingNotification::default()
    });
    assert_eq!(
        compat("notifications", "count", &[]),
        OmarchyCompatReply::ok("2")
    );
    assert_eq!(
        compat("notifications", "expand", &[]),
        OmarchyCompatReply::ok("expanded")
    );
    assert_eq!(
        compat("notifications", "expand", &[]),
        OmarchyCompatReply::ok("collapsed")
    );
    assert_eq!(
        compat("notifications", "keyboard", &[]),
        OmarchyCompatReply::ok("on")
    );
    assert_eq!(
        compat("notifications", "keyboard", &[]),
        OmarchyCompatReply::ok("off")
    );

    let probe_reply = compat("notifications", "probe", &[]);
    match probe_reply {
        OmarchyCompatReply::Ok(body) => {
            let parsed: serde_json::Value =
                serde_json::from_str(&body).expect("probe reply must be valid JSON");
            assert_eq!(parsed["ownedDbus"], serde_json::json!(false));
            assert_eq!(parsed["toasts"], serde_json::json!(2));
            assert_eq!(parsed["history"], serde_json::json!(2));
            assert_eq!(parsed["unread"], serde_json::json!(2));
            assert_eq!(parsed["doNotDisturb"], serde_json::json!(false));
        }
        other => panic!("expected Ok probe reply, got {other:?}"),
    }

    // invokeAction 0 on newest (n2) invokes "reply" and dismisses n2.
    assert_eq!(
        compat("notifications", "invokeAction", &["0"]),
        OmarchyCompatReply::ok("ok")
    );
    assert_eq!(
        compat("notifications", "count", &[]),
        OmarchyCompatReply::ok("1")
    );

    // dismiss by summary substring dismisses n1.
    assert_eq!(
        compat("notifications", "dismiss", &["quarterly"]),
        OmarchyCompatReply::ok("ok")
    );
    assert_eq!(
        compat("notifications", "count", &[]),
        OmarchyCompatReply::ok("0")
    );

    // showHistory toggles Notification Center & marks unread as read.
    assert_eq!(
        compat("notifications", "showHistory", &[]),
        OmarchyCompatReply::ok("ok")
    );
    assert_eq!(hub.notifications().snapshot().unread_count, 0);

    // 2. Native `runeshell ipc call notifications <action>` parity.
    assert!(matches!(
        ctrl.dispatch_target("notifications", "ping", &[]),
        Response::Ok { message: Some(ref m), .. } if m == "ok"
    ));
    assert!(matches!(
        ctrl.dispatch_target("notifications", "test", &[]),
        Response::Ok { .. }
    ));
    assert_eq!(hub.notifications().snapshot().active_toasts.len(), 1);
    assert!(matches!(
        ctrl.dispatch_target("notifications", "dnd", &["on".to_owned()]),
        Response::Ok { message: Some(ref m), .. } if m == "on"
    ));
    assert!(matches!(
        ctrl.dispatch_target("notifications", "dnd", &["off".to_owned()]),
        Response::Ok { message: Some(ref m), .. } if m == "off"
    ));
    assert!(matches!(
        ctrl.dispatch_target("notifications", "status", &[]),
        Response::Ok { data: Some(ref d), .. } if d["toasts"] == 1
    ));
    assert!(matches!(
        ctrl.dispatch_target("notifications", "history", &[]),
        Response::Ok { data: Some(serde_json::Value::Array(ref arr)), .. } if arr.len() >= 3
    ));
    assert!(matches!(
        ctrl.dispatch_target("notifications", "dismiss", &["--all".to_owned()]),
        Response::Ok { message: Some(ref m), .. } if m == "ok"
    ));
    assert_eq!(hub.notifications().snapshot().active_toasts.len(), 0);
    assert!(matches!(
        ctrl.dispatch_target("notifications", "clear", &[]),
        Response::Ok { .. }
    ));
    assert!(hub.notifications().snapshot().history.is_empty());

    // Suppress unused variable warnings for n1/n2 ids.
    assert!(n1.id > 0 && n2.id > n1.id);

    hub.stop();
}

#[test]
fn real_host_bridge_implements_all_15_notifications_methods_open_settings_and_event_fanout() {
    use std::sync::Arc;

    use runeshell_luau::{HostBridge, UiCommand};
    use runeshell_services::{
        IncomingNotification, NotificationUrgency, ServiceHub, ServiceSlice, ShellConfig,
        ThemeSource,
    };

    use crate::{EXTENSION_EVENT_SLICES, RealHostBridge};

    let dir = tempfile::tempdir().expect("tempdir");
    let shell_json = dir.path().join("shell.json");
    let hub = ServiceHub::with_explicit_paths(
        ThemeSource::Bundled {
            id: "tokyo-night".to_owned(),
        },
        false,
        shell_json.clone(),
        dir.path().join("shell.toml"),
        dir.path().join("theme"),
    );

    let bridge =
        Arc::new(RealHostBridge::new(hub.clone()).with_shell_json_path(shell_json.clone()));

    // Verify all 15 HostBridge::notifications_* methods.
    assert!(!bridge.notifications_is_dnd("ext").expect("is_dnd"));
    assert!(bridge.notifications_set_dnd("ext", true).expect("set_dnd"));
    assert!(bridge.notifications_is_dnd("ext").expect("is_dnd true"));
    assert!(!bridge.notifications_toggle_dnd("ext").expect("toggle_dnd"));

    let test_id = bridge.notifications_send_test("ext").expect("send_test");
    assert!(test_id >= 1);

    let n2 = hub.notifications().ingest(IncomingNotification {
        app_name: "ChatApp".to_owned(),
        summary: "Ping".to_owned(),
        body: "Hello".to_owned(),
        actions: vec![
            "default".to_owned(),
            "Open".to_owned(),
            "reply".to_owned(),
            "Reply".to_owned(),
        ],
        urgency: NotificationUrgency::Normal,
        ..IncomingNotification::default()
    });

    let status = bridge.notifications_status("ext").expect("status");
    assert_eq!(status["active_count"], serde_json::json!(2));
    assert_eq!(status["history_count"], serde_json::json!(2));
    assert_eq!(status["unread_count"], serde_json::json!(2));

    let active = bridge
        .notifications_list_active("ext")
        .expect("list_active");
    assert_eq!(active.as_array().map(Vec::len), Some(2));

    let history = bridge
        .notifications_list_history("ext", Some(1))
        .expect("list_history");
    assert_eq!(history.as_array().map(Vec::len), Some(1));

    assert!(
        bridge
            .notifications_invoke_action("ext", n2.id, "reply")
            .expect("invoke_action")
    );
    assert!(
        bridge
            .notifications_invoke("ext", Some(test_id))
            .expect("invoke")
    );

    let test_id2 = bridge.notifications_send_test("ext").expect("send_test 2");
    assert!(
        bridge
            .notifications_dismiss("ext", Some(test_id2))
            .expect("dismiss")
    );
    let _ = bridge.notifications_send_test("ext").expect("send_test 3");
    assert_eq!(
        bridge
            .notifications_dismiss_all("ext")
            .expect("dismiss_all"),
        1
    );

    bridge
        .notifications_mark_all_read("ext")
        .expect("mark_all_read");
    assert_eq!(hub.notifications().snapshot().unread_count, 0);

    assert!(
        bridge
            .notifications_remove_history("ext", test_id)
            .expect("remove_history")
    );
    bridge
        .notifications_clear_history("ext")
        .expect("clear_history");
    assert!(hub.notifications().snapshot().history.is_empty());

    // set_app_muted updates NotificationService (lowercase-normalized) and persists into shell.json.
    bridge
        .notifications_set_app_muted("ext", "Slack", true)
        .expect("set_app_muted");
    assert_eq!(
        hub.notifications().snapshot().muted_apps,
        vec!["slack".to_owned()]
    );
    let disk_cfg = ShellConfig::load_from_path(&shell_json).expect("reload shell.json");
    assert_eq!(
        disk_cfg.effective_notifications().muted_apps,
        vec!["slack".to_owned()]
    );

    // UiCommand::Custom { name: "open_settings", payload } handles requested page cleanly.
    let res = bridge
        .ui_command(
            "runeshell.notifications",
            UiCommand::Custom {
                name: "open_settings".to_owned(),
                payload: serde_json::json!("notifications"),
            },
        )
        .expect("open_settings custom command");
    assert_eq!(res["ok"], serde_json::json!(true));
    assert_eq!(res["page"], serde_json::json!("notifications"));

    // ServiceSlice::Notifications is in EXTENSION_EVENT_SLICES.
    assert!(EXTENSION_EVENT_SLICES.contains(&ServiceSlice::Notifications));

    bridge.shutdown();
    hub.stop();
}

#[test]
fn notification_toast_mutual_exclusion_isolation_with_launcher_and_modals() {
    use rune::{KeyPolicy, OverlayInput, OverlayLevel};
    use runeshell_services::{ServiceHub, ThemeSource};

    use crate::{
        LAUNCHER_SURFACE_ID, NOTIFICATION_TOAST_SURFACE_ID, ShellComponent, ShellController,
        SurfaceContext, SurfaceHost, SurfacePlacement, SurfaceSpec,
    };

    struct StubToastSurface;
    impl ShellComponent for StubToastSurface {
        fn spec(&self) -> SurfaceSpec {
            SurfaceSpec {
                id: NOTIFICATION_TOAST_SURFACE_ID,
                namespace: "runeshell-notifications",
                placement: SurfacePlacement::FullScreen,
                level: OverlayLevel::AboveStatus,
                keys: KeyPolicy::None,
                input: OverlayInput::Regions,
                visible_on_start: false,
                fit_height: false,
            }
        }

        fn view(&self, _ctx: &SurfaceContext, _cx: &mut rune::Cx<SurfaceHost>) -> rune::El {
            rune::el()
        }
    }

    let dir = tempfile::tempdir().expect("tempdir");
    let hub = ServiceHub::with_explicit_paths(
        ThemeSource::Bundled {
            id: "tokyo-night".to_owned(),
        },
        true,
        dir.path().join("shell.json"),
        dir.path().join("shell.toml"),
        dir.path().join("theme"),
    );

    let (_app, ctrl) =
        ShellController::headless_for_test(hub.clone(), vec![Box::new(StubToastSurface)], true);

    // 1. Show an active toast and activate keyboard navigation mode on the toast stack.
    let _ = hub.notifications().send_test();
    ctrl.sync_notification_toast_surface(&hub.snapshot());
    assert!(ctrl.visible_set().contains(NOTIFICATION_TOAST_SURFACE_ID));
    assert!(ctrl.set_notification_keyboard_mode(true));
    assert!(ctrl.is_notification_keyboard_mode());

    // 2. Opening the embedded Start Menu launcher MUST NOT hide active toasts, while releasing
    //    toast keyboard mode so Start Menu takes exclusive keyboard focus cleanly.
    assert!(ctrl.show_launcher_route("apps"));
    assert!(ctrl.visible_set().contains(LAUNCHER_SURFACE_ID));
    assert!(
        ctrl.visible_set().contains(NOTIFICATION_TOAST_SURFACE_ID),
        "opening Start Menu must keep active notification toasts visible"
    );
    assert!(
        !ctrl.is_notification_keyboard_mode(),
        "opening Start Menu must release notification keyboard mode"
    );

    // 3. Bidirectional isolation: a new notification arriving while Start Menu is open must NOT
    //    close Start Menu!
    let _ = hub.notifications().send_test();
    ctrl.sync_notification_toast_surface(&hub.snapshot());
    assert!(
        ctrl.visible_set().contains(LAUNCHER_SURFACE_ID),
        "arriving notifications must never dismiss the open Start Menu"
    );
    assert!(ctrl.visible_set().contains(NOTIFICATION_TOAST_SURFACE_ID));

    hub.stop();
}

#[test]
fn notification_invoke_and_action_release_keyboard_mode_even_for_resident_toasts() {
    use runeshell_ipc::{OmarchyCompatReply, OmarchyCompatRequest};
    use runeshell_services::{IncomingNotification, NotificationUrgency, ServiceHub, ThemeSource};

    use crate::{ShellController, dispatch_omarchy_compat};

    let dir = tempfile::tempdir().expect("tempdir");
    let hub = ServiceHub::with_explicit_paths(
        ThemeSource::Bundled {
            id: "tokyo-night".to_owned(),
        },
        true,
        dir.path().join("shell.json"),
        dir.path().join("shell.toml"),
        dir.path().join("theme"),
    );
    let (_app, ctrl) = ShellController::headless_for_test(hub.clone(), Vec::new(), false);

    // Resident notification remains in active_toasts after invoke/action, so keyboard mode must
    // still explicitly release instead of relying on >0 -> 0 dismissal.
    let n = hub.notifications().ingest(IncomingNotification {
        app_name: "Music".to_owned(),
        summary: "Now Playing".to_owned(),
        body: "Track 1".to_owned(),
        actions: vec!["next".to_owned(), "Next".to_owned()],
        urgency: NotificationUrgency::Normal,
        resident: true,
        ..IncomingNotification::default()
    });
    ctrl.sync_notification_toast_surface(&hub.snapshot());

    assert!(ctrl.set_notification_keyboard_mode(true));
    assert!(ctrl.is_notification_keyboard_mode());
    let act_reply = dispatch_omarchy_compat(
        &ctrl,
        &OmarchyCompatRequest {
            target: "notifications".to_owned(),
            method: "act".to_owned(),
            args: Vec::new(),
        },
    );
    assert_eq!(act_reply, OmarchyCompatReply::ok("ok"));
    assert_eq!(hub.notifications().snapshot().active_toasts.len(), 1);
    assert!(
        !ctrl.is_notification_keyboard_mode(),
        "invoking a resident notification must release keyboard mode"
    );

    assert!(ctrl.set_notification_keyboard_mode(true));
    assert!(ctrl.is_notification_keyboard_mode());
    let action_reply = dispatch_omarchy_compat(
        &ctrl,
        &OmarchyCompatRequest {
            target: "notifications".to_owned(),
            method: "invokeAction".to_owned(),
            args: vec!["0".to_owned()],
        },
    );
    assert_eq!(action_reply, OmarchyCompatReply::ok("ok"));
    assert_eq!(hub.notifications().snapshot().active_toasts.len(), 1);
    assert!(
        !ctrl.is_notification_keyboard_mode(),
        "invoking a resident notification action must release keyboard mode"
    );
    assert!(n.id >= 1);

    hub.stop();
}

#[test]
fn notification_toast_mute_action_persists_and_settings_unmute_reconciles_runtime_mutes() {
    use std::sync::{Arc, Mutex, Weak};

    use runeshell_services::{ServiceHub, ShellConfig, ThemeSource};
    use startmenu_app::settings::ShellSettingsHost;

    use crate::{RuntimeShellSettings, ShellAction, ShellController, ShellControllerSettingsHost};

    let dir = tempfile::tempdir().expect("tempdir");
    let shell_json = dir.path().join("shell.json");
    let hub = ServiceHub::with_explicit_paths(
        ThemeSource::Bundled {
            id: "tokyo-night".to_owned(),
        },
        true,
        shell_json.clone(),
        dir.path().join("shell.toml"),
        dir.path().join("theme"),
    );
    let (_app, ctrl) = ShellController::headless_for_test(hub.clone(), Vec::new(), false);

    // 1. Toast-card mute dispatches ShellAction::SetNotificationAppMuted -> persists to shell.json!
    ctrl.execute_action_for_test(ShellAction::SetNotificationAppMuted {
        app_name: "Slack".to_owned(),
        muted: true,
    });
    assert_eq!(
        hub.notifications().snapshot().muted_apps,
        vec!["slack".to_owned()]
    );
    let disk_after_mute = ShellConfig::load_from_path(&shell_json).expect("reload after mute");
    assert_eq!(
        disk_after_mute.effective_notifications().muted_apps,
        vec!["slack".to_owned()]
    );

    // 2. Also add a runtime-only mute ("Discord"), then unmute both via SettingsHost -> both
    //    config and runtime_muted_apps are reconciled and cleared!
    assert!(hub.notifications().set_app_muted("Discord", true));
    let settings_host = ShellControllerSettingsHost::new(
        Weak::new(),
        hub.clone(),
        None,
        Arc::new(Mutex::new(RuntimeShellSettings::default())),
        "/tmp/test.sock".to_owned(),
    )
    .with_config_paths(shell_json.clone(), dir.path().join("shell.toml"));
    let mut cfg = settings_host.shell_config();
    assert_eq!(
        cfg.effective_notifications().muted_apps.len(),
        2,
        "settings host must surface persisted + runtime muted apps"
    );
    let mut notif = cfg.effective_notifications();
    notif.muted_apps.clear();
    cfg.notifications = Some(notif);
    settings_host
        .update_shell_config(cfg)
        .expect("persist unmute");

    assert!(
        hub.notifications().snapshot().muted_apps.is_empty(),
        "unmuting in Settings must reconcile both persisted and runtime muted apps"
    );
    let disk_after_unmute = ShellConfig::load_from_path(&shell_json).expect("reload after unmute");
    assert!(
        disk_after_unmute
            .effective_notifications()
            .muted_apps
            .is_empty()
    );

    hub.stop();
}

#[test]
fn notification_toast_monitor_pinning_survives_sync_all_surfaces_and_recovers_on_output_removed() {
    use rune::{KeyPolicy, OverlayInput, OverlayLevel};
    use runeshell_services::{HyprlandMonitor, ServiceHub, ThemeSource};

    use crate::{
        NOTIFICATION_TOAST_SURFACE_ID, OutputChangeEvent, OutputInfo, ShellComponent,
        ShellController, SurfaceContext, SurfaceHost, SurfacePlacement, SurfaceSpec,
    };

    struct StubToastSurface;
    impl ShellComponent for StubToastSurface {
        fn spec(&self) -> SurfaceSpec {
            SurfaceSpec {
                id: NOTIFICATION_TOAST_SURFACE_ID,
                namespace: "runeshell-notifications",
                placement: SurfacePlacement::FullScreen,
                level: OverlayLevel::AboveStatus,
                keys: KeyPolicy::None,
                input: OverlayInput::Regions,
                visible_on_start: false,
                fit_height: false,
            }
        }

        fn view(&self, _ctx: &SurfaceContext, _cx: &mut rune::Cx<SurfaceHost>) -> rune::El {
            rune::el()
        }
    }

    let dir = tempfile::tempdir().expect("tempdir");
    let hub = ServiceHub::with_explicit_paths(
        ThemeSource::Bundled {
            id: "tokyo-night".to_owned(),
        },
        true,
        dir.path().join("shell.json"),
        dir.path().join("shell.toml"),
        dir.path().join("theme"),
    );

    let (_app, ctrl) =
        ShellController::headless_for_test(hub.clone(), vec![Box::new(StubToastSurface)], false);

    ctrl.handle_output_event(OutputChangeEvent::Added(OutputInfo {
        global_name: 10,
        connector_name: "DP-1".to_owned(),
        logical_width: 2560.0,
        logical_height: 1440.0,
        scale: 1.0,
    }));
    ctrl.handle_output_event(OutputChangeEvent::Added(OutputInfo {
        global_name: 20,
        connector_name: "eDP-1".to_owned(),
        logical_width: 1920.0,
        logical_height: 1080.0,
        scale: 1.0,
    }));

    // 1. Focus DP-1 and show a toast -> pinned to DP-1 (global 10).
    let _ = hub.notifications().send_test();
    let mut snap = hub.snapshot();
    snap.hyprland.monitors = vec![
        HyprlandMonitor {
            id: 0,
            name: "DP-1".to_owned(),
            width: 2560,
            height: 1440,
            scale: 1.0,
            focused: true,
            active_workspace_id: 1,
        },
        HyprlandMonitor {
            id: 1,
            name: "eDP-1".to_owned(),
            width: 1920,
            height: 1080,
            scale: 1.0,
            focused: false,
            active_workspace_id: 2,
        },
    ];
    ctrl.sync_notification_toast_surface(&snap);
    assert_eq!(ctrl.pinned_notification_monitor().as_deref(), Some("DP-1"));
    assert_eq!(
        ctrl.surface_monitor_target_for_test(NOTIFICATION_TOAST_SURFACE_ID),
        Some((Some(10), Some("DP-1".to_owned())))
    );

    // 2. Even when pinned_gid is None (name-only pin) and Hyprland focus moves to eDP-1,
    //    sync_all_surfaces must preserve "DP-1" instead of teleporting the visible toast stack!
    ctrl.set_surface_monitor_target_for_test(
        NOTIFICATION_TOAST_SURFACE_ID,
        None,
        Some("DP-1".to_owned()),
    );
    snap.hyprland.monitors[0].focused = false;
    snap.hyprland.monitors[1].focused = true;
    ctrl.sync_all_surfaces_for_test(&snap);
    assert_eq!(
        ctrl.surface_monitor_target_for_test(NOTIFICATION_TOAST_SURFACE_ID)
            .and_then(|(_, name)| name),
        Some("DP-1".to_owned()),
        "sync_all_surfaces must preserve visible notifications-toast monitor name"
    );

    // Restore global_id = 10 on DP-1, then disconnect DP-1 while toast is still active!
    ctrl.set_surface_monitor_target_for_test(
        NOTIFICATION_TOAST_SURFACE_ID,
        Some(10),
        Some("DP-1".to_owned()),
    );
    ctrl.handle_output_event(OutputChangeEvent::Removed {
        global_name: 10,
        connector_name: "DP-1".to_owned(),
    });
    assert_eq!(
        ctrl.pinned_notification_monitor().as_deref(),
        Some("eDP-1"),
        "removing pinned DP-1 while toasts are live must re-resolve onto surviving eDP-1"
    );
    assert_eq!(
        ctrl.surface_monitor_target_for_test(NOTIFICATION_TOAST_SURFACE_ID),
        Some((Some(20), Some("eDP-1".to_owned())))
    );

    // 3. Dismiss all toasts and remove eDP-1 -> pin & monitor_global_id clear cleanly to None.
    let _ = hub.notifications().dismiss_all();
    ctrl.sync_notification_toast_surface(&hub.snapshot());
    ctrl.handle_output_event(OutputChangeEvent::Removed {
        global_name: 20,
        connector_name: "eDP-1".to_owned(),
    });
    assert!(ctrl.pinned_notification_monitor().is_none());
    assert_eq!(
        ctrl.surface_monitor_target_for_test(NOTIFICATION_TOAST_SURFACE_ID)
            .and_then(|(gid, _)| gid),
        None
    );

    hub.stop();
}
