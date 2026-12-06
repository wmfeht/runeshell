use rune::{Align, OverlayPlacement, ScreenEdge};

use crate::surface::{ShellPrefs, SurfacePlacement};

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
        false,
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

    // With an active exclusive-zone strut reserving 38px, pull the bar flush to y = 0.
    let (_, docked_with_strut) = bar.resolve(
        1440.0,
        &ShellPrefs {
            floating_bar: false,
        },
        true,
    );
    assert_eq!(
        docked_with_strut,
        OverlayPlacement::Edge {
            edge: ScreenEdge::Top,
            margin: -38.0,
            align: Align::Center,
            inset: 0.0,
        }
    );

    let (float_size, float_place) = bar.resolve(1440.0, &ShellPrefs { floating_bar: true }, false);
    assert_eq!(float_size, (1416.0, 38.0));
    assert_eq!(
        float_place,
        OverlayPlacement::Edge {
            edge: ScreenEdge::Top,
            margin: 8.0,
            align: Align::Center,
            inset: 0.0,
        }
    );

    // With floating exclusive-zone strut reserving 46px (38 + 8), margin 8 - 46 = -38 lands the
    // floating island at y = 8..46 while tiled windows stay below y = 46.
    let (_, float_with_strut) = bar.resolve(1440.0, &ShellPrefs { floating_bar: true }, true);
    assert_eq!(
        float_with_strut,
        OverlayPlacement::Edge {
            edge: ScreenEdge::Top,
            margin: -38.0,
            align: Align::Center,
            inset: 0.0,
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
        false,
    );
    assert_eq!(size, (1440.0, 38.0));
}

#[test]
fn computes_exclusive_zone_only_for_bars() {
    let bar = SurfacePlacement::Bar {
        edge: ScreenEdge::Top,
        height: 38.0,
        floating_margin_x: 12.0,
        floating_margin_y: 8.0,
    };
    assert_eq!(
        bar.exclusive_zone(&ShellPrefs {
            floating_bar: false,
        }),
        Some((ScreenEdge::Top, 38))
    );
    assert_eq!(
        bar.exclusive_zone(&ShellPrefs { floating_bar: true }),
        Some((ScreenEdge::Top, 46))
    );

    let drawer = SurfacePlacement::Edge {
        edge: ScreenEdge::Top,
        margin: 50.0,
        align: Align::End,
        inset: 12.0,
        size: (340.0, 360.0),
    };
    assert_eq!(
        drawer.exclusive_zone(&ShellPrefs {
            floating_bar: false,
        }),
        None
    );
    assert_eq!(
        SurfacePlacement::FullScreen.exclusive_zone(&ShellPrefs {
            floating_bar: false,
        }),
        None
    );
}
