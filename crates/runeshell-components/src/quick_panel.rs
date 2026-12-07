//! Companion demonstrated shell component: a toggleable top-right Quick Panel overlay showcasing
//! multi-surface Quickshell coordination, live Hyprland telemetry, theme switching, and IPC.

use rune::{
    Align, Cursor, Cx, El, Key, KeyEvent, KeyPolicy, OverlayInput, OverlayLevel, ScreenEdge, Tx,
    col, el, row, spacer, text,
};
use runeshell_core::{
    NOTIFICATION_CENTER_EXTENSION_ID, ShellAction, ShellComponent, ShellDispatcher, SurfaceContext,
    SurfaceHost, SurfacePlacement, SurfaceSpec,
};
use strata_kit::look::Look;

use crate::panel_ui::resolve_panel_card_border;

/// Stable surface & IPC id for the Quick Panel drawer.
pub const QUICK_PANEL_ID: &str = "quick-panel";

const PANEL_WIDTH: f32 = 340.0;
const PANEL_HEIGHT: f32 = 360.0;

/// Toggleable Quick Panel drawer hosted alongside [`crate::StatusBar`].
#[derive(Clone, Debug)]
pub struct QuickPanel {
    terminal_cmd: String,
}

impl Default for QuickPanel {
    fn default() -> Self {
        Self::new()
    }
}

impl QuickPanel {
    /// Creates a new [`QuickPanel`], picking an installed Wayland terminal (`foot`, `kitty`, or
    /// `ghostty`) for the "Launch Terminal" action.
    #[must_use]
    pub fn new() -> Self {
        Self {
            terminal_cmd: detect_terminal_cmd(),
        }
    }
}

impl ShellComponent for QuickPanel {
    fn spec(&self) -> SurfaceSpec {
        SurfaceSpec {
            id: QUICK_PANEL_ID,
            namespace: "runeshell-quick-panel",
            placement: SurfacePlacement::Edge {
                edge: ScreenEdge::Top,
                margin: 12.0,
                align: Align::End,
                inset: 12.0,
                size: (PANEL_WIDTH, PANEL_HEIGHT),
            },
            level: OverlayLevel::AboveStatus,
            keys: KeyPolicy::OnDemand,
            input: OverlayInput::All,
            visible_on_start: false,
            fit_height: true,
        }
    }

    fn view(&self, ctx: &SurfaceContext, _cx: &mut Cx<SurfaceHost>) -> El {
        let look = &ctx.snapshot.theme.look;
        let kit = &look.kit;
        let hypr = &ctx.snapshot.hyprland;

        let monitor_desc = hypr.focused_monitor().map_or_else(
            || "No monitor".to_owned(),
            |m| format!("{} • {}×{} @{:.1}x", m.name, m.width, m.height, m.scale),
        );
        let session_state = if hypr.connected {
            "Connected to Hyprland IPC"
        } else {
            "Disconnected (Preview Mode)"
        };
        let launcher_state = if ctx.snapshot.launcher.daemon_ready {
            "omarchy-startmenu (warm)"
        } else if ctx.snapshot.launcher.available {
            "omarchy-startmenu (preview)"
        } else {
            "unavailable"
        };
        let notif = &ctx.snapshot.notifications;
        let notif_state = if notif.dbus_owned {
            if notif.dnd {
                "org.freedesktop.Notifications (DND)"
            } else {
                "org.freedesktop.Notifications (Active)"
            }
        } else if notif.dnd {
            "Standby (DND)"
        } else {
            "Standby"
        };
        let dnd_label = if notif.dnd { "DND: On" } else { "DND: Off" };
        let floating_label = if ctx.prefs.floating_bar {
            "Switch Bar to Docked Top"
        } else {
            "Switch Bar to Floating Island"
        };
        let terminal_cmd = self.terminal_cmd.clone();

        let (border_w, border_color) =
            resolve_panel_card_border(1.0, kit.c.border_base, Some(&ctx.snapshot.theme.effects));
        let mut card = col()
            .key("quick-panel-root")
            .role("dialog")
            .label("RuneShell Quick Panel")
            .w(PANEL_WIDTH)
            .padding(14.0)
            .gap(10.0)
            .radius(look.round(10.0))
            .fill(kit.alpha(kit.c.bg_base, 0.96));
        if border_w > 0.0 {
            card = card.border(border_w, border_color);
        }
        let card = card
            .child(header_row(look))
            .child(divider(look))
            .child(telemetry_block(
                look,
                session_state,
                launcher_state,
                notif_state,
                &monitor_desc,
                hypr.active_workspace_id,
                hypr.total_windows(),
                &ctx.socket_label,
            ))
            .child(divider(look))
            .child(
                col()
                    .key("quick-panel-actions")
                    .w_full()
                    .gap(6.0)
                    .child(
                        row()
                            .key("qp-native-row")
                            .w_full()
                            .gap(6.0)
                            .child(compact_button(
                                "qp-notif-center",
                                "Notifications",
                                false,
                                look,
                                |host| {
                                    host.dispatch(ShellAction::TogglePanel(
                                        NOTIFICATION_CENTER_EXTENSION_ID.to_owned(),
                                    ));
                                },
                            ))
                            .child(compact_button(
                                "qp-audio-panel",
                                "Sound",
                                false,
                                look,
                                |host| {
                                    host.dispatch(ShellAction::TogglePanel(
                                        "runeshell.audio".to_owned(),
                                    ));
                                },
                            ))
                            .child(compact_button(
                                "qp-bluetooth-panel",
                                "Bluetooth",
                                false,
                                look,
                                |host| {
                                    host.dispatch(ShellAction::TogglePanel(
                                        "runeshell.bluetooth".to_owned(),
                                    ));
                                },
                            )),
                    )
                    .child(
                        row()
                            .key("qp-dnd-row")
                            .w_full()
                            .gap(6.0)
                            .child(compact_button(
                                "qp-notif-dnd",
                                dnd_label,
                                notif.dnd,
                                look,
                                |host| host.dispatch(ShellAction::ToggleDnd),
                            ))
                            .child(compact_button(
                                "qp-notif-test",
                                "Test",
                                false,
                                look,
                                |host| {
                                    host.dispatch(ShellAction::SendTestNotification);
                                },
                            ))
                            .child(compact_button(
                                "qp-notif-dismiss",
                                "Dismiss All",
                                false,
                                look,
                                |host| {
                                    host.dispatch(ShellAction::DismissNotification { all: true })
                                },
                            )),
                    )
                    .child(action_button(
                        "qp-launcher",
                        "Open Start Menu (Alt+Space)",
                        false,
                        look,
                        |host| {
                            host.dispatch(ShellAction::ToggleLauncher {
                                route: "root".to_owned(),
                            });
                        },
                    ))
                    .child(action_button(
                        "qp-launcher-settings",
                        "Launcher Settings",
                        false,
                        look,
                        |host| host.dispatch(ShellAction::OpenLauncherSettings),
                    ))
                    .child(action_button(
                        "qp-terminal",
                        &format!("Launch Terminal ({})", self.terminal_cmd),
                        false,
                        look,
                        move |host| {
                            host.dispatch(ShellAction::SpawnCommand(terminal_cmd.clone()));
                            host.dispatch(ShellAction::HideSurface(QUICK_PANEL_ID.to_owned()));
                        },
                    ))
                    .child(action_button(
                        "qp-floating",
                        floating_label,
                        false,
                        look,
                        |host| host.dispatch(ShellAction::ToggleBarFloating),
                    ))
                    .child(action_button(
                        "qp-theme",
                        &format!("Cycle Theme ({})", ctx.snapshot.theme.name),
                        false,
                        look,
                        |host| host.dispatch(ShellAction::CycleTheme),
                    ))
                    .child(action_button(
                        "qp-reload",
                        "Reload Hyprland & Theme",
                        false,
                        look,
                        |host| {
                            host.dispatch(ShellAction::ReloadTheme);
                            host.dispatch(ShellAction::ReloadHyprland);
                        },
                    ))
                    .child(action_button(
                        "qp-quit",
                        "Quit RuneShell Daemon",
                        true,
                        look,
                        |host| host.dispatch(ShellAction::Quit),
                    )),
            )
            .child(
                text("Press Esc or Alt+D to dismiss")
                    .font(kit.ty.small)
                    .color(kit.c.text_muted),
            );

        ctx.snapshot.theme.effects.apply_to(card)
    }

    fn on_key(
        &mut self,
        _ctx: &SurfaceContext,
        key: &KeyEvent,
        _tx: &mut Tx,
        dispatcher: &ShellDispatcher,
    ) -> bool {
        if key.key == Key::Escape {
            dispatcher.dispatch(ShellAction::HideSurface(QUICK_PANEL_ID.to_owned()));
            return true;
        }
        false
    }

    fn on_ipc(
        &self,
        action: &str,
        _args: &[String],
        dispatcher: &ShellDispatcher,
    ) -> Result<String, String> {
        match action {
            "open-terminal" => {
                dispatcher.dispatch(ShellAction::SpawnCommand(self.terminal_cmd.clone()));
                Ok(format!("spawned {}", self.terminal_cmd))
            }
            other => Err(format!("quick-panel does not support action `{other}`")),
        }
    }
}

fn header_row(look: &Look) -> El {
    let kit = &look.kit;
    row()
        .key("qp-header")
        .w_full()
        .items_center()
        .child(
            text("Quick Panel")
                .font(look.ty.title)
                .color(kit.c.text_strong),
        )
        .child(spacer())
        .child(
            el().key("qp-close-btn")
                .role("button")
                .label("Close Quick Panel")
                .h(24.0)
                .px(8.0)
                .center()
                .radius(look.round(5.0))
                .fill(kit.c.layer_01)
                .hover_fill(kit.c.hover)
                .border(1.0, kit.c.border_muted)
                .cursor(Cursor::Pointer)
                .on_press(|host: &mut SurfaceHost| {
                    host.dispatch(ShellAction::HideSurface(QUICK_PANEL_ID.to_owned()));
                })
                .child(text("Esc").font(kit.ty.small).color(kit.c.text_muted)),
        )
}

#[expect(
    clippy::too_many_arguments,
    reason = "renders a single flat telemetry summary block"
)]
fn telemetry_block(
    look: &Look,
    session_state: &str,
    launcher_state: &str,
    notif_state: &str,
    monitor_desc: &str,
    active_ws: i32,
    total_windows: u32,
    socket_label: &str,
) -> El {
    let kit = &look.kit;
    col()
        .key("qp-telemetry")
        .w_full()
        .padding(10.0)
        .gap(5.0)
        .radius(look.round(6.0))
        .fill(kit.c.layer_01)
        .border(1.0, kit.c.border_muted)
        .child(telemetry_line(
            "Session",
            session_state,
            kit.c.text_accent,
            look,
        ))
        .child(telemetry_line(
            "Launcher",
            launcher_state,
            kit.c.text_base,
            look,
        ))
        .child(telemetry_line(
            "Notifications",
            notif_state,
            kit.c.text_base,
            look,
        ))
        .child(telemetry_line(
            "Monitor",
            monitor_desc,
            kit.c.text_base,
            look,
        ))
        .child(telemetry_line(
            "Workspace",
            &format!("#{active_ws} ({total_windows} open windows)"),
            kit.c.text_base,
            look,
        ))
        .child(telemetry_line(
            "IPC Socket",
            socket_label,
            kit.c.text_muted,
            look,
        ))
}

fn telemetry_line(label: &str, value: &str, value_color: rune::Color, look: &Look) -> El {
    let kit = &look.kit;
    row()
        .w_full()
        .gap(8.0)
        .items_center()
        .child(text(label).font(kit.ty.small).color(kit.c.text_muted))
        .child(spacer())
        .child(
            text(value)
                .font(kit.ty.small_medium)
                .color(value_color)
                .truncate(),
        )
}

fn compact_button(
    key: &'static str,
    label: &str,
    highlight: bool,
    look: &Look,
    on_press: impl Fn(&mut SurfaceHost) + 'static,
) -> El {
    let kit = &look.kit;
    let fill = if highlight {
        kit.c.danger.bg
    } else {
        kit.c.layer_01
    };
    let border = if highlight {
        kit.c.danger.border
    } else {
        kit.c.border_muted
    };
    let ink = if highlight {
        kit.c.danger.fg
    } else {
        kit.c.text_base
    };

    el().key(key)
        .role("button")
        .label(label)
        .grow(1.0)
        .h(30.0)
        .px(6.0)
        .center()
        .radius(look.round(6.0))
        .fill(fill)
        .hover_fill(if highlight {
            kit.alpha(kit.c.danger.fg, 0.22)
        } else {
            kit.c.hover
        })
        .border(1.0, border)
        .cursor(Cursor::Pointer)
        .on_press(on_press)
        .child(text(label).font(kit.ty.small_medium).color(ink).truncate())
}

fn action_button(
    key: &'static str,
    label: &str,
    danger: bool,
    look: &Look,
    on_press: impl Fn(&mut SurfaceHost) + 'static,
) -> El {
    let kit = &look.kit;
    let fill = if danger {
        kit.c.danger.bg
    } else {
        kit.c.layer_01
    };
    let border = if danger {
        kit.c.danger.border
    } else {
        kit.c.border_muted
    };
    let ink = if danger {
        kit.c.danger.fg
    } else {
        kit.c.text_base
    };

    row()
        .key(key)
        .role("button")
        .label(label)
        .w_full()
        .h(32.0)
        .px(10.0)
        .items_center()
        .radius(look.round(6.0))
        .fill(fill)
        .hover_fill(if danger {
            kit.alpha(kit.c.danger.fg, 0.22)
        } else {
            kit.c.hover
        })
        .border(1.0, border)
        .cursor(Cursor::Pointer)
        .on_press(on_press)
        .child(text(label).font(kit.ty.ui_compact).color(ink))
}

fn divider(look: &Look) -> El {
    el().w_full().h(1.0).fill(look.kit.c.border_muted)
}

fn detect_terminal_cmd() -> String {
    if let Ok(explicit) = std::env::var("RUNESHELL_TERMINAL")
        && !explicit.trim().is_empty()
    {
        return explicit;
    }
    for candidate in ["foot", "kitty", "ghostty", "alacritty"] {
        if command_in_path(candidate) {
            return candidate.to_owned();
        }
    }
    "foot".to_owned()
}

fn command_in_path(binary: &str) -> bool {
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|dir| dir.join(binary).is_file())
}
