//! Primary demonstrated shell component: a Strata-styled Wayland top status bar displaying live
//! Hyprland workspaces, active window title, theme switcher chip, wall clock, and Quick Panel toggle.

use std::collections::BTreeMap;

use rune::{
    Cursor, Cx, El, KeyPolicy, OverlayInput, OverlayLevel, ScreenEdge, el, row, spacer, text,
};
use runeshell_core::{
    ShellAction, ShellComponent, ShellDispatcher, SurfaceContext, SurfaceHost, SurfacePlacement,
    SurfaceSpec,
};
use runeshell_services::HokumSection;
use strata_kit::look::Look;

use crate::quick_panel::QUICK_PANEL_ID;

/// Stable surface & IPC id for the top status bar.
pub const STATUS_BAR_ID: &str = "status-bar";
/// Logical height of the top bar in Wayland points (matches `addreserved` in `hyprland-dev.conf`).
pub const BAR_HEIGHT: f32 = 38.0;

const MIN_WORKSPACE_SLOTS: i32 = 5;

/// Top-edge Wayland layer-shell status bar component.
#[derive(Clone, Debug, Default)]
pub struct StatusBar {
    min_workspaces: i32,
}

impl StatusBar {
    /// Creates a new [`StatusBar`] showing at least `1..=5` workspace slots.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            min_workspaces: MIN_WORKSPACE_SLOTS,
        }
    }
}

impl ShellComponent for StatusBar {
    fn spec(&self) -> SurfaceSpec {
        SurfaceSpec {
            id: STATUS_BAR_ID,
            namespace: "runeshell-bar",
            placement: SurfacePlacement::Bar {
                edge: ScreenEdge::Top,
                height: BAR_HEIGHT,
                floating_margin_x: 12.0,
                floating_margin_y: 8.0,
            },
            level: OverlayLevel::Status,
            keys: KeyPolicy::None,
            input: OverlayInput::All,
            visible_on_start: true,
            fit_height: false,
        }
    }

    fn view(&self, ctx: &SurfaceContext, _cx: &mut Cx<SurfaceHost>) -> El {
        let look = &ctx.snapshot.theme.look;
        let kit = &look.kit;
        let floating = ctx.prefs.floating_bar;
        let radius = if floating { look.round(10.0) } else { 0.0 };

        let mut bar = row()
            .key("status-bar-root")
            .role("toolbar")
            .label("RuneShell Status Bar")
            .w_full()
            .h(BAR_HEIGHT)
            .px(10.0)
            .gap(10.0)
            .items_center()
            .radius(radius)
            .fill(kit.alpha(kit.c.bg_base, 0.94))
            .child(launcher_button(ctx, look))
            .child(workspace_strip(ctx, look, self.min_workspaces))
            .child(spacer())
            .child(active_window_pill(ctx, look))
            .child(spacer())
            .child(hokum_tray_group(ctx, look))
            .child(theme_chip(ctx, look))
            .child(clock_pill(ctx, look))
            .child(controls_button(ctx, look));

        bar = if floating {
            bar.border(1.0, kit.c.border_base)
        } else {
            bar.border_sides([0.0, 0.0, 1.0, 0.0], kit.c.border_muted)
        };

        if floating && look.glow.on {
            bar = bar.shadow(
                2.0,
                look.glow.radius * 0.75,
                look.glow.color.alpha(look.glow.opacity * 0.7),
            );
        }

        bar
    }

    fn on_ipc(
        &self,
        action: &str,
        args: &[String],
        dispatcher: &ShellDispatcher,
    ) -> Result<String, String> {
        match action {
            "toggle-floating" => {
                dispatcher.dispatch(ShellAction::ToggleBarFloating);
                Ok("toggled floating bar".to_owned())
            }
            "cycle-theme" => {
                dispatcher.dispatch(ShellAction::CycleTheme);
                Ok("cycled theme".to_owned())
            }
            "toggle-launcher" => {
                let route = args.first().cloned().unwrap_or_else(|| "root".to_owned());
                dispatcher.dispatch(ShellAction::ToggleLauncher { route });
                Ok("toggled launcher".to_owned())
            }
            other => Err(format!("status-bar does not support action `{other}`")),
        }
    }
}

fn launcher_button(ctx: &SurfaceContext, look: &Look) -> El {
    let kit = &look.kit;
    let launcher = &ctx.snapshot.launcher;
    let dot_color = if launcher.daemon_ready {
        kit.c.bg_accent
    } else if launcher.available {
        kit.c.text_accent
    } else {
        kit.c.text_muted
    };

    row()
        .key("bar-launcher-btn")
        .role("button")
        .label("Toggle Omarchy Start Menu Launcher")
        .h(26.0)
        .px(10.0)
        .gap(7.0)
        .items_center()
        .radius(look.round(6.0))
        .fill(kit.c.layer_01)
        .hover_fill(kit.c.hover)
        .border(
            1.0,
            if launcher.daemon_ready {
                kit.c.border_base
            } else {
                kit.c.border_muted
            },
        )
        .cursor(Cursor::Pointer)
        .on_press(|host: &mut SurfaceHost| {
            host.dispatch(ShellAction::ToggleLauncher {
                route: "root".to_owned(),
            });
        })
        .child(el().w(6.0).h(6.0).radius(3.0).fill(dot_color))
        .child(
            text("START")
                .font(kit.ty.small_medium)
                .color(kit.c.text_strong),
        )
}

fn workspace_strip(ctx: &SurfaceContext, look: &Look, min_slots: i32) -> El {
    let kit = &look.kit;
    let hypr = &ctx.snapshot.hyprland;

    let mut slots: BTreeMap<i32, u32> = BTreeMap::new();
    for id in 1..=min_slots {
        slots.insert(id, 0);
    }
    for ws in &hypr.workspaces {
        if ws.id > 0 {
            slots.insert(ws.id, ws.windows);
        }
    }
    if hypr.active_workspace_id > 0 {
        slots.entry(hypr.active_workspace_id).or_insert(0);
    }

    let mut strip = row()
        .key("bar-workspaces")
        .role("tablist")
        .label("Hyprland Workspaces")
        .h(26.0)
        .px(3.0)
        .gap(3.0)
        .items_center()
        .radius(look.round(6.0))
        .fill(kit.alpha(kit.c.layer_01, 0.75))
        .border(1.0, kit.c.border_muted);

    for (ws_id, windows) in slots {
        let active = hypr.active_workspace_id == ws_id;
        let occupied = windows > 0;

        let fill = if active {
            kit.c.bg_accent
        } else if occupied {
            kit.alpha(kit.c.bg_accent, 0.14)
        } else {
            kit.alpha(kit.c.layer_02, 0.0)
        };
        let ink = if active {
            kit.c.text_inverse
        } else if occupied {
            kit.c.text_strong
        } else {
            kit.c.text_muted
        };

        let mut pill = row()
            .key(format!("bar-ws-{ws_id}"))
            .role("tab")
            .label(format!("Workspace {ws_id}"))
            .h(20.0)
            .min_w(24.0)
            .px(7.0)
            .gap(4.0)
            .center()
            .radius(look.round(4.0))
            .fill(fill)
            .hover_fill(if active { kit.c.bg_accent } else { kit.c.hover })
            .cursor(Cursor::Pointer)
            .on_press(move |host: &mut SurfaceHost| {
                host.dispatch(ShellAction::SwitchWorkspace(ws_id));
            })
            .child(text(ws_id.to_string()).font(kit.ty.small_medium).color(ink));

        if occupied && !active {
            pill = pill.child(el().w(4.0).h(4.0).radius(2.0).fill(kit.c.text_accent));
        }

        strip = strip.child(pill);
    }

    strip
}

fn active_window_pill(ctx: &SurfaceContext, look: &Look) -> El {
    let kit = &look.kit;
    let hypr = &ctx.snapshot.hyprland;

    let (badge, title) = match &hypr.active_window {
        Some(win) if !win.title.is_empty() => (
            (!win.class.is_empty()).then_some(win.class.as_str()),
            win.title.as_str(),
        ),
        _ => (None, "Desktop"),
    };

    let mut pill = row()
        .key("bar-active-window")
        .h(26.0)
        .max_w(480.0)
        .px(10.0)
        .gap(8.0)
        .items_center()
        .radius(look.round(6.0))
        .fill(kit.alpha(kit.c.layer_01, 0.85))
        .border(1.0, kit.c.border_muted);

    if let Some(app_class) = badge {
        pill = pill.child(
            text(app_class)
                .font(kit.ty.small_medium)
                .color(kit.c.text_accent),
        );
    }

    pill.child(
        text(title)
            .font(kit.ty.small)
            .color(kit.c.text_base)
            .truncate(),
    )
}

fn theme_chip(ctx: &SurfaceContext, look: &Look) -> El {
    let kit = &look.kit;
    let theme = &ctx.snapshot.theme;
    let prefix = if theme.from_omarchy {
        "omarchy"
    } else {
        "strata"
    };

    row()
        .key("bar-theme-chip")
        .role("button")
        .label("Cycle shell theme")
        .h(26.0)
        .px(9.0)
        .gap(6.0)
        .items_center()
        .radius(look.round(6.0))
        .fill(kit.c.layer_01)
        .hover_fill(kit.c.hover)
        .border(1.0, kit.c.border_muted)
        .cursor(Cursor::Pointer)
        .on_press(|host: &mut SurfaceHost| {
            host.dispatch(ShellAction::CycleTheme);
        })
        .child(el().w(7.0).h(7.0).radius(3.5).fill(kit.c.bg_accent))
        .child(
            text(format!("{prefix}: {}", theme.name))
                .font(kit.ty.small)
                .color(kit.c.text_muted),
        )
}

fn clock_pill(ctx: &SurfaceContext, look: &Look) -> El {
    let kit = &look.kit;
    let clock = &ctx.snapshot.clock;

    row()
        .key("bar-clock")
        .h(26.0)
        .px(10.0)
        .gap(8.0)
        .items_center()
        .radius(look.round(6.0))
        .fill(kit.c.layer_01)
        .border(1.0, kit.c.border_muted)
        .child(
            text(&clock.date_short)
                .font(kit.ty.small)
                .color(kit.c.text_muted),
        )
        .child(
            text(&clock.time_seconds)
                .font(kit.ty.small_medium)
                .color(kit.c.text_strong),
        )
}

fn hokum_tray_group(ctx: &SurfaceContext, look: &Look) -> El {
    let kit = &look.kit;
    let hokum = &ctx.snapshot.hokum;
    let dnd = hokum.dnd;
    let dnd_fill = if dnd {
        kit.c.danger.bg
    } else if hokum.daemon_ready {
        kit.alpha(kit.c.bg_accent, 0.14)
    } else {
        kit.alpha(kit.c.layer_02, 0.0)
    };
    let dnd_ink = if dnd {
        kit.c.danger.fg
    } else if hokum.daemon_ready {
        kit.c.text_accent
    } else {
        kit.c.text_muted
    };

    row()
        .key("bar-hokum-group")
        .h(26.0)
        .px(3.0)
        .gap(3.0)
        .items_center()
        .radius(look.round(6.0))
        .fill(kit.alpha(kit.c.layer_01, 0.85))
        .border(1.0, kit.c.border_muted)
        .child(hokum_mini_btn(
            "bar-hokum-sound",
            "Open Hokum Sound",
            "Vol",
            kit.alpha(kit.c.layer_02, 0.0),
            kit.c.text_base,
            look,
            |host| host.dispatch(ShellAction::OpenHokum(HokumSection::Sound)),
        ))
        .child(hokum_mini_btn(
            "bar-hokum-bt",
            "Open Hokum Bluetooth",
            "BT",
            kit.alpha(kit.c.layer_02, 0.0),
            kit.c.text_base,
            look,
            |host| host.dispatch(ShellAction::OpenHokum(HokumSection::Bluetooth)),
        ))
        .child(hokum_mini_btn(
            "bar-hokum-dnd",
            "Toggle Hokum Do Not Disturb",
            if dnd { "DND" } else { "Notif" },
            dnd_fill,
            dnd_ink,
            look,
            |host| host.dispatch(ShellAction::ToggleDnd),
        ))
}

fn hokum_mini_btn(
    key: &'static str,
    a11y_label: &'static str,
    label: &str,
    fill: rune::Color,
    ink: rune::Color,
    look: &Look,
    on_press: impl Fn(&mut SurfaceHost) + 'static,
) -> El {
    let kit = &look.kit;
    el().key(key)
        .role("button")
        .label(a11y_label)
        .h(20.0)
        .px(7.0)
        .center()
        .radius(look.round(4.0))
        .fill(fill)
        .hover_fill(kit.c.hover)
        .cursor(Cursor::Pointer)
        .on_press(on_press)
        .child(text(label).font(kit.ty.small_medium).color(ink))
}

fn controls_button(ctx: &SurfaceContext, look: &Look) -> El {
    let kit = &look.kit;
    let open = ctx.is_surface_visible(QUICK_PANEL_ID);

    el().key("bar-controls-btn")
        .role("button")
        .label("Open Quick Panel")
        .h(26.0)
        .px(9.0)
        .center()
        .radius(look.round(6.0))
        .fill(if open {
            kit.alpha(kit.c.bg_accent, 0.20)
        } else {
            kit.c.layer_01
        })
        .hover_fill(kit.c.hover)
        .border(
            1.0,
            if open {
                kit.c.border_active
            } else {
                kit.c.border_muted
            },
        )
        .cursor(Cursor::Pointer)
        .on_press(|host: &mut SurfaceHost| {
            host.dispatch(ShellAction::ToggleSurface(QUICK_PANEL_ID.to_owned()));
        })
        .child(
            text(if open { "Panel ✓" } else { "Panel" })
                .font(kit.ty.small_medium)
                .color(if open {
                    kit.c.text_accent
                } else {
                    kit.c.text_base
                }),
        )
}
