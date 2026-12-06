//! Luau extension-driven 5-zone status bar component (`WI-03` + `WI-06`).
//!
//! [`LuauStatusBar`] implements [`ShellComponent`] backed by a shared [`ExtensionManager`] and
//! [`LuauActionSink`], reading `ShellConfig::bar.layout` (`left`, `center_begin`, `center`,
//! `center_end`, `right`, `tray`), `ShellStyleConfig` (`[font] base-size`), and [`DisplayCutouts`],
//! lowering cached Luau [`ViewNode`] IR trees via [`render_view_node`], and composing all five
//! zones via [`compose_five_zone_bar`].

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use rune::{Cx, El, KeyPolicy, OverlayInput, OverlayLevel, col, row};
use runeshell_core::{
    BarEdge, DisplayCutouts, LogicalRect, ShellAction, ShellComponent, ShellDispatcher,
    SurfaceContext, SurfaceHost, SurfacePlacement, SurfaceSpec,
};
use runeshell_luau::{ExtensionManager, MonitorCtx, ViewNode};
use runeshell_services::{BarBackground, BarPosition, BarZone, WidgetEntry};

use crate::bar_chrome::{
    BarBackgroundMode, BarMetrics, FiveZoneBarOptions, FiveZoneSlots, compose_five_zone_bar,
};
use crate::luau_renderer::{LuauActionSink, RenderViewCtx, WheelAccumulator, render_view_node};

/// Stable surface & IPC ID for the Luau-driven status bar.
pub const LUAU_STATUS_BAR_ID: &str = "status-bar";
/// Extension ID of the system tray container that hosts embedded `bar.layout.tray` widgets.
pub const TRAY_EXTENSION_ID: &str = "omarchy.tray";
/// Key recognized inside `omarchy.tray`'s `ViewNode` tree for splicing `bar.layout.tray` widgets.
pub const TRAY_DRAWER_SLOT_KEY: &str = "tray-drawer-slot";

/// Rendered per-zone `(extension_id, ViewNode)` snapshots returned by [`LuauStatusBar::collect_zone_nodes`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RenderedBarZones {
    pub left: Vec<(String, ViewNode)>,
    pub center_begin: Vec<(String, ViewNode)>,
    pub center: Vec<(String, ViewNode)>,
    pub center_end: Vec<(String, ViewNode)>,
    pub right: Vec<(String, ViewNode)>,
    pub tray: Vec<(String, ViewNode)>,
    pub edge: BarEdge,
    pub metrics: BarMetrics,
    pub background: BarBackgroundMode,
    pub center_beside_right: bool,
    pub notch_floor: Option<f32>,
    pub quake_console_active: bool,
}

/// Extension-driven 5-zone Wayland layer-shell status bar implementing [`ShellComponent`].
pub struct LuauStatusBar {
    extensions: Arc<Mutex<ExtensionManager>>,
    sink: Arc<dyn LuauActionSink>,
    cutouts: DisplayCutouts,
    initial_edge: BarEdge,
    initial_metrics: BarMetrics,
    layout_rects: Arc<Mutex<HashMap<String, LogicalRect>>>,
    wheel_accum: Arc<Mutex<HashMap<String, WheelAccumulator>>>,
}

impl LuauStatusBar {
    /// Creates a new [`LuauStatusBar`] backed by `extensions` and `sink`, loading platform
    /// [`DisplayCutouts`] from disk if present.
    #[must_use]
    pub fn new(extensions: Arc<Mutex<ExtensionManager>>, sink: Arc<dyn LuauActionSink>) -> Self {
        Self {
            extensions,
            sink,
            cutouts: DisplayCutouts::load_default(),
            initial_edge: BarEdge::Top,
            initial_metrics: BarMetrics::default(),
            layout_rects: Arc::new(Mutex::new(HashMap::new())),
            wheel_accum: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Overrides the [`DisplayCutouts`] table (useful for deterministic headless testing).
    #[must_use]
    pub fn with_cutouts(mut self, cutouts: DisplayCutouts) -> Self {
        self.cutouts = cutouts;
        self
    }

    /// Overrides the initial [`BarEdge`] reported by [`ShellComponent::spec`].
    #[must_use]
    pub const fn with_edge(mut self, edge: BarEdge) -> Self {
        self.initial_edge = edge;
        self
    }

    /// Overrides the initial [`BarMetrics`] reported by [`ShellComponent::spec`].
    #[must_use]
    pub const fn with_metrics(mut self, metrics: BarMetrics) -> Self {
        self.initial_metrics = metrics;
        self
    }

    /// Returns a shared handle to the layout rectangle store captured by `El::on_layout`.
    #[must_use]
    pub fn layout_rects(&self) -> Arc<Mutex<HashMap<String, LogicalRect>>> {
        Arc::clone(&self.layout_rects)
    }

    /// Builds a [`MonitorCtx`] for a specific extension `ext_id` from the current [`SurfaceContext`].
    #[must_use]
    pub fn build_monitor_ctx(
        &self,
        ctx: &SurfaceContext,
        ext_id: &str,
        edge: BarEdge,
        metrics: BarMetrics,
        effective_thickness: f32,
    ) -> MonitorCtx {
        let monitor_name = ctx
            .monitor_name
            .clone()
            .unwrap_or_else(|| "primary".to_owned());
        let scale = ctx
            .snapshot
            .hyprland
            .monitors
            .iter()
            .find(|m| m.name == monitor_name)
            .map_or(1.0, |m| {
                if m.scale.is_finite() && m.scale > 0.0 {
                    f64::from(m.scale)
                } else {
                    1.0
                }
            });

        MonitorCtx {
            monitor_name,
            width: ctx.monitor_width().round().max(1.0) as u32,
            height: ctx.monitor_height().round().max(1.0) as u32,
            scale,
            bar_position: bar_edge_name(edge).to_owned(),
            bar_thickness: effective_thickness,
            font_scale: metrics.font_scale,
            vertical: edge.is_vertical(),
            panel_open: ctx.is_popout_owner(ext_id),
            fullscreen: ctx.under_fullscreen,
            reduce_motion: !ctx.snapshot.geometry.animations_enabled,
        }
    }

    /// Evaluates every configured widget across all 5 bar zones and the `tray` drawer via
    /// [`ExtensionManager::render_bar`] (respecting `disabled_plugins`, cached `ViewNode` IR,
    /// `nil` widget hiding, and error-badge isolation).
    #[must_use]
    pub fn collect_zone_nodes(&self, ctx: &SurfaceContext) -> RenderedBarZones {
        let config = &ctx.snapshot.config;
        let style = &ctx.snapshot.style;
        let edge = bar_position_to_edge(config.bar.position);
        let background = bar_background_to_mode(config.bar.background);
        let metrics = BarMetrics::from_base_size(style.font.base_size)
            .with_corner_radius(ctx.snapshot.geometry.corner_radius);
        let base_thickness = metrics.bar_thickness(edge);
        let connector = ctx.monitor_name.as_deref().unwrap_or("primary");
        let notch_floor = self
            .cutouts
            .get(connector)
            .filter(|spec| spec.edge == edge)
            .map(|spec| spec.effective_floor())
            .filter(|floor| *floor > 0.0);
        let effective_thickness = self
            .cutouts
            .effective_bar_size(connector, edge, base_thickness);
        let center_beside_right = self
            .cutouts
            .center_beside_right(connector, edge, base_thickness);
        let quake_console_active = ctx
            .snapshot
            .hyprland
            .active_special_workspaces
            .get(connector)
            .is_some_and(|name| name == "special:qconsole" || name == "qconsole");

        let mut mgr = self
            .extensions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let mut render_zone = |zone: BarZone| -> Vec<(String, ViewNode)> {
            let entries: &[WidgetEntry] = config.bar.layout.zone(zone);
            let mut out = Vec::new();
            for entry in entries {
                if config.is_plugin_disabled(&entry.id) {
                    continue;
                }
                let mon_ctx =
                    self.build_monitor_ctx(ctx, &entry.id, edge, metrics, effective_thickness);
                if let Some(node) = mgr.render_bar(&entry.id, &mon_ctx) {
                    out.push((entry.id.clone(), node));
                }
            }
            out
        };

        RenderedBarZones {
            left: render_zone(BarZone::Left),
            center_begin: render_zone(BarZone::CenterBegin),
            center: render_zone(BarZone::Center),
            center_end: render_zone(BarZone::CenterEnd),
            right: render_zone(BarZone::Right),
            tray: render_zone(BarZone::Tray),
            edge,
            metrics,
            background,
            center_beside_right,
            notch_floor,
            quake_console_active,
        }
    }

    /// Lowers all 5 bar zones (and splices `bar.layout.tray` widgets into `omarchy.tray`'s drawer
    /// slot) into a composed Rune [`El`].
    #[must_use]
    pub fn compose_bar_el(&self, ctx: &SurfaceContext) -> El {
        let look = &ctx.snapshot.theme.look;
        let rendered = self.collect_zone_nodes(ctx);
        let tray_nodes = rendered.tray;

        let mut render_ctx = RenderViewCtx::from_surface_context(
            ctx,
            rendered.edge,
            rendered.metrics,
            Arc::clone(&self.layout_rects),
            Arc::clone(&self.wheel_accum),
        );
        if !tray_nodes.is_empty() {
            render_ctx
                .slot_nodes
                .insert(TRAY_DRAWER_SLOT_KEY.to_owned(), tray_nodes.clone());
            render_ctx
                .slot_nodes
                .insert("tray_drawer_slot".to_owned(), tray_nodes.clone());
        }

        let lower_zone = |items: Vec<(String, ViewNode)>| -> Vec<El> {
            items
                .into_iter()
                .map(|(ext_id, node)| {
                    let has_explicit_slot = ext_id == TRAY_EXTENSION_ID
                        && node_contains_key(&node, TRAY_DRAWER_SLOT_KEY);
                    let primary = render_view_node(&node, &ext_id, &render_ctx, look, &self.sink);

                    if ext_id == TRAY_EXTENSION_ID && !tray_nodes.is_empty() && !has_explicit_slot {
                        let mut drawer_children: Vec<El> = tray_nodes
                            .iter()
                            .map(|(tray_ext_id, tray_node)| {
                                render_view_node(
                                    tray_node,
                                    tray_ext_id,
                                    &render_ctx,
                                    look,
                                    &self.sink,
                                )
                            })
                            .collect();
                        drawer_children.push(primary);
                        if rendered.edge.is_horizontal() {
                            row()
                                .key("omarchy.tray:drawer-composite")
                                .h_full()
                                .gap(2.0 * rendered.metrics.font_scale)
                                .items_center()
                                .children(drawer_children)
                        } else {
                            col()
                                .key("omarchy.tray:drawer-composite")
                                .w_full()
                                .gap(2.0 * rendered.metrics.font_scale)
                                .items_center()
                                .children(drawer_children)
                        }
                    } else {
                        primary
                    }
                })
                .collect()
        };

        let zones = FiveZoneSlots {
            left: lower_zone(rendered.left),
            center_begin: lower_zone(rendered.center_begin),
            center: lower_zone(rendered.center),
            center_end: lower_zone(rendered.center_end),
            right: lower_zone(rendered.right),
        };

        compose_five_zone_bar(
            FiveZoneBarOptions {
                key: "luau-status-bar-root",
                edge: rendered.edge,
                metrics: rendered.metrics,
                background: rendered.background,
                floating: ctx.prefs.floating_bar,
                center_beside_right: rendered.center_beside_right,
                quake_console_active: rendered.quake_console_active,
                notch_floor: rendered.notch_floor,
                item_gap: 2.0 * rendered.metrics.font_scale,
            },
            zones,
            look,
        )
    }
}

impl ShellComponent for LuauStatusBar {
    fn spec(&self) -> SurfaceSpec {
        let thickness = self.initial_metrics.bar_thickness(self.initial_edge);
        let placement = match self.initial_edge.screen_edge() {
            Some(screen_edge) => SurfacePlacement::Bar {
                edge: screen_edge,
                height: thickness,
                floating_margin_x: 12.0,
                floating_margin_y: 8.0,
            },
            None => SurfacePlacement::BarEdge {
                edge: self.initial_edge,
                thickness,
                floating_margin_x: 8.0,
                floating_margin_y: 12.0,
            },
        };

        SurfaceSpec {
            id: LUAU_STATUS_BAR_ID,
            namespace: "runeshell-bar",
            placement,
            level: OverlayLevel::Status,
            keys: KeyPolicy::None,
            input: OverlayInput::All,
            visible_on_start: true,
            fit_height: false,
        }
    }

    fn view(&self, ctx: &SurfaceContext, _cx: &mut Cx<SurfaceHost>) -> El {
        self.compose_bar_el(ctx)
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
            "reload-extensions" => {
                let errs = self
                    .extensions
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .reload_all();
                if errs.is_empty() {
                    Ok("reloaded all Luau extensions".to_owned())
                } else {
                    Err(format!("reloaded with {} error(s)", errs.len()))
                }
            }
            "reload-extension" => {
                let Some(ext_id) = args.first() else {
                    return Err("reload-extension requires an extension id".to_owned());
                };
                self.extensions
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .reload_extension(ext_id)
                    .map(|()| format!("reloaded extension `{ext_id}`"))
                    .map_err(|err| err.to_string())
            }
            other => Err(format!("status-bar does not support action `{other}`")),
        }
    }
}

/// Converts a `ShellConfig` [`BarPosition`] into a `runeshell-core` [`BarEdge`].
#[must_use]
pub const fn bar_position_to_edge(pos: BarPosition) -> BarEdge {
    match pos {
        BarPosition::Top => BarEdge::Top,
        BarPosition::Bottom => BarEdge::Bottom,
        BarPosition::Left => BarEdge::Left,
        BarPosition::Right => BarEdge::Right,
    }
}

/// Converts a `ShellConfig` [`BarBackground`] into a [`BarBackgroundMode`].
#[must_use]
pub const fn bar_background_to_mode(bg: BarBackground) -> BarBackgroundMode {
    match bg {
        BarBackground::Opaque => BarBackgroundMode::Opaque,
        BarBackground::Glassy => BarBackgroundMode::Glassy,
        BarBackground::None => BarBackgroundMode::Transparent,
    }
}

const fn bar_edge_name(edge: BarEdge) -> &'static str {
    match edge {
        BarEdge::Top => "top",
        BarEdge::Bottom => "bottom",
        BarEdge::Left => "left",
        BarEdge::Right => "right",
    }
}

fn node_contains_key(node: &ViewNode, target: &str) -> bool {
    let matches_self = match node {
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
        | ViewNode::Canvas { props, .. } => {
            props.events.key.as_deref() == Some(target)
                || props.events.key.as_deref() == Some("tray_drawer_slot")
        }
    };
    if matches_self {
        return true;
    }

    match node {
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. }
        | ViewNode::Box { children, .. } => children.iter().any(|c| node_contains_key(c, target)),
        ViewNode::PanelHero { trailing, .. } | ViewNode::SectionHeader { trailing, .. } => trailing
            .as_deref()
            .is_some_and(|t| node_contains_key(t, target)),
        _ => false,
    }
}
