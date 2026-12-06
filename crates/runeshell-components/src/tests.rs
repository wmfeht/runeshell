use std::sync::{Arc, Mutex};

use rune::{KeyPolicy, OverlayInput, ScreenEdge};
use runeshell_core::{ShellAction, ShellComponent, ShellDispatcher, SurfacePlacement};

use crate::{QUICK_PANEL_ID, QuickPanel, STATUS_BAR_ID, StatusBar};

#[test]
fn status_bar_spec_is_top_non_activating_layer_surface() {
    let bar = StatusBar::new();
    let spec = bar.spec();
    assert_eq!(spec.id, STATUS_BAR_ID);
    assert_eq!(spec.namespace, "runeshell-bar");
    assert_eq!(spec.keys, KeyPolicy::None);
    assert_eq!(spec.input, OverlayInput::All);
    assert!(spec.visible_on_start);
    assert!(matches!(
        spec.placement,
        SurfacePlacement::Bar {
            edge: ScreenEdge::Top,
            ..
        }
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
    assert!(matches!(actions[3], ShellAction::SpawnCommand(_)));
}
