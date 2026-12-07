//! Luau extension-driven 5-zone status bar component (`WI-03` + `WI-06`).
//!
//! [`LuauStatusBar`] implements [`ShellComponent`] backed by a shared [`ExtensionManager`] and
//! [`LuauActionSink`], reading `ShellConfig::bar.layout` (`left`, `center_begin`, `center`,
//! `center_end`, `right`, `tray`), `ShellStyleConfig` (`[font] base-size`), and [`DisplayCutouts`],
//! lowering cached Luau [`ViewNode`] IR trees via [`render_view_node`], and composing all five
//! zones via [`compose_five_zone_bar`].

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use rune::{Cx, El, ImageCache, KeyPolicy, OverlayInput, OverlayLevel, col, row};
use runeshell_core::{
    BarAnchorRegistry, BarEdge, BarSection, BarWidgetAnchor, DisplayCutouts, LogicalRect,
    ShellAction, ShellComponent, ShellDispatcher, SurfaceContext, SurfaceHost, SurfacePlacement,
    SurfaceSpec, bar_zone_to_section, compute_bar_bleed_insets, is_plugin_disabled_aliased,
    resolve_canonical_extension_id, translate_bar_rect_to_monitor_with_bleed,
};
use runeshell_luau::{ExtensionManager, MonitorCtx, NodeProps, ViewNode};
use runeshell_services::{
    BarBackground, BarPosition, BarZone, ShellConfig, SliceRevisions, WidgetEntry,
};

use crate::bar_chrome::{
    BarBackgroundMode, BarMetrics, FiveZoneBarOptions, FiveZoneSlots, compose_five_zone_bar,
};
use crate::luau_renderer::{
    LuauActionSink, RenderViewCtx, WheelAccumulator, default_image_cache, measure_marquee_metrics,
    render_view_node,
};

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
    /// Extension IDs declaring `ExtensionKind::Panel` (used to mark panel-capable bar hit targets).
    pub panel_owners: BTreeSet<String>,
}

/// Callback invoked after rendering a bar or panel surface with `(monitor_global_id, entries)` so
/// live hover tooltips refresh in place without requiring a pointer leave/re-enter.
pub type TooltipSyncCallback = Arc<dyn Fn(Option<u32>, &[(String, String)]) + Send + Sync>;

#[derive(Debug, Clone, PartialEq)]
struct BarZonesCacheKey {
    ext_revision: u64,
    slices: SliceRevisions,
    config: ShellConfig,
    font_base_size_bits: u32,
    corner_radius_bits: u32,
    animations_enabled: bool,
    is_light: bool,
    floating_bar: bool,
    bar_hidden: bool,
    under_fullscreen: bool,
    monitor_size_bits: (u32, u32),
    monitor_name: Option<String>,
    active_popout_owner: Option<String>,
    visible_surfaces: BTreeSet<String>,
    active_special_workspaces: BTreeMap<String, String>,
}

impl BarZonesCacheKey {
    fn from_ctx(ctx: &SurfaceContext, ext_revision: u64) -> Self {
        Self {
            ext_revision,
            slices: ctx.snapshot.slices,
            config: ctx.snapshot.config.clone(),
            font_base_size_bits: ctx.snapshot.style.font.base_size.to_bits(),
            corner_radius_bits: ctx.snapshot.geometry.corner_radius.to_bits(),
            animations_enabled: ctx.snapshot.geometry.animations_enabled,
            is_light: ctx.snapshot.theme.is_light,
            floating_bar: ctx.prefs.floating_bar,
            bar_hidden: ctx.bar_hidden,
            under_fullscreen: ctx.under_fullscreen,
            monitor_size_bits: (ctx.monitor_size.0.to_bits(), ctx.monitor_size.1.to_bits()),
            monitor_name: ctx.monitor_name.clone(),
            active_popout_owner: ctx.active_popout_owner.clone(),
            visible_surfaces: ctx.visible_surfaces.clone(),
            active_special_workspaces: ctx.snapshot.hyprland.active_special_workspaces.clone(),
        }
    }
}

/// Extension-driven 5-zone Wayland layer-shell status bar implementing [`ShellComponent`].
pub struct LuauStatusBar {
    extensions: Arc<Mutex<ExtensionManager>>,
    sink: Arc<dyn LuauActionSink>,
    cutouts: DisplayCutouts,
    initial_edge: BarEdge,
    initial_metrics: BarMetrics,
    bar_anchors: Arc<BarAnchorRegistry>,
    layout_rects: Arc<Mutex<HashMap<String, LogicalRect>>>,
    wheel_accum: Arc<Mutex<HashMap<String, WheelAccumulator>>>,
    image_cache: Arc<ImageCache>,
    tooltip_sync: Option<TooltipSyncCallback>,
    has_active_animation: AtomicBool,
    cached_zones: Mutex<Option<(BarZonesCacheKey, Arc<RenderedBarZones>)>>,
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
            bar_anchors: Arc::new(BarAnchorRegistry::new()),
            layout_rects: Arc::new(Mutex::new(HashMap::new())),
            wheel_accum: Arc::new(Mutex::new(HashMap::new())),
            image_cache: default_image_cache(),
            tooltip_sync: None,
            has_active_animation: AtomicBool::new(false),
            cached_zones: Mutex::new(None),
        }
    }

    /// Attaches a live tooltip synchronization callback invoked after each bar render with
    /// `(owner_id, tooltip_text)` entries for all rendered nodes carrying a tooltip.
    #[must_use]
    pub fn with_tooltip_sync(
        mut self,
        hook: impl Fn(&[(String, String)]) + Send + Sync + 'static,
    ) -> Self {
        self.tooltip_sync = Some(Arc::new(move |_, updates| hook(updates)));
        self
    }

    /// Attaches a monitor-aware live tooltip synchronization callback receiving this bar's
    /// `monitor_global_id` alongside rendered `(owner_id, tooltip_text)` entries.
    #[must_use]
    pub fn with_monitor_tooltip_sync(
        mut self,
        hook: impl Fn(Option<u32>, &[(String, String)]) + Send + Sync + 'static,
    ) -> Self {
        self.tooltip_sync = Some(Arc::new(hook));
        self
    }

    /// Replaces the persistent [`ImageCache`] used to decode local tray icons and images.
    #[must_use]
    pub fn with_image_cache(mut self, image_cache: Arc<ImageCache>) -> Self {
        self.image_cache = image_cache;
        self
    }

    /// Returns a shared handle to the persistent [`ImageCache`] owned by this bar.
    #[must_use]
    pub fn image_cache(&self) -> Arc<ImageCache> {
        Arc::clone(&self.image_cache)
    }

    /// Attaches a shared [`BarAnchorRegistry`] so rendered widget bounding boxes are published
    /// into [`runeshell_core::ShellController`] for popout alignment.
    #[must_use]
    pub fn with_bar_anchors(mut self, bar_anchors: Arc<BarAnchorRegistry>) -> Self {
        self.bar_anchors = bar_anchors;
        self
    }

    /// Returns the shared [`BarAnchorRegistry`] updated by this bar's `El::on_layout` hooks.
    #[must_use]
    pub fn bar_anchors(&self) -> Arc<BarAnchorRegistry> {
        Arc::clone(&self.bar_anchors)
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

        let panel_owners: BTreeSet<String> = mgr.panel_owner_ids();

        let mut render_zone = |zone: BarZone| -> Vec<(String, ViewNode)> {
            let entries: &[WidgetEntry] = config.bar.layout.zone(zone);
            let mut out = Vec::new();
            for entry in entries {
                if is_plugin_disabled_aliased(config, &entry.id) {
                    continue;
                }
                let effective_id = resolve_bar_extension_id(&mgr, &entry.id);
                if effective_id != entry.id && is_plugin_disabled_aliased(config, &effective_id) {
                    continue;
                }
                let mon_ctx =
                    self.build_monitor_ctx(ctx, &effective_id, edge, metrics, effective_thickness);
                if let Some(node) = mgr.render_bar(&effective_id, &mon_ctx) {
                    out.push((effective_id, node));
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
            panel_owners,
        }
    }

    /// Returns cached [`RenderedBarZones`] when only animation time (`elapsed_secs`) advanced,
    /// avoiding redundant Luau `render_bar` calls, `ViewNode` clones, and tooltip syncs at 60 FPS.
    fn collect_or_reuse_zone_nodes(&self, ctx: &SurfaceContext) -> (Arc<RenderedBarZones>, bool) {
        let ext_revision = self
            .extensions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .state_revision();
        let key = BarZonesCacheKey::from_ctx(ctx, ext_revision);
        {
            let guard = self
                .cached_zones
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some((cached_key, cached_zones)) = guard.as_ref()
                && *cached_key == key
            {
                return (Arc::clone(cached_zones), true);
            }
        }
        let fresh = Arc::new(self.collect_zone_nodes(ctx));
        let fresh_rev = self
            .extensions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .state_revision();
        let final_key = BarZonesCacheKey::from_ctx(ctx, fresh_rev);
        *self
            .cached_zones
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some((final_key, Arc::clone(&fresh)));
        (fresh, false)
    }

    /// Lowers all 5 bar zones (and splices `bar.layout.tray` widgets into `omarchy.tray`'s drawer
    /// slot) into a composed Rune [`El`].
    #[must_use]
    pub fn compose_bar_el(&self, ctx: &SurfaceContext) -> El {
        let look = &ctx.snapshot.theme.look;
        let (rendered, reused_zones) = self.collect_or_reuse_zone_nodes(ctx);
        let tray_nodes = &rendered.tray;

        let mut render_ctx = RenderViewCtx::from_surface_context_with_cache(
            ctx,
            rendered.edge,
            rendered.metrics,
            Arc::clone(&self.layout_rects),
            Arc::clone(&self.wheel_accum),
            Arc::clone(&self.image_cache),
        );
        render_ctx.elapsed_secs = ctx.elapsed_secs;
        if !tray_nodes.is_empty() {
            render_ctx
                .slot_nodes
                .insert(TRAY_DRAWER_SLOT_KEY.to_owned(), tray_nodes.clone());
            render_ctx
                .slot_nodes
                .insert("tray_drawer_slot".to_owned(), tray_nodes.clone());
        }

        let allow_animation =
            ctx.snapshot.geometry.animations_enabled && !ctx.bar_hidden && !ctx.under_fullscreen;
        let mut has_active_animation = false;

        let base_thickness = rendered.metrics.bar_thickness(rendered.edge);
        let effective_thickness = rendered
            .notch_floor
            .map_or(base_thickness, |floor| base_thickness.max(floor));
        let capture = BarAnchorCaptureCtx {
            edge: rendered.edge,
            effective_thickness,
            bar_anchors: Arc::clone(&self.bar_anchors),
            layout_rects: Arc::clone(&self.layout_rects),
        };
        let panel_owners = &rendered.panel_owners;
        let mut tooltip_updates: Option<Vec<(String, String)>> =
            (!reused_zones && self.tooltip_sync.is_some()).then(Vec::new);

        let mut lower_zone = |zone: BarZone, items: &[(String, ViewNode)]| -> Vec<El> {
            let section = bar_zone_to_section(zone);
            items
                .iter()
                .enumerate()
                .map(|(order, (ext_id, node))| {
                    let has_explicit_slot = ext_id == TRAY_EXTENSION_ID
                        && node_contains_key(node, TRAY_DRAWER_SLOT_KEY);
                    if allow_animation && !has_active_animation {
                        has_active_animation =
                            view_node_needs_animation(node, &render_ctx, look, true);
                    }
                    if let Some(updates) = tooltip_updates.as_mut() {
                        collect_view_node_tooltips(node, ext_id, &render_ctx.slot_nodes, updates);
                    }
                    let primary = render_view_node(node, ext_id, &render_ctx, look, &self.sink);

                    let widget_el = if ext_id == TRAY_EXTENSION_ID
                        && !tray_nodes.is_empty()
                        && !has_explicit_slot
                    {
                        let mut drawer_children: Vec<El> = tray_nodes
                            .iter()
                            .enumerate()
                            .map(|(tray_order, (tray_ext_id, tray_node))| {
                                if allow_animation && !has_active_animation {
                                    has_active_animation = view_node_needs_animation(
                                        tray_node,
                                        &render_ctx,
                                        look,
                                        false,
                                    );
                                }
                                if let Some(updates) = tooltip_updates.as_mut() {
                                    collect_view_node_tooltips(
                                        tray_node,
                                        tray_ext_id,
                                        &render_ctx.slot_nodes,
                                        updates,
                                    );
                                }
                                let tray_el = render_view_node(
                                    tray_node,
                                    tray_ext_id,
                                    &render_ctx,
                                    look,
                                    &self.sink,
                                );
                                wrap_bar_widget_anchor(
                                    tray_el,
                                    tray_ext_id,
                                    BarSection::Right,
                                    1000 + tray_order,
                                    panel_owners.contains(tray_ext_id),
                                    &capture,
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
                    };

                    wrap_bar_widget_anchor(
                        widget_el,
                        ext_id,
                        section,
                        order,
                        panel_owners.contains(ext_id),
                        &capture,
                    )
                })
                .collect()
        };

        let zones = FiveZoneSlots {
            left: lower_zone(BarZone::Left, &rendered.left),
            center_begin: lower_zone(BarZone::CenterBegin, &rendered.center_begin),
            center: lower_zone(BarZone::Center, &rendered.center),
            center_end: lower_zone(BarZone::CenterEnd, &rendered.center_end),
            right: lower_zone(BarZone::Right, &rendered.right),
        };
        self.has_active_animation
            .store(has_active_animation, Ordering::Relaxed);

        if let (Some(sync), Some(updates)) = (&self.tooltip_sync, tooltip_updates.as_deref())
            && !updates.is_empty()
        {
            sync(ctx.monitor_global_id, updates);
        }

        let bar_fx = ctx.snapshot.theme.effects.for_bar();
        let shadow_bleed = bar_fx.max_bleed_px();
        let floating_margins = ctx.prefs.floating_bar.then_some(ctx.floating_margins);
        let bleed_insets = compute_bar_bleed_insets(
            rendered.edge,
            (ctx.monitor_width(), ctx.monitor_height()),
            floating_margins,
            shadow_bleed,
        );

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

    fn needs_animation(&self, ctx: &SurfaceContext) -> bool {
        self.has_active_animation.load(Ordering::Relaxed)
            && ctx.snapshot.geometry.animations_enabled
            && !ctx.bar_hidden
            && !ctx.under_fullscreen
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

#[derive(Clone)]
struct BarAnchorCaptureCtx {
    edge: BarEdge,
    effective_thickness: f32,
    bar_anchors: Arc<BarAnchorRegistry>,
    layout_rects: Arc<Mutex<HashMap<String, LogicalRect>>>,
}

fn wrap_bar_widget_anchor(
    child: El,
    ext_id: &str,
    section: BarSection,
    order: usize,
    has_panel: bool,
    capture: &BarAnchorCaptureCtx,
) -> El {
    let owner_id = ext_id.to_owned();
    let anchors = Arc::clone(&capture.bar_anchors);
    let rects = Arc::clone(&capture.layout_rects);
    let edge = capture.edge;
    let thickness = capture.effective_thickness;

    let wrapper = if edge.is_horizontal() {
        row()
            .key(format!("bar-anchor:{ext_id}:{order}"))
            .h_full()
            .items_center()
            .child(child)
    } else {
        col()
            .key(format!("bar-anchor:{ext_id}:{order}"))
            .w_full()
            .items_center()
            .child(child)
    };

    wrapper.on_layout(move |host: &mut SurfaceHost, rect: [f32; 4]| {
        let local = LogicalRect::from_array(rect);
        let monitor_size = (host.ctx.monitor_width(), host.ctx.monitor_height());
        let floating_margins = host
            .ctx
            .prefs
            .floating_bar
            .then_some(host.ctx.floating_margins);
        let shadow_bleed = host.ctx.snapshot.theme.effects.for_bar().max_bleed_px();
        let monitor_rect = translate_bar_rect_to_monitor_with_bleed(
            local,
            edge,
            thickness,
            floating_margins,
            monitor_size,
            shadow_bleed,
        );
        let monitor_name = host
            .ctx
            .monitor_name
            .clone()
            .unwrap_or_else(|| "primary".to_owned());
        rects
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(owner_id.clone(), monitor_rect);
        anchors.record(BarWidgetAnchor {
            owner_id: owner_id.clone(),
            monitor_name,
            monitor_global_id: host.ctx.monitor_global_id,
            section,
            order,
            rect: monitor_rect,
            has_panel,
        });
    })
}

const fn bar_edge_name(edge: BarEdge) -> &'static str {
    match edge {
        BarEdge::Top => "top",
        BarEdge::Bottom => "bottom",
        BarEdge::Left => "left",
        BarEdge::Right => "right",
    }
}

fn view_node_needs_animation(
    node: &ViewNode,
    ctx: &RenderViewCtx,
    look: &strata_kit::look::Look,
    allow_slots: bool,
) -> bool {
    match node {
        ViewNode::Marquee {
            props,
            text: content,
            max_width,
            paused,
            ..
        } => {
            if *paused || ctx.reduce_motion {
                return false;
            }
            let (_, max_w, text_w) = measure_marquee_metrics(props, content, *max_width, ctx, look);
            text_w > max_w
        }
        ViewNode::Progress { pulsing, .. } => *pulsing && !ctx.reduce_motion,
        ViewNode::Row { props, children }
        | ViewNode::Col { props, children }
        | ViewNode::Stack { props, children }
        | ViewNode::Scroll {
            props, children, ..
        }
        | ViewNode::Grid {
            props, children, ..
        }
        | ViewNode::Box { props, children } => {
            if children
                .iter()
                .any(|child| view_node_needs_animation(child, ctx, look, allow_slots))
            {
                return true;
            }
            if allow_slots
                && let Some(entries) = props
                    .events
                    .key
                    .as_deref()
                    .and_then(|k| ctx.slot_nodes.get(k))
            {
                return entries
                    .iter()
                    .any(|(_, child)| view_node_needs_animation(child, ctx, look, false));
            }
            false
        }
        ViewNode::PanelHero { trailing, .. } | ViewNode::SectionHeader { trailing, .. } => trailing
            .as_deref()
            .is_some_and(|t| view_node_needs_animation(t, ctx, look, allow_slots)),
        ViewNode::Spacer { .. }
        | ViewNode::BarIconButton { .. }
        | ViewNode::Text { .. }
        | ViewNode::Icon { .. }
        | ViewNode::Image { .. }
        | ViewNode::Dot { .. }
        | ViewNode::Button { .. }
        | ViewNode::Toggle { .. }
        | ViewNode::Slider { .. }
        | ViewNode::Dropdown { .. }
        | ViewNode::Segmented { .. }
        | ViewNode::TextField { .. }
        | ViewNode::NumberField { .. }
        | ViewNode::Separator { .. }
        | ViewNode::MenuRow { .. }
        | ViewNode::Canvas { .. } => false,
    }
}

fn node_contains_key(node: &ViewNode, target: &str) -> bool {
    match node {
        ViewNode::Row { props, children }
        | ViewNode::Col { props, children }
        | ViewNode::Stack { props, children }
        | ViewNode::Scroll {
            props, children, ..
        }
        | ViewNode::Grid {
            props, children, ..
        }
        | ViewNode::Box { props, children } => {
            let matches_self = props.events.key.as_deref() == Some(target)
                || props.events.key.as_deref() == Some("tray_drawer_slot");
            matches_self || children.iter().any(|c| node_contains_key(c, target))
        }
        ViewNode::PanelHero { trailing, .. } | ViewNode::SectionHeader { trailing, .. } => trailing
            .as_deref()
            .is_some_and(|t| node_contains_key(t, target)),
        _ => false,
    }
}

/// Walks a rendered Luau [`ViewNode`] tree and collects `(owner_id, tooltip_text)` entries for
/// every node carrying `events.tooltip.is_some()`.
///
/// Key construction matches [`crate::luau_renderer::render_view_node`] 1:1 (including explicit
/// `"{ext_id}:{key}"`, auto-generated `"{ext_id}:n{path}"`, named slot injection
/// `"{path}.slot.{idx}"`, and `PanelHero`/`SectionHeader` `"{path}.trailing"`).
pub fn collect_view_node_tooltips(
    node: &ViewNode,
    ext_id: &str,
    slot_nodes: &HashMap<String, Vec<(String, ViewNode)>>,
    out: &mut Vec<(String, String)>,
) {
    collect_tooltips_at(node, ext_id, "0", slot_nodes, out);
}

fn collect_tooltips_at(
    node: &ViewNode,
    ext_id: &str,
    path: &str,
    slot_nodes: &HashMap<String, Vec<(String, ViewNode)>>,
    out: &mut Vec<(String, String)>,
) {
    let props = view_node_props(node);
    if let Some(tooltip) = &props.events.tooltip {
        let owner_id = tooltip_node_key(ext_id, path, props.events.key.as_deref());
        out.push((owner_id, tooltip.clone()));
    }

    match node {
        ViewNode::Row { props, children }
        | ViewNode::Col { props, children }
        | ViewNode::Stack { props, children }
        | ViewNode::Scroll {
            props, children, ..
        }
        | ViewNode::Grid {
            props, children, ..
        }
        | ViewNode::Box { props, children } => {
            for (idx, child) in children.iter().enumerate() {
                collect_tooltips_at(child, ext_id, &format!("{path}.{idx}"), slot_nodes, out);
            }
            if let Some(entries) = props.events.key.as_deref().and_then(|k| slot_nodes.get(k)) {
                let empty_slots = HashMap::new();
                for (idx, (child_ext_id, child_node)) in entries.iter().enumerate() {
                    collect_tooltips_at(
                        child_node,
                        child_ext_id,
                        &format!("{path}.slot.{idx}"),
                        &empty_slots,
                        out,
                    );
                }
            }
        }
        ViewNode::PanelHero { trailing, .. } | ViewNode::SectionHeader { trailing, .. } => {
            if let Some(t) = trailing.as_deref() {
                collect_tooltips_at(t, ext_id, &format!("{path}.trailing"), slot_nodes, out);
            }
        }
        ViewNode::Spacer { .. }
        | ViewNode::BarIconButton { .. }
        | ViewNode::Text { .. }
        | ViewNode::Icon { .. }
        | ViewNode::Marquee { .. }
        | ViewNode::Image { .. }
        | ViewNode::Dot { .. }
        | ViewNode::Button { .. }
        | ViewNode::Toggle { .. }
        | ViewNode::Slider { .. }
        | ViewNode::Dropdown { .. }
        | ViewNode::Segmented { .. }
        | ViewNode::TextField { .. }
        | ViewNode::NumberField { .. }
        | ViewNode::Progress { .. }
        | ViewNode::Separator { .. }
        | ViewNode::MenuRow { .. }
        | ViewNode::Canvas { .. } => {}
    }
}

fn tooltip_node_key(ext_id: &str, path: &str, explicit_key: Option<&str>) -> String {
    match explicit_key {
        Some(k) if !k.is_empty() => format!("{ext_id}:{k}"),
        _ => format!("{ext_id}:n{path}"),
    }
}

fn view_node_props(node: &ViewNode) -> &NodeProps {
    match node {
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
    }
}

/// Resolves a bar layout entry ID to a loaded extension ID, transparently aliasing legacy
/// `omarchy.*` entries (e.g. `omarchy.agents`, `omarchy.audio`, `omarchy.bluetooth`) to their
/// canonical `runeshell.*` extensions when the legacy ID is not loaded and the canonical ID is.
fn resolve_bar_extension_id(mgr: &ExtensionManager, raw_id: &str) -> String {
    if mgr.extension_manifest(raw_id).is_some() {
        return raw_id.to_owned();
    }
    let canonical = resolve_canonical_extension_id(raw_id);
    if canonical.as_ref() != raw_id && mgr.extension_manifest(canonical.as_ref()).is_some() {
        return canonical.into_owned();
    }
    raw_id.to_owned()
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeSet, HashMap};
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use std::time::Instant;

    use runeshell_core::{
        BarEdge, LogicalRect, ShellPrefs, SurfaceContext, TOOLTIP_INITIAL_DELAY, TooltipManager,
        TooltipRequest,
    };
    use runeshell_luau::{
        ActionBinding, ExtensionManager, HostBridge, HostResult, ManifestSource, NodeProps,
        NodeStyle, ProcessRunOutput, ProcessRunRequest, ServiceDomain, TextAlign, ViewNode,
    };
    use runeshell_services::{ServiceHub, ThemeSource, WidgetEntry};

    use super::{
        LUAU_STATUS_BAR_ID, LuauStatusBar, TRAY_DRAWER_SLOT_KEY, collect_view_node_tooltips,
    };
    use crate::luau_renderer::NoopActionSink;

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
                        { "id": 2, "name": "2", "windows": 1, "monitor": "HDMI-A-1" },
                    ])),
                    "monitors" => Ok(serde_json::json!([
                        { "name": "DP-1", "active_workspace_id": 1 },
                        { "name": "HDMI-A-1", "active_workspace_id": 2 },
                    ])),
                    "eval" => Ok(serde_json::json!("ok")),
                    _ => Ok(serde_json::Value::Null),
                };
            }
            Ok(serde_json::Value::Null)
        }
    }

    fn text_with_tooltip(key: Option<&str>, tooltip: &str) -> ViewNode {
        ViewNode::Text {
            props: NodeProps {
                style: NodeStyle::default(),
                events: ActionBinding {
                    key: key.map(str::to_owned),
                    tooltip: Some(tooltip.to_owned()),
                    ..ActionBinding::default()
                },
            },
            text: "x".to_owned(),
            align: TextAlign::Left,
        }
    }

    #[test]
    fn collect_view_node_tooltips_matches_renderer_key_scheme_for_keyed_unkeyed_slots_and_trailing()
    {
        let root = ViewNode::Col {
            props: NodeProps::default(),
            children: vec![
                text_with_tooltip(Some("ws-1"), "Workspace 1 (master)"),
                text_with_tooltip(None, "Unkeyed child"),
                ViewNode::Row {
                    props: NodeProps {
                        style: NodeStyle::default(),
                        events: ActionBinding {
                            key: Some(TRAY_DRAWER_SLOT_KEY.to_owned()),
                            ..ActionBinding::default()
                        },
                    },
                    children: Vec::new(),
                },
                ViewNode::PanelHero {
                    props: NodeProps::default(),
                    icon: None,
                    icon_font_family: None,
                    icon_size: None,
                    title: "Hero".to_owned(),
                    subtitle: None,
                    trailing: Some(Box::new(text_with_tooltip(None, "Refresh now"))),
                },
                ViewNode::SectionHeader {
                    props: NodeProps::default(),
                    title: "Section".to_owned(),
                    trailing: Some(Box::new(text_with_tooltip(Some("clear_btn"), "Clear all"))),
                },
            ],
        };

        let mut slot_nodes = HashMap::new();
        slot_nodes.insert(
            TRAY_DRAWER_SLOT_KEY.to_owned(),
            vec![
                (
                    "tray.item".to_owned(),
                    text_with_tooltip(None, "Tray icon A"),
                ),
                (
                    "tray.item".to_owned(),
                    text_with_tooltip(Some("custom_key"), "Tray icon B"),
                ),
            ],
        );

        let mut out = Vec::new();
        collect_view_node_tooltips(&root, "demo.ext", &slot_nodes, &mut out);

        assert_eq!(
            out,
            vec![
                (
                    "demo.ext:ws-1".to_owned(),
                    "Workspace 1 (master)".to_owned()
                ),
                ("demo.ext:n0.1".to_owned(), "Unkeyed child".to_owned()),
                ("tray.item:n0.2.slot.0".to_owned(), "Tray icon A".to_owned()),
                ("tray.item:custom_key".to_owned(), "Tray icon B".to_owned()),
                (
                    "demo.ext:n0.3.trailing".to_owned(),
                    "Refresh now".to_owned()
                ),
                ("demo.ext:clear_btn".to_owned(), "Clear all".to_owned()),
            ]
        );
    }

    #[test]
    fn luau_bar_live_syncs_omarchy_workspaces_tooltip_and_isolates_monitors() {
        let dir = tempfile::tempdir().expect("tempdir");
        let hub = ServiceHub::with_explicit_paths(
            ThemeSource::Bundled {
                id: "tokyo-night".to_owned(),
            },
            false,
            dir.path().join("shell.json"),
            dir.path().join("shell.toml"),
            dir.path().join("theme"),
        );
        let mut snapshot = hub.snapshot();
        hub.stop();
        snapshot.config.bar.layout.left = vec![WidgetEntry::new("omarchy.workspaces")];
        snapshot.config.bar.layout.center_begin.clear();
        snapshot.config.bar.layout.center.clear();
        snapshot.config.bar.layout.center_end.clear();
        snapshot.config.bar.layout.right.clear();
        snapshot.config.bar.layout.tray.clear();

        let ext_dir =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions/omarchy.workspaces");
        let mut mgr = ExtensionManager::new(Arc::new(WorkspacesMockBridge));
        mgr.load_extension_dir(&ext_dir, ManifestSource::Bundled)
            .expect("load bundled omarchy.workspaces");
        let extensions = Arc::new(Mutex::new(mgr));

        let tooltips = Arc::new(TooltipManager::headless());
        let tt_for_bar = Arc::clone(&tooltips);
        let bar = LuauStatusBar::new(Arc::clone(&extensions), Arc::new(NoopActionSink))
            .with_monitor_tooltip_sync(move |mon_gid, updates| {
                let _ = tt_for_bar.sync_owner_texts_for_surface(mon_gid, false, updates);
            });

        let make_ctx = |mon_name: &str, mon_gid: u32| SurfaceContext {
            surface_id: LUAU_STATUS_BAR_ID,
            snapshot: snapshot.clone(),
            prefs: ShellPrefs::default(),
            visible_surfaces: BTreeSet::new(),
            preview_mode: true,
            socket_label: "test.sock".to_owned(),
            monitor_name: Some(mon_name.to_owned()),
            monitor_global_id: Some(mon_gid),
            monitor_size: (1920.0, 1080.0),
            floating_margins: (10.0, 8.0),
            bar_hidden: false,
            under_fullscreen: false,
            active_popout_owner: None,
            elapsed_secs: 0.0,
        };

        let ctx_dp1 = make_ctx("DP-1", 10);
        let ctx_hdmi = make_ctx("HDMI-A-1", 11);

        // Initial hover on DP-1 active workspace 1 ("Workspace 1 (master)").
        let t0 = Instant::now();
        let _ = tooltips.hover_enter(
            TooltipRequest {
                owner_id: "omarchy.workspaces:ws-1".to_owned(),
                text: "Workspace 1 (master)".to_owned(),
                anchor_rect: LogicalRect {
                    x: 40.0,
                    y: 0.0,
                    width: 24.0,
                    height: 30.0,
                },
                bar_edge: BarEdge::Top,
                bar_exclusive_zone: 30.0,
                is_panel: false,
                monitor_size: (1920.0, 1080.0),
                monitor_global_id: Some(10),
            },
            t0,
        );
        let _ = tooltips.tick(t0 + TOOLTIP_INITIAL_DELAY);
        let before_rect = tooltips.active_rect().expect("visible rect");

        // Trigger layout toggle on workspace 1 (master -> dwindle) and re-render DP-1 bar.
        extensions
            .lock()
            .expect("lock")
            .on_action(
                "omarchy.workspaces",
                "toggle_layout",
                serde_json::json!({ "id": 1, "monitor": "DP-1" }),
            )
            .expect("toggle_layout");
        let _ = bar.compose_bar_el(&ctx_dp1);

        assert_eq!(
            tooltips
                .pending_or_visible_request()
                .as_ref()
                .map(|r| r.text.as_str()),
            Some("Workspace 1 (dwindle)")
        );
        let after_rect = tooltips.active_rect().expect("resized rect");
        assert!(after_rect.width > before_rect.width);

        // Re-rendering HDMI-A-1 (where ws-1 is inactive and has tooltip "Workspace 1") MUST NOT
        // clobber DP-1's active hovered tooltip!
        let _ = bar.compose_bar_el(&ctx_hdmi);
        assert_eq!(
            tooltips
                .pending_or_visible_request()
                .as_ref()
                .map(|r| r.text.as_str()),
            Some("Workspace 1 (dwindle)")
        );
    }

    #[test]
    fn luau_status_bar_aliases_legacy_omarchy_layout_ids_to_runeshell_extensions() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let ext_dir = tmp.path().join("runeshell.audio");
        std::fs::create_dir_all(&ext_dir).expect("mkdir");
        std::fs::write(
            ext_dir.join("manifest.toml"),
            r#"
id = "runeshell.audio"
name = "Audio"
version = "0.1.0"
kinds = ["bar-widget"]
capabilities = ["ui"]
"#,
        )
        .expect("manifest");
        std::fs::write(
            ext_dir.join("init.luau"),
            r#"
local M = {}
function M.init(_ctx) return {} end
function M.render_bar(_state, _ctx) return ui.text("audio-ok") end
return M
"#,
        )
        .expect("init.luau");

        let mut mgr = ExtensionManager::with_dirs(
            Arc::new(runeshell_luau::NoopHostBridge),
            Some(tmp.path().to_path_buf()),
            None,
        );
        assert!(mgr.discover_and_load().is_empty());

        let extensions = Arc::new(Mutex::new(mgr));
        let bar = LuauStatusBar::new(extensions, Arc::new(NoopActionSink));

        let shell_json = tmp.path().join("shell.json");
        let shell_toml = tmp.path().join("shell.toml");
        let theme_dir = tmp.path().join("theme");
        std::fs::write(
            &shell_json,
            r#"{
              "bar": {
                "layout": {
                  "right": [
                    { "id": "omarchy.audio" }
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
            shell_json,
            shell_toml,
            theme_dir,
        );
        let ctx = SurfaceContext {
            surface_id: LUAU_STATUS_BAR_ID,
            snapshot: hub.snapshot(),
            prefs: ShellPrefs::default(),
            visible_surfaces: BTreeSet::new(),
            preview_mode: true,
            socket_label: "test.sock".to_owned(),
            monitor_name: Some("DP-1".to_owned()),
            monitor_global_id: Some(1),
            monitor_size: (1920.0, 1080.0),
            floating_margins: (10.0, 8.0),
            bar_hidden: false,
            under_fullscreen: false,
            active_popout_owner: None,
            elapsed_secs: 0.0,
        };

        let zones = bar.collect_zone_nodes(&ctx);
        assert_eq!(zones.right.len(), 1);
        assert_eq!(zones.right[0].0, "runeshell.audio");

        // Alias-aware `disabledPlugins`: disabling `runeshell.audio` suppresses a layout entry
        // placed as `omarchy.audio`, and disabling `omarchy.audio` suppresses a layout entry
        // placed as `runeshell.audio`.
        let mut ctx_disabled_canonical = ctx.clone();
        ctx_disabled_canonical
            .snapshot
            .config
            .set_plugin_disabled("runeshell.audio", true);
        assert!(
            bar.collect_zone_nodes(&ctx_disabled_canonical)
                .right
                .is_empty()
        );

        let mut ctx_disabled_legacy = ctx.clone();
        ctx_disabled_legacy.snapshot.config.bar.layout.right =
            vec![WidgetEntry::new("runeshell.audio")];
        ctx_disabled_legacy
            .snapshot
            .config
            .set_plugin_disabled("omarchy.audio", true);
        assert!(
            bar.collect_zone_nodes(&ctx_disabled_legacy)
                .right
                .is_empty()
        );

        // Alias-aware `LuauPanelSurface::resolve_active_target`: when `omarchy.audio` is placed in
        // `bar.layout.right` and active_popout_owner is `runeshell.audio`, fallback rect aligns to
        // the right side of the 1920px monitor (x > 1000) rather than center!
        let panel = crate::LuauPanelSurface::new(
            Arc::new(Mutex::new(ExtensionManager::new(Arc::new(
                runeshell_luau::NoopHostBridge,
            )))),
            Arc::new(NoopActionSink),
            Arc::new(Mutex::new(runeshell_core::PopupCoordinator::new())),
        );
        let mut panel_ctx = ctx.clone();
        panel_ctx.active_popout_owner = Some("runeshell.audio".to_owned());
        let (_owner, rect, _max_h, _active) = panel
            .resolve_active_target(&panel_ctx)
            .expect("resolved aliased panel target");
        assert!(
            rect.x > 1000.0,
            "aliased panel target must align to right section, got x={}",
            rect.x
        );

        hub.stop();
    }
}
