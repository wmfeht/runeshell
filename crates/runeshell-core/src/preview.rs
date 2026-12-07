//! Standalone floating preview window rendering registered shell components over a simulated
//! desktop canvas (useful for quick iteration outside a layer-shell compositor).

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use anyhow::{Result, anyhow};
use rune::{App, AppHandle, AppSpec, Cx, El, Key, KeyEvent, Tx, col, el, row, spacer, text};
use runeshell_services::{ServiceHub, ShellSnapshot};

use crate::APP_ID;
use crate::surface::{ShellAction, ShellComponent, ShellDispatcher, ShellPrefs, SurfacePlacement};

const PREVIEW_WIDTH: f32 = 1280.0;
const PREVIEW_HEIGHT: f32 = 680.0;

struct PreviewState {
    snapshot: ShellSnapshot,
    prefs: ShellPrefs,
    visible_surfaces: BTreeSet<String>,
    components: Vec<Box<dyn ShellComponent>>,
    dispatcher: ShellDispatcher,
}

/// Runs registered shell components inside a single standalone floating Rune preview window.
///
/// # Errors
/// Returns an error if the Rune event loop fails to launch.
pub fn run_preview(
    hub: ServiceHub,
    initial_prefs: ShellPrefs,
    components: Vec<Box<dyn ShellComponent>>,
) -> Result<()> {
    rune::set_app_id(APP_ID);

    let shell_fonts = crate::fonts::shell_fonts();
    let app = App::new(AppSpec {
        fonts: strata_kit::fonts::FONTS,
        families: shell_fonts.app_families(),
        on_key: Some(on_preview_key),
        ..AppSpec::new(
            "RuneShell (Component Preview)",
            (PREVIEW_WIDTH, PREVIEW_HEIGHT),
            unused_init,
            render_preview,
        )
    })
    .float_on_open()
    .args(std::iter::empty::<String>());

    let handle: AppHandle<PreviewState> = app.handle();
    let prefs_lock = Arc::new(Mutex::new(initial_prefs.clone()));
    let visible_lock = Arc::new(Mutex::new(
        components
            .iter()
            .filter_map(|c| {
                let spec = c.spec();
                spec.visible_on_start.then(|| spec.id.to_owned())
            })
            .collect::<BTreeSet<String>>(),
    ));

    let dispatcher = {
        let app_h = handle.clone();
        let hub_c = hub.clone();
        let prefs_c = Arc::clone(&prefs_lock);
        let vis_c = Arc::clone(&visible_lock);
        ShellDispatcher::new(move |action| match action {
            ShellAction::SwitchWorkspace(id) => {
                let _ = hub_c.switch_workspace(id);
            }
            ShellAction::ShowSurface(id) => {
                vis_c
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .insert(id);
                sync_preview(&app_h, &hub_c, &prefs_c, &vis_c);
            }
            ShellAction::HideSurface(id) => {
                vis_c
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&id);
                sync_preview(&app_h, &hub_c, &prefs_c, &vis_c);
            }
            ShellAction::ToggleSurface(id) => {
                {
                    let mut vis = vis_c
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if !vis.remove(&id) {
                        vis.insert(id);
                    }
                }
                sync_preview(&app_h, &hub_c, &prefs_c, &vis_c);
            }
            ShellAction::CycleTheme => {
                let _ = hub_c.cycle_theme();
            }
            ShellAction::SetThemeSource(source) => {
                hub_c.set_theme_source(source);
            }
            ShellAction::ReloadTheme => {
                hub_c.reload_theme();
                hub_c.refresh_hyprland();
            }
            ShellAction::ReloadHyprland => {
                let _ = hub_c.reload_hyprland();
            }
            ShellAction::ToggleBarFloating => {
                {
                    let mut p = prefs_c
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    p.floating_bar = !p.floating_bar;
                }
                sync_preview(&app_h, &hub_c, &prefs_c, &vis_c);
            }
            ShellAction::ToggleBarHidden
            | ShellAction::SetBarHidden(_)
            | ShellAction::SyncBarHidden
            | ShellAction::RequestPopout { .. }
            | ShellAction::DismissPopout
            | ShellAction::ShowTooltip { .. }
            | ShellAction::ShowPanelTooltip { .. }
            | ShellAction::HideTooltip { .. } => {}
            ShellAction::ToggleLauncher { route } => {
                let _ = hub_c.toggle_launcher(&route);
            }
            ShellAction::OpenLauncherSettings => {
                let _ = hub_c.open_launcher_settings();
            }
            ShellAction::OpenSettings { .. } => {
                let _ = hub_c.open_launcher_settings();
            }
            ShellAction::OpenModal { .. }
            | ShellAction::ToggleModal { .. }
            | ShellAction::CloseModal { .. } => {}
            ShellAction::ToggleDnd => {
                let _ = hub_c.toggle_dnd();
            }
            ShellAction::DismissNotification { all } => {
                let _ = hub_c.dismiss_notification(all);
            }
            ShellAction::InvokeNotification => {
                let _ = hub_c.invoke_notification();
            }
            ShellAction::TogglePanel(_) | ShellAction::SetNotificationKeyboardMode(_) => {}
            ShellAction::SetNotificationAppMuted { app_name, muted } => {
                let _ = hub_c.set_notification_app_muted(&app_name, muted);
            }
            ShellAction::FocusNotificationWindow {
                sender_pid,
                desktop_entry,
                app_name,
            } => {
                hub_c.focus_notification_window(sender_pid, desktop_entry, app_name);
            }
            ShellAction::SendTestNotification => {
                let _ = hub_c.send_test_notification();
            }
            ShellAction::SpawnCommand(cmd) => {
                let _ = hub_c.spawn_command(&cmd);
            }
            ShellAction::Quit => {
                hub_c.stop();
                app_h.quit();
            }
        })
    };

    {
        let app_h = handle.clone();
        let hub_c = hub.clone();
        let prefs_c = Arc::clone(&prefs_lock);
        let vis_c = Arc::clone(&visible_lock);
        hub.subscribe(move |_| {
            sync_preview(&app_h, &hub_c, &prefs_c, &vis_c);
        });
    }
    hub.start();

    let initial_snap = hub.snapshot();
    let initial_visible = visible_lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();

    let app = app.init(move || PreviewState {
        snapshot: initial_snap,
        prefs: initial_prefs,
        visible_surfaces: initial_visible,
        components,
        dispatcher,
    });

    let res = app.try_run();
    hub.stop();
    res.map_err(|err| anyhow!("preview window exited with error: {err}"))
}

fn sync_preview(
    handle: &AppHandle<PreviewState>,
    hub: &ServiceHub,
    prefs_lock: &Arc<Mutex<ShellPrefs>>,
    vis_lock: &Arc<Mutex<BTreeSet<String>>>,
) {
    let snap = hub.snapshot();
    let prefs = prefs_lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let visible = vis_lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    handle.update(move |state, _| {
        state.snapshot = snap;
        state.prefs = prefs;
        state.visible_surfaces = visible;
    });
}

fn render_preview(state: &PreviewState, _cx: &mut Cx<PreviewState>) -> El {
    let look = &state.snapshot.theme.look;
    let kit = &look.kit;

    // Preview canvas backdrop simulating a Hyprland wallpaper/desktop behind shell overlays.
    let mut canvas = col()
        .key("preview-desktop")
        .w_full()
        .h_full()
        .fill(kit.c.bg_deep)
        .linear_gradient(
            std::f32::consts::FRAC_PI_4,
            [
                (0.0, kit.c.bg_base),
                (0.55, kit.c.bg_deep),
                (1.0, kit.alpha(kit.c.bg_accent, 0.16)),
            ],
        );

    let bar_pad_x = if state.prefs.floating_bar { 14.0 } else { 0.0 };
    let bar_pad_t = if state.prefs.floating_bar { 10.0 } else { 0.0 };

    // Top bar preview (note: in preview mode, controls use PreviewState handlers via a wrapper bar
    // that mirrors the live ShellComponent visual tree).
    canvas = canvas.child(
        col()
            .key("preview-bar-slot")
            .w_full()
            .px(bar_pad_x)
            .pt(bar_pad_t)
            .child(preview_bar_strip(state)),
    );

    if state.visible_surfaces.contains("quick-panel") {
        canvas = canvas.child(
            row()
                .key("preview-panel-row")
                .w_full()
                .pt(12.0)
                .pr(14.0)
                .child(spacer())
                .child(preview_quick_panel(state)),
        );
    }

    canvas = canvas.child(
        col()
            .key("preview-hint")
            .grow(1.0)
            .w_full()
            .center()
            .gap(8.0)
            .child(
                text("RuneShell Standalone Preview")
                    .font(look.ty.title)
                    .color(kit.c.text_strong),
            )
            .child(
                text(format!(
                    "Mounted {} shell components • Theme: {} • Run `mise run hypr-dev` for live layer-shell in nested Hyprland",
                    state.components.len(),
                    state.snapshot.theme.name,
                ))
                .font(kit.ty.ui_compact)
                .color(kit.c.text_muted),
            ),
    );

    canvas
}

fn preview_bar_strip(state: &PreviewState) -> El {
    let look = &state.snapshot.theme.look;
    let kit = &look.kit;
    let hypr = &state.snapshot.hyprland;
    let clock = &state.snapshot.clock;
    let radius = if state.prefs.floating_bar {
        look.round(10.0)
    } else {
        0.0
    };

    let mut workspaces = row().key("pv-workspaces").gap(4.0).items_center();
    for id in 1..=5 {
        let active = hypr.active_workspace_id == id;
        let occupied = hypr.workspaces.iter().any(|w| w.id == id && w.windows > 0);
        let fill = if active {
            kit.c.bg_accent
        } else if occupied {
            kit.alpha(kit.c.bg_accent, 0.16)
        } else {
            kit.alpha(kit.c.layer_02, 0.65)
        };
        let ink = if active {
            kit.c.text_inverse
        } else if occupied {
            kit.c.text_strong
        } else {
            kit.c.text_muted
        };
        workspaces = workspaces.child(
            el().key(format!("pv-ws-{id}"))
                .h(24.0)
                .min_w(26.0)
                .px(8.0)
                .center()
                .radius(look.round(6.0))
                .fill(fill)
                .hover_fill(if active { kit.c.bg_accent } else { kit.c.hover })
                .cursor(rune::Cursor::Pointer)
                .on_press(move |s: &mut PreviewState| {
                    s.dispatcher.dispatch(ShellAction::SwitchWorkspace(id));
                })
                .child(text(id.to_string()).font(kit.ty.small_medium).color(ink)),
        );
    }

    let active_title = hypr.active_window.as_ref().map_or_else(
        || format!("Workspace {}", hypr.active_workspace_id),
        |w| {
            if w.class.is_empty() {
                w.title.clone()
            } else {
                format!("{} — {}", w.class, w.title)
            }
        },
    );

    let panel_open = state.visible_surfaces.contains("quick-panel");
    row()
        .key("pv-bar")
        .w_full()
        .h(38.0)
        .px(12.0)
        .gap(10.0)
        .items_center()
        .radius(radius)
        .fill(kit.alpha(kit.c.bg_base, 0.94))
        .border(1.0, kit.c.border_muted)
        .child(
            el().key("pv-brand")
                .h(26.0)
                .px(10.0)
                .center()
                .radius(look.round(6.0))
                .fill(if panel_open {
                    kit.c.bg_accent
                } else {
                    kit.c.layer_01
                })
                .border(1.0, kit.c.border_muted)
                .cursor(rune::Cursor::Pointer)
                .on_press(|s: &mut PreviewState| {
                    s.dispatcher.dispatch(ShellAction::ToggleLauncher {
                        route: "root".to_owned(),
                    });
                })
                .child(
                    text("APPS")
                        .font(kit.ty.small_medium)
                        .color(kit.c.text_accent),
                ),
        )
        .child(
            el().key("pv-panel-btn")
                .h(26.0)
                .px(10.0)
                .center()
                .radius(look.round(6.0))
                .fill(if panel_open {
                    kit.c.bg_accent
                } else {
                    kit.c.layer_01
                })
                .border(1.0, kit.c.border_muted)
                .cursor(rune::Cursor::Pointer)
                .on_press(|s: &mut PreviewState| {
                    s.dispatcher
                        .dispatch(ShellAction::ToggleSurface("quick-panel".to_owned()));
                })
                .child(
                    text("PANEL")
                        .font(kit.ty.small_medium)
                        .color(if panel_open {
                            kit.c.text_inverse
                        } else {
                            kit.c.text_muted
                        }),
                ),
        )
        .child(workspaces)
        .child(spacer())
        .child(
            el().key("pv-active-win")
                .px(10.0)
                .h(24.0)
                .center()
                .radius(look.round(6.0))
                .fill(kit.alpha(kit.c.layer_01, 0.8))
                .child(
                    text(active_title)
                        .font(kit.ty.small_medium)
                        .color(kit.c.text_base)
                        .truncate(),
                ),
        )
        .child(spacer())
        .child(
            el().key("pv-theme-chip")
                .h(24.0)
                .px(8.0)
                .center()
                .radius(look.round(6.0))
                .fill(kit.c.layer_01)
                .border(1.0, kit.c.border_muted)
                .hover_fill(kit.c.hover)
                .cursor(rune::Cursor::Pointer)
                .on_press(|s: &mut PreviewState| {
                    s.dispatcher.dispatch(ShellAction::CycleTheme);
                })
                .child(
                    text(&state.snapshot.theme.name)
                        .font(kit.ty.small)
                        .color(kit.c.text_muted),
                ),
        )
        .child(
            el().key("pv-clock")
                .h(24.0)
                .px(10.0)
                .center()
                .radius(look.round(6.0))
                .fill(kit.c.layer_01)
                .child(
                    text(format!("{}  {}", clock.date_short, clock.time_seconds))
                        .font(kit.ty.small_medium)
                        .color(kit.c.text_strong),
                ),
        )
}

fn preview_quick_panel(state: &PreviewState) -> El {
    let look = &state.snapshot.theme.look;
    let kit = &look.kit;
    let floating_label = if state.prefs.floating_bar {
        "Bar Mode: Floating Island"
    } else {
        "Bar Mode: Docked Top"
    };

    col()
        .key("pv-quick-panel")
        .w(320.0)
        .padding(14.0)
        .gap(10.0)
        .radius(look.round(10.0))
        .fill(kit.alpha(kit.c.bg_base, 0.96))
        .border(1.0, kit.c.border_base)
        .shadow(6.0, 20.0, kit.alpha(kit.c.black, 0.35))
        .child(
            text("Quick Panel (Preview)")
                .font(look.ty.title)
                .color(kit.c.text_strong),
        )
        .child(
            el().key("pv-btn-float")
                .w_full()
                .h(32.0)
                .px(10.0)
                .items_center()
                .radius(look.round(6.0))
                .fill(kit.c.layer_01)
                .hover_fill(kit.c.hover)
                .cursor(rune::Cursor::Pointer)
                .on_press(|s: &mut PreviewState| {
                    s.dispatcher.dispatch(ShellAction::ToggleBarFloating);
                })
                .child(
                    text(floating_label)
                        .font(kit.ty.ui_compact)
                        .color(kit.c.text_base),
                ),
        )
        .child(
            el().key("pv-btn-theme")
                .w_full()
                .h(32.0)
                .px(10.0)
                .items_center()
                .radius(look.round(6.0))
                .fill(kit.c.layer_01)
                .hover_fill(kit.c.hover)
                .cursor(rune::Cursor::Pointer)
                .on_press(|s: &mut PreviewState| {
                    s.dispatcher.dispatch(ShellAction::CycleTheme);
                })
                .child(
                    text(format!("Cycle Theme ({})", state.snapshot.theme.name))
                        .font(kit.ty.ui_compact)
                        .color(kit.c.text_accent),
                ),
        )
}

fn on_preview_key(state: &mut PreviewState, key: &KeyEvent, _tx: &mut Tx) -> bool {
    if key.key == Key::Escape {
        if state.visible_surfaces.contains("quick-panel") {
            state
                .dispatcher
                .dispatch(ShellAction::HideSurface("quick-panel".to_owned()));
        } else {
            state.dispatcher.dispatch(ShellAction::Quit);
        }
        return true;
    }
    false
}

fn unused_init() -> PreviewState {
    unreachable!("PreviewState is initialized via App::init")
}

// Keep SurfacePlacement referenced when preview runs even if custom layouts are extended later.
#[expect(
    dead_code,
    reason = "helper reserved for future multi-surface preview placement"
)]
fn is_bar(placement: SurfacePlacement) -> bool {
    matches!(placement, SurfacePlacement::Bar { .. })
}
