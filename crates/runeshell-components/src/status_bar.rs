//! Primary shell status bar component rendered via the 5-zone Omarchy bar composer
//! ([`crate::bar_chrome`]), displaying live Hyprland workspaces, active window title, native
//! controls, theme switcher, wall clock, and Quick Panel trigger.

use std::collections::BTreeMap;

use rune::{Cursor, Cx, El, KeyPolicy, OverlayInput, OverlayLevel, el, row, text};
use runeshell_core::{
    BarEdge, ShellAction, ShellComponent, ShellDispatcher, SurfaceContext, SurfaceHost,
    SurfacePlacement, SurfaceSpec, compute_bar_bleed_insets,
};
use strata_kit::icons::IconName;
use strata_kit::look::Look;

use crate::bar_chrome::{
    BarBackgroundMode, BarGlyph, BarIconButtonSpec, BarMetrics, BarSlotKind, FiveZoneBarOptions,
    FiveZoneSlots, bar_icon_button, compose_five_zone_bar,
};
use crate::quick_panel::QUICK_PANEL_ID;

/// Stable surface & IPC id for the top status bar.
pub const STATUS_BAR_ID: &str = "status-bar";
/// Default logical height of the horizontal bar in Wayland points (`base_size = 12.0`).
pub const BAR_HEIGHT: f32 = 30.0;

const MIN_WORKSPACE_SLOTS: i32 = 5;

/// Configurable multi-monitor Wayland layer-shell status bar component.
#[derive(Clone, Debug)]
pub struct StatusBar {
    min_workspaces: i32,
    edge: BarEdge,
    metrics: BarMetrics,
    background: BarBackgroundMode,
    center_beside_right: bool,
    notch_floor: Option<f32>,
}

impl Default for StatusBar {
    fn default() -> Self {
        Self::new()
    }
}

impl StatusBar {
    /// Creates a new top-edge [`StatusBar`] showing at least `1..=5` workspace slots with Omarchy
    /// `base_size = 12` (`30px`) metrics.
    #[must_use]
    pub fn new() -> Self {
        Self {
            min_workspaces: MIN_WORKSPACE_SLOTS,
            edge: BarEdge::Top,
            metrics: BarMetrics::default(),
            background: BarBackgroundMode::Opaque,
            center_beside_right: false,
            notch_floor: None,
        }
    }

    /// Configures the bar screen edge (`Top`, `Bottom`, `Left`, `Right`).
    #[must_use]
    pub const fn with_edge(mut self, edge: BarEdge) -> Self {
        self.edge = edge;
        self
    }

    /// Configures the scaled [`BarMetrics`].
    #[must_use]
    pub const fn with_metrics(mut self, metrics: BarMetrics) -> Self {
        self.metrics = metrics;
        self
    }

    /// Configures the [`BarBackgroundMode`] (`Opaque`, `Glassy`, `Transparent`).
    #[must_use]
    pub const fn with_background(mut self, background: BarBackgroundMode) -> Self {
        self.background = background;
        self
    }

    /// Configures display notch adaptation (`center_beside_right` and optional minimum thickness).
    #[must_use]
    pub const fn with_notch(mut self, center_beside_right: bool, notch_floor: Option<f32>) -> Self {
        self.center_beside_right = center_beside_right;
        self.notch_floor = notch_floor;
        self
    }
}

impl ShellComponent for StatusBar {
    fn spec(&self) -> SurfaceSpec {
        let base_thickness = self.metrics.bar_thickness(self.edge);
        let thickness = self
            .notch_floor
            .map_or(base_thickness, |floor| base_thickness.max(floor));

        let placement = match self.edge.screen_edge() {
            Some(screen_edge) => SurfacePlacement::Bar {
                edge: screen_edge,
                height: thickness,
                floating_margin_x: 12.0,
                floating_margin_y: 8.0,
            },
            None => SurfacePlacement::BarEdge {
                edge: self.edge,
                thickness,
                floating_margin_x: 8.0,
                floating_margin_y: 12.0,
            },
        };

        SurfaceSpec {
            id: STATUS_BAR_ID,
            namespace: "runeshell-bar",
            placement,
            level: OverlayLevel::Status,
            keys: KeyPolicy::None,
            input: OverlayInput::All,
            visible_on_start: true,
            fit_height: false,
        }
    }

    fn wants_clock_ticks(&self) -> bool {
        true
    }

    fn view(&self, ctx: &SurfaceContext, _cx: &mut Cx<SurfaceHost>) -> El {
        let look = &ctx.snapshot.theme.look;
        let floating = ctx.prefs.floating_bar;

        let zones = FiveZoneSlots {
            left: vec![
                launcher_button(ctx, look, self.edge, self.metrics),
                workspace_strip(ctx, look, self.min_workspaces, self.metrics),
            ],
            center_begin: vec![active_window_pill(ctx, look, self.metrics)],
            center: vec![clock_pill(ctx, look, self.metrics)],
            center_end: Vec::new(),
            right: vec![
                native_controls_group(ctx, look, self.edge, self.metrics),
                theme_chip(ctx, look, self.metrics),
                controls_button(ctx, look, self.edge, self.metrics),
            ],
        };

        let bar_fx = ctx.snapshot.theme.effects.for_bar();
        let shadow_bleed = bar_fx.max_bleed_px();
        let bleed_insets = compute_bar_bleed_insets(
            self.edge,
            (ctx.monitor_width(), ctx.monitor_height()),
            floating.then_some(ctx.floating_margins),
            shadow_bleed,
        );

        compose_five_zone_bar(
            FiveZoneBarOptions {
                key: "status-bar-root",
                edge: self.edge,
                metrics: self.metrics,
                background: self.background,
                floating,
                center_beside_right: self.center_beside_right,
                quake_console_active: false,
                notch_floor: self.notch_floor,
                item_gap: 4.0 * self.metrics.font_scale,
                effects: Some(bar_fx),
                shadow_bleed: bleed_insets.inward,
                shadow_bleed_outer: bleed_insets.outer,
                shadow_bleed_side: bleed_insets.side,
                show_border: bar_fx.bar_border,
            },
            zones,
            look,
        )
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
            "toggle-bar" => {
                dispatcher.dispatch(ShellAction::ToggleBarHidden);
                Ok("toggled bar visibility".to_owned())
            }
            "sync-hidden" | "syncHidden" => {
                dispatcher.dispatch(ShellAction::SyncBarHidden);
                Ok("synced bar hidden state".to_owned())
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

fn launcher_button(ctx: &SurfaceContext, look: &Look, edge: BarEdge, metrics: BarMetrics) -> El {
    let kit = &look.kit;
    let launcher = &ctx.snapshot.launcher;
    let icon_color = if launcher.daemon_ready {
        kit.c.text_accent
    } else if launcher.available {
        kit.c.text_strong
    } else {
        kit.c.text_muted
    };

    bar_icon_button(
        BarIconButtonSpec {
            key: "bar-launcher-btn",
            a11y_label: "Toggle Omarchy Start Menu Launcher",
            glyph: BarGlyph::OmarchyIcon("\u{e900}"),
            slot: BarSlotKind::Icon,
            bar_edge: edge,
            active: ctx.is_popout_owner("launcher"),
            icon_color: Some(icon_color),
            accent_color: None,
            metrics,
        },
        look,
        |host: &mut SurfaceHost| {
            host.dispatch(ShellAction::ToggleLauncher {
                route: "root".to_owned(),
            });
        },
    )
}

fn workspace_strip(ctx: &SurfaceContext, look: &Look, min_slots: i32, metrics: BarMetrics) -> El {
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

    let slot_w = 20.0 * metrics.font_scale;
    let bar_h = metrics.size_horizontal;

    let mut strip = row()
        .key("bar-workspaces")
        .role("tablist")
        .label("Hyprland Workspaces")
        .h(bar_h)
        .gap(1.0)
        .items_center();

    for (ws_id, windows) in slots {
        let active = hypr.active_workspace_id == ws_id;
        let occupied = windows > 0;

        let fill = if active {
            kit.alpha(kit.c.bg_accent, 0.20)
        } else {
            kit.alpha(kit.c.bg_base, 0.0)
        };
        let ink = if active {
            kit.c.text_accent
        } else if occupied {
            kit.c.text_strong
        } else {
            kit.alpha(kit.c.text_strong, 0.5)
        };

        let mut pill = el()
            .key(format!("bar-ws-{ws_id}"))
            .role("tab")
            .label(format!("Workspace {ws_id}"))
            .w(slot_w)
            .h(bar_h)
            .center()
            .radius(metrics.corner_radius)
            .fill(fill)
            .hover_fill(kit.alpha(kit.c.text_strong, 0.08))
            .press_fill(kit.alpha(kit.c.text_strong, 0.18))
            .press_scale(0.9)
            .cursor(Cursor::Pointer)
            .on_press(move |host: &mut SurfaceHost| {
                host.dispatch(ShellAction::SwitchWorkspace(ws_id));
            })
            .child(text(ws_id.to_string()).font(kit.ty.small_medium).color(ink));

        if active {
            pill = pill.border_sides(
                [0.0, 0.0, metrics.active_indicator_thickness, 0.0],
                kit.c.bg_accent,
            );
        }

        strip = strip.child(pill);
    }

    strip
}

fn active_window_pill(ctx: &SurfaceContext, look: &Look, metrics: BarMetrics) -> El {
    let kit = &look.kit;
    let hypr = &ctx.snapshot.hyprland;

    let title = match &hypr.active_window {
        Some(win) if !win.title.is_empty() => win.title.as_str(),
        _ => "",
    };
    if title.is_empty() {
        return el().key("bar-active-window");
    }

    row()
        .key("bar-active-window")
        .h(metrics.size_horizontal)
        .max_w(260.0 * metrics.font_scale)
        .px(6.0 * metrics.font_scale)
        .items_center()
        .child(
            text(title)
                .font(kit.ty.small)
                .color(kit.c.text_muted)
                .truncate(),
        )
}

fn clock_pill(ctx: &SurfaceContext, look: &Look, metrics: BarMetrics) -> El {
    let kit = &look.kit;
    let clock = &ctx.snapshot.clock;
    let active = ctx.is_popout_owner("clock");

    let mut pill = row()
        .key("bar-clock")
        .h(metrics.size_horizontal)
        .px(8.0 * metrics.font_scale)
        .gap(6.0 * metrics.font_scale)
        .items_center()
        .radius(metrics.corner_radius)
        .hover_fill(kit.alpha(kit.c.text_strong, 0.08))
        .press_fill(kit.alpha(kit.c.text_strong, 0.18))
        .cursor(Cursor::Pointer)
        .child(
            text(&clock.date_short)
                .font(kit.ty.small)
                .color(kit.c.text_muted),
        )
        .child(
            text(&clock.time_seconds)
                .font(kit.ty.small_medium)
                .color(kit.c.text_strong),
        );

    if active {
        pill = pill.border_sides(
            [0.0, 0.0, metrics.active_indicator_thickness, 0.0],
            kit.c.bg_accent,
        );
    }
    pill
}

fn theme_chip(ctx: &SurfaceContext, look: &Look, metrics: BarMetrics) -> El {
    let kit = &look.kit;
    let theme = &ctx.snapshot.theme;

    row()
        .key("bar-theme-chip")
        .role("button")
        .label("Cycle shell theme")
        .h(metrics.size_horizontal)
        .px(6.0 * metrics.font_scale)
        .gap(5.0 * metrics.font_scale)
        .items_center()
        .radius(metrics.corner_radius)
        .hover_fill(kit.alpha(kit.c.text_strong, 0.08))
        .press_fill(kit.alpha(kit.c.text_strong, 0.18))
        .press_scale(0.95)
        .cursor(Cursor::Pointer)
        .on_press(|host: &mut SurfaceHost| {
            host.dispatch(ShellAction::CycleTheme);
        })
        .child(el().w(6.0).h(6.0).radius(3.0).fill(kit.c.bg_accent))
        .child(text(&theme.name).font(kit.ty.small).color(kit.c.text_muted))
}

fn native_controls_group(
    ctx: &SurfaceContext,
    look: &Look,
    edge: BarEdge,
    metrics: BarMetrics,
) -> El {
    let kit = &look.kit;
    let notif = &ctx.snapshot.notifications;
    let dnd = notif.dnd;
    let dnd_color = if dnd {
        kit.c.danger.fg
    } else if notif.dbus_owned {
        kit.c.text_strong
    } else {
        kit.c.text_muted
    };

    row()
        .key("bar-native-controls-group")
        .h(metrics.size_horizontal)
        .items_center()
        .child(bar_icon_button(
            BarIconButtonSpec {
                key: "bar-audio",
                a11y_label: "Open Sound Controls",
                glyph: BarGlyph::Lucide(IconName::Volume),
                slot: BarSlotKind::Status,
                bar_edge: edge,
                active: false,
                icon_color: Some(kit.c.text_strong),
                accent_color: None,
                metrics,
            },
            look,
            |host: &mut SurfaceHost| {
                host.dispatch(ShellAction::TogglePanel("runeshell.audio".to_owned()));
            },
        ))
        .child(bar_icon_button(
            BarIconButtonSpec {
                key: "bar-bluetooth",
                a11y_label: "Open Bluetooth Controls",
                glyph: BarGlyph::Lucide(IconName::Network),
                slot: BarSlotKind::Status,
                bar_edge: edge,
                active: false,
                icon_color: Some(kit.c.text_strong),
                accent_color: None,
                metrics,
            },
            look,
            |host: &mut SurfaceHost| {
                host.dispatch(ShellAction::TogglePanel("runeshell.bluetooth".to_owned()));
            },
        ))
        .child(bar_icon_button(
            BarIconButtonSpec {
                key: "bar-dnd",
                a11y_label: "Toggle Do Not Disturb",
                glyph: BarGlyph::Lucide(if dnd {
                    IconName::VolumeMute
                } else {
                    IconName::Info
                }),
                slot: BarSlotKind::Status,
                bar_edge: edge,
                active: dnd,
                icon_color: Some(dnd_color),
                accent_color: Some(kit.c.danger.fg),
                metrics,
            },
            look,
            |host: &mut SurfaceHost| {
                host.dispatch(ShellAction::ToggleDnd);
            },
        ))
}

fn controls_button(ctx: &SurfaceContext, look: &Look, edge: BarEdge, metrics: BarMetrics) -> El {
    let open = ctx.is_surface_visible(QUICK_PANEL_ID) || ctx.is_popout_owner(QUICK_PANEL_ID);

    bar_icon_button(
        BarIconButtonSpec {
            key: "bar-controls-btn",
            a11y_label: "Open Quick Panel",
            glyph: BarGlyph::Lucide(IconName::Sliders),
            slot: BarSlotKind::Icon,
            bar_edge: edge,
            active: open,
            icon_color: None,
            accent_color: None,
            metrics,
        },
        look,
        |host: &mut SurfaceHost| {
            host.dispatch(ShellAction::ToggleSurface(QUICK_PANEL_ID.to_owned()));
        },
    )
}
