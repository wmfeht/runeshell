//! Luau-driven anchored panel (`PopupCard` / `KeyboardPanel`) and fullscreen HUD overlay surfaces
//! (`WI-04` + `WI-06`).
//!
//! - [`LuauPanelSurface`]: Renders whichever `.luau` extension owns the active popup or keyboard
//!   panel via [`ExtensionManager::render_panel`], wrapped in [`panel_card_frame`] and
//!   [`keyboard_panel_backdrop`], forwarding keyboard navigation (`j`/`k`/`h`/`l`/`Enter`/`Space`/
//!   `Esc`/`Tab`/`Shift+Tab`) to [`LuauActionSink`] / [`PopupCoordinator`].
//! - [`LuauHudSurface`]: Renders fullscreen click-through / `OverlayInput::Regions` HUD overlays
//!   (e.g. `key-visualizer`) via [`ExtensionManager::render_overlay`].

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use rune::{Cx, El, ImageCache, Key, KeyEvent, KeyPolicy, OverlayInput, OverlayLevel, Tx, el};
use runeshell_core::{
    ActivePopout, BarEdge, BarSection, KeyboardPanelSpec, LogicalRect, PopoutKind,
    PopupCoordinator, ShellAction, ShellComponent, ShellDispatcher, SurfaceContext, SurfaceHost,
    SurfacePlacement, SurfaceSpec, bar_zone_to_section, compute_popup_rect,
    fallback_anchor_for_section, keyboard_panel_backdrop,
};
use runeshell_luau::{
    ExtensionKind, ExtensionManager, ExtensionStatus, OverlayCtx, PanelCtx, ViewNode,
};

use crate::bar_chrome::BarMetrics;
use crate::luau_bar::{TooltipSyncCallback, bar_position_to_edge, collect_view_node_tooltips};
use crate::luau_renderer::{
    LuauActionSink, RenderViewCtx, WheelAccumulator, alloc_scrollbar_pool_id, default_image_cache,
    drop_scrollbar_pool, key_event_to_json_with_repeat, render_view_node,
    sync_scrollbar_pool_owner,
};
use crate::panel_ui::{panel_card_frame_with_effects, resolve_panel_card_border};

/// Stable surface & IPC ID for the active Luau `PopupCard` / `KeyboardPanel` overlay surface.
pub const LUAU_PANEL_ID: &str = "luau-panel";
/// Stable surface & IPC ID for the fullscreen Luau HUD overlay surface.
pub const LUAU_HUD_ID: &str = "luau-hud";

const DEFAULT_PANEL_WIDTH: f32 = 380.0;
const DEFAULT_PANEL_MAX_HEIGHT: f32 = 680.0;
const PANEL_CARD_PADDING: f32 = 14.0;

/// Resolves the effective [`runeshell_services::SurfaceEffects`] and outer card border width for
/// [`LuauPanelSurface`], respecting the unified `panel_border` toggle, Hyprland active border,
/// and any explicit `style.popups.border_width` override.
fn effective_panel_border(ctx: &SurfaceContext) -> (runeshell_services::SurfaceEffects, f32) {
    let mut effects = ctx.snapshot.theme.effects;
    if !effects.panel_border {
        return (effects, 0.0);
    }
    if let Some(explicit_w) = ctx.snapshot.style.popups.border_width {
        let w = explicit_w as f32;
        effects.panel_border_width = Some(w);
        return (effects, w);
    }
    let width = resolve_panel_card_border(1.0, rune::Color::TRANSPARENT, Some(&effects)).0;
    (effects, width)
}

/// Resolves the effective outer card border width for [`LuauPanelSurface`].
fn effective_panel_border_width(ctx: &SurfaceContext) -> f32 {
    effective_panel_border(ctx).1
}

/// Computes the inner content `(width, max_height)` available inside [`panel_card_frame`] after
/// subtracting its `14px` padding and border thickness on both sides.
#[must_use]
pub fn panel_inner_bounds(card_width: f32, max_height: f32, border_width: f32) -> (f32, f32) {
    let chrome = PANEL_CARD_PADDING * 2.0 + border_width.max(0.0) * 2.0;
    let inner_w = (card_width - chrome).max(160.0);
    let inner_h = (max_height - chrome).max(120.0);
    (inner_w, inner_h)
}

/// Computes the safe maximum card height for a panel positioned at `card_rect` on `bar_edge`.
///
/// - Horizontal top bars subtract top bar clearance + screen margins (`mon_h - card_rect.y - gaps`).
/// - Horizontal bottom bars cap height to `card_rect.height` and `(mon_h - bar_clearance - gaps - card_rect.y)`
///   so content growing downward from `card_rect.y` can never overlap the bottom bar or extend off-screen.
/// - Vertical bars (`Left` / `Right`) never subtract horizontal `bar_clearance` from vertical space,
///   bounding growth from `card_rect.y` to `mon_h - gaps`.
#[must_use]
pub fn compute_panel_max_height(
    card_rect: LogicalRect,
    preferred_max_h: f32,
    bar_edge: BarEdge,
    bar_clearance: f32,
    gaps_out: f32,
    monitor_height: f32,
) -> f32 {
    let margin = gaps_out.max(0.0);
    let mon_h = monitor_height.max(240.0);
    let clearance = bar_clearance.max(0.0);
    let avail = match bar_edge {
        BarEdge::Top => (mon_h - card_rect.y - margin).max(120.0),
        BarEdge::Bottom => (mon_h - clearance - margin - card_rect.y)
            .min(card_rect.height)
            .max(120.0),
        BarEdge::Left | BarEdge::Right => (mon_h - card_rect.y - margin)
            .min(mon_h - margin * 2.0)
            .max(120.0),
    };
    preferred_max_h.max(120.0).min(avail)
}

// ============================================================================
// LuauPanelSurface (PopupCard & KeyboardPanel)
// ============================================================================

/// Renders whichever `.luau` extension owns the active `PopupCard` or `KeyboardPanel`, wrapped in
/// [`panel_card_frame`] + [`keyboard_panel_backdrop`], and routes keyboard navigation & `Tab`
/// same-section panel cycling.
pub struct LuauPanelSurface {
    surface_id: &'static str,
    extensions: Arc<Mutex<ExtensionManager>>,
    sink: Arc<dyn LuauActionSink>,
    popups: Arc<Mutex<PopupCoordinator>>,
    default_width: f32,
    default_max_height: f32,
    layout_rects: Arc<Mutex<HashMap<String, LogicalRect>>>,
    wheel_accum: Arc<Mutex<HashMap<String, WheelAccumulator>>>,
    image_cache: Arc<ImageCache>,
    tooltip_sync: Option<TooltipSyncCallback>,
    scrollbar_pool_id: u64,
}

impl Drop for LuauPanelSurface {
    fn drop(&mut self) {
        drop_scrollbar_pool(self.scrollbar_pool_id);
    }
}

impl LuauPanelSurface {
    /// Creates a new [`LuauPanelSurface`] coordinated with `popups`.
    #[must_use]
    pub fn new(
        extensions: Arc<Mutex<ExtensionManager>>,
        sink: Arc<dyn LuauActionSink>,
        popups: Arc<Mutex<PopupCoordinator>>,
    ) -> Self {
        Self {
            surface_id: LUAU_PANEL_ID,
            extensions,
            sink,
            popups,
            default_width: DEFAULT_PANEL_WIDTH,
            default_max_height: DEFAULT_PANEL_MAX_HEIGHT,
            layout_rects: Arc::new(Mutex::new(HashMap::new())),
            wheel_accum: Arc::new(Mutex::new(HashMap::new())),
            image_cache: default_image_cache(),
            tooltip_sync: None,
            scrollbar_pool_id: alloc_scrollbar_pool_id(),
        }
    }

    /// Attaches a live tooltip synchronization callback invoked after each panel render with
    /// `(owner_id, tooltip_text)` entries for all rendered panel nodes carrying a tooltip.
    #[must_use]
    pub fn with_tooltip_sync(
        mut self,
        hook: impl Fn(&[(String, String)]) + Send + Sync + 'static,
    ) -> Self {
        self.tooltip_sync = Some(Arc::new(move |_, updates| hook(updates)));
        self
    }

    /// Attaches a monitor-aware live tooltip synchronization callback receiving the active panel's
    /// `monitor_global_id` alongside rendered `(owner_id, tooltip_text)` entries.
    #[must_use]
    pub fn with_monitor_tooltip_sync(
        mut self,
        hook: impl Fn(Option<u32>, &[(String, String)]) + Send + Sync + 'static,
    ) -> Self {
        self.tooltip_sync = Some(Arc::new(hook));
        self
    }

    /// Replaces the persistent [`ImageCache`] used to decode local panel images and SVGs.
    #[must_use]
    pub fn with_image_cache(mut self, image_cache: Arc<ImageCache>) -> Self {
        self.image_cache = image_cache;
        self
    }

    /// Returns a shared handle to the persistent [`ImageCache`] owned by this panel surface.
    #[must_use]
    pub fn image_cache(&self) -> Arc<ImageCache> {
        Arc::clone(&self.image_cache)
    }

    /// Overrides the surface ID (default: [`LUAU_PANEL_ID`]).
    #[must_use]
    pub const fn with_surface_id(mut self, id: &'static str) -> Self {
        self.surface_id = id;
        self
    }

    /// Overrides the fallback panel width and max height when no `PopupCoordinator` rect is set.
    #[must_use]
    pub const fn with_default_bounds(mut self, width: f32, max_height: f32) -> Self {
        self.default_width = width;
        self.default_max_height = max_height;
        self
    }

    /// Resolves the active popout owner ID and card geometry from [`PopupCoordinator`] (falling
    /// back to `ctx.active_popout_owner` when rendering standalone).
    #[must_use]
    pub fn resolve_active_target(
        &self,
        ctx: &SurfaceContext,
    ) -> Option<(String, LogicalRect, f32, Option<ActivePopout>)> {
        let active_opt = self
            .popups
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .active()
            .cloned();

        if let Some(active) = active_opt {
            let owner_id = active.kind.owner_id().to_owned();
            let rect = active.kind.card_rect();
            let max_h = match &active.kind {
                PopoutKind::Card(card) => compute_panel_max_height(
                    rect,
                    card.max_height.unwrap_or(self.default_max_height),
                    card.bar_edge,
                    card.bar_thickness,
                    card.gaps_out,
                    card.monitor_size.1,
                ),
                PopoutKind::KeyboardPanel(panel) => compute_panel_max_height(
                    rect,
                    panel.card_size.1.max(self.default_max_height),
                    panel.bar_edge,
                    panel.bar_thickness,
                    panel.gaps_out,
                    panel.monitor_size.1,
                ),
            };
            return Some((owner_id, rect, max_h, Some(active)));
        }

        let owner_id = ctx.active_popout_owner.clone()?;
        let edge = bar_position_to_edge(ctx.snapshot.config.bar.position);
        let metrics = BarMetrics::from_base_size(ctx.snapshot.style.font.base_size);
        let bar_thickness = metrics.bar_thickness(edge);
        let mon_size = (ctx.monitor_width(), ctx.monitor_height());
        let gaps_out = if ctx.snapshot.geometry.gaps_out.is_finite() {
            ctx.snapshot.geometry.gaps_out.max(0.0)
        } else {
            8.0
        };
        let section = ctx
            .snapshot
            .config
            .bar
            .layout
            .find_entry(&owner_id)
            .map(|(z, _)| bar_zone_to_section(z))
            .unwrap_or(BarSection::Center);
        let default_anchor = fallback_anchor_for_section(
            section,
            edge,
            bar_thickness,
            ctx.prefs.floating_bar.then_some(ctx.floating_margins),
            gaps_out,
            mon_size,
        );
        let bar_clearance = if ctx.prefs.floating_bar {
            bar_thickness
                + if edge.is_horizontal() {
                    ctx.floating_margins.1.max(0.0)
                } else {
                    ctx.floating_margins.0.max(0.0)
                }
        } else {
            bar_thickness
        };
        let rect = compute_popup_rect(
            default_anchor,
            (self.default_width, 360.0),
            edge,
            bar_clearance,
            gaps_out,
            mon_size,
        );
        let max_h = compute_panel_max_height(
            rect,
            self.default_max_height,
            edge,
            bar_clearance,
            gaps_out,
            mon_size.1,
        );
        Some((owner_id, rect, max_h, None))
    }

    /// Evaluates the active owner extension's `render_panel(state, panel_ctx)` hook.
    #[must_use]
    pub fn render_active_panel_node(&self, ctx: &SurfaceContext) -> Option<(String, ViewNode)> {
        let (owner_id, card_rect, max_height, _) = self.resolve_active_target(ctx)?;
        let border_width = effective_panel_border_width(ctx);
        let (inner_width, inner_max_height) =
            panel_inner_bounds(card_rect.width, max_height, border_width);
        let panel_ctx = PanelCtx {
            monitor_name: ctx
                .monitor_name
                .clone()
                .unwrap_or_else(|| "primary".to_owned()),
            panel_id: Some(owner_id.clone()),
            width: inner_width,
            max_height: inner_max_height,
            font_scale: ctx.snapshot.style.font_scale(),
            reduce_motion: !ctx.snapshot.geometry.animations_enabled,
        };

        let mut mgr = self
            .extensions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let node = mgr.render_panel(&owner_id, &panel_ctx)?;
        Some((owner_id, node))
    }

    /// Lowers the active extension's panel `ViewNode` wrapped in [`panel_card_frame`] and
    /// [`keyboard_panel_backdrop`].
    #[must_use]
    pub fn compose_panel_el(&self, ctx: &SurfaceContext) -> El {
        let Some((owner_id, card_rect, max_height, active_popout)) =
            self.resolve_active_target(ctx)
        else {
            sync_scrollbar_pool_owner(self.scrollbar_pool_id, None);
            return el().key("luau-panel-empty");
        };

        let (panel_effects, border_width) = effective_panel_border(ctx);
        let (inner_width, inner_max_height) =
            panel_inner_bounds(card_rect.width, max_height, border_width);

        let panel_ctx = PanelCtx {
            monitor_name: ctx
                .monitor_name
                .clone()
                .unwrap_or_else(|| "primary".to_owned()),
            panel_id: Some(owner_id.clone()),
            width: inner_width,
            max_height: inner_max_height,
            font_scale: ctx.snapshot.style.font_scale(),
            reduce_motion: !ctx.snapshot.geometry.animations_enabled,
        };

        let node = {
            let mut mgr = self
                .extensions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            mgr.render_panel(&owner_id, &panel_ctx)
        };
        let Some(view_node) = node else {
            sync_scrollbar_pool_owner(self.scrollbar_pool_id, None);
            return el().key("luau-panel-none");
        };

        sync_scrollbar_pool_owner(self.scrollbar_pool_id, Some(&owner_id));

        let look = &ctx.snapshot.theme.look;
        let edge = bar_position_to_edge(ctx.snapshot.config.bar.position);
        let metrics = BarMetrics::from_base_size(ctx.snapshot.style.font.base_size)
            .with_corner_radius(ctx.snapshot.geometry.corner_radius);
        let mut render_ctx = RenderViewCtx::from_surface_context_with_cache(
            ctx,
            edge,
            metrics,
            Arc::clone(&self.layout_rects),
            Arc::clone(&self.wheel_accum),
            Arc::clone(&self.image_cache),
        );
        render_ctx.default_slider_width = (inner_width - 4.0).max(120.0);
        render_ctx.scrollbar_pool_id = Some(self.scrollbar_pool_id);

        if let Some(sync) = &self.tooltip_sync {
            let mut tooltip_updates = Vec::new();
            collect_view_node_tooltips(
                &view_node,
                &owner_id,
                &render_ctx.slot_nodes,
                &mut tooltip_updates,
            );
            if !tooltip_updates.is_empty() {
                let monitor_global_id = active_popout
                    .as_ref()
                    .and_then(|active| active.kind.monitor_global_id())
                    .or(ctx.monitor_global_id);
                sync(monitor_global_id, &tooltip_updates);
            }
        }

        let body_el = render_view_node(&view_node, &owner_id, &render_ctx, look, &self.sink);
        let corner_radius = ctx.snapshot.geometry.corner_radius;

        let card = panel_card_frame_with_effects(
            &format!("luau-panel-card-{owner_id}"),
            &owner_id,
            card_rect.width,
            corner_radius,
            border_width,
            look,
            Some(&panel_effects),
            [body_el],
        )
        .max_h(max_height);

        let dismiss_on_outside = match &active_popout {
            Some(active) => match &active.kind {
                PopoutKind::Card(card_spec) => card_spec.outside_click_dismiss,
                PopoutKind::KeyboardPanel(_) => true,
            },
            None => true,
        };

        let popups = Arc::clone(&self.popups);
        keyboard_panel_backdrop(
            &format!("luau-panel-backdrop-{owner_id}"),
            card_rect,
            card,
            move |host: &mut SurfaceHost| {
                if dismiss_on_outside {
                    popups
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .dismiss();
                    host.dispatch(ShellAction::DismissPopout);
                }
            },
        )
    }

    /// Processes keyboard input for the active panel (`j`/`k`/`h`/`l`/`Enter`/`Space`/`Esc`/
    /// `Tab`/`Shift+Tab` + arrows) without requiring a Rune `Tx`.
    pub fn handle_key_event(
        &mut self,
        ctx: &SurfaceContext,
        key: &KeyEvent,
        dispatcher: &ShellDispatcher,
    ) -> bool {
        self.handle_key_event_with_repeat(ctx, key, false, dispatcher)
    }

    /// Processes keyboard input for the active panel with an explicit key-repeat flag.
    pub fn handle_key_event_with_repeat(
        &mut self,
        ctx: &SurfaceContext,
        key: &KeyEvent,
        repeat: bool,
        dispatcher: &ShellDispatcher,
    ) -> bool {
        let Some((owner_id, _, _, active_popout)) = self.resolve_active_target(ctx) else {
            return false;
        };

        match &key.key {
            Key::Escape => {
                self.sink.dispatch_action(
                    &owner_id,
                    "key",
                    key_event_to_json_with_repeat(key, repeat),
                );
                self.popups
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .dismiss();
                dispatcher.dispatch(ShellAction::DismissPopout);
                true
            }
            Key::Tab => {
                let forward = !key.mods.shift;
                let switched_target = {
                    let mut coordinator = self
                        .popups
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Some(peer) = coordinator.cycle_same_section_panel(forward).cloned() {
                        let (bar_edge, bar_thickness, monitor_size, gaps_out) = match &active_popout
                        {
                            Some(active) => {
                                let (edge, thick, mon) = active.kind.bar_geometry();
                                let gaps = match &active.kind {
                                    PopoutKind::Card(c) => c.gaps_out,
                                    PopoutKind::KeyboardPanel(p) => p.gaps_out,
                                };
                                (edge, thick, mon, gaps)
                            }
                            None => (
                                bar_position_to_edge(ctx.snapshot.config.bar.position),
                                BarMetrics::from_base_size(ctx.snapshot.style.font.base_size)
                                    .bar_thickness(bar_position_to_edge(
                                        ctx.snapshot.config.bar.position,
                                    )),
                                (ctx.monitor_width(), ctx.monitor_height()),
                                ctx.snapshot.geometry.gaps_out,
                            ),
                        };
                        let next_spec = KeyboardPanelSpec {
                            owner_id: peer.owner_id.clone(),
                            namespace: format!("runeshell-panel-{}", peer.owner_id),
                            section: peer.section,
                            anchor_rect: peer.rect,
                            card_size: (self.default_width, 360.0),
                            bar_edge,
                            bar_thickness,
                            gaps_out,
                            monitor_size,
                            monitor_global_id: peer.monitor_global_id,
                            focus_prime_duration: runeshell_core::FOCUS_PRIME_DURATION,
                        };
                        coordinator.request_popout(
                            PopoutKind::KeyboardPanel(next_spec),
                            false,
                            Instant::now(),
                        );
                        Some(peer)
                    } else {
                        None
                    }
                };

                if let Some(peer) = switched_target {
                    dispatcher.dispatch(ShellAction::RequestPopout {
                        owner_id: peer.owner_id,
                        anchor_rect: peer.rect.to_array(),
                        monitor_global_id: peer.monitor_global_id,
                    });
                } else {
                    self.sink.dispatch_action(
                        &owner_id,
                        "key",
                        key_event_to_json_with_repeat(key, repeat),
                    );
                }
                true
            }
            Key::Enter
            | Key::Up
            | Key::Down
            | Key::Left
            | Key::Right
            | Key::Home
            | Key::End
            | Key::PageUp
            | Key::PageDown
            | Key::Backspace
            | Key::Delete
            | Key::Text(_) => {
                self.sink.dispatch_action(
                    &owner_id,
                    "key",
                    key_event_to_json_with_repeat(key, repeat),
                );
                true
            }
            _ => false,
        }
    }
}

impl ShellComponent for LuauPanelSurface {
    fn spec(&self) -> SurfaceSpec {
        SurfaceSpec {
            id: self.surface_id,
            namespace: "runeshell-luau-panel",
            placement: SurfacePlacement::FullScreen,
            level: OverlayLevel::AboveStatus,
            keys: KeyPolicy::OnDemand,
            input: OverlayInput::All,
            visible_on_start: false,
            fit_height: false,
        }
    }

    fn view(&self, ctx: &SurfaceContext, _cx: &mut Cx<SurfaceHost>) -> El {
        self.compose_panel_el(ctx)
    }

    fn on_key(
        &mut self,
        ctx: &SurfaceContext,
        key: &KeyEvent,
        tx: &mut Tx,
        dispatcher: &ShellDispatcher,
    ) -> bool {
        self.handle_key_event_with_repeat(ctx, key, tx.key_repeat(), dispatcher)
    }

    fn on_ipc(
        &self,
        action: &str,
        _args: &[String],
        dispatcher: &ShellDispatcher,
    ) -> Result<String, String> {
        match action {
            "dismiss" | "close" => {
                self.popups
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .dismiss();
                dispatcher.dispatch(ShellAction::DismissPopout);
                Ok("dismissed active Luau panel".to_owned())
            }
            other => Err(format!("luau-panel does not support action `{other}`")),
        }
    }
}

// ============================================================================
// LuauHudSurface (Fullscreen Click-Through / OverlayInput::Regions HUD)
// ============================================================================

/// Fullscreen HUD overlay [`ShellComponent`] rendering `.luau` extensions with
/// [`ExtensionKind::Overlay`] (e.g. `key-visualizer`), supporting `OverlayInput::None`
/// click-through and `OverlayInput::Regions` interactive `hit_region` handles.
pub struct LuauHudSurface {
    surface_id: &'static str,
    extensions: Arc<Mutex<ExtensionManager>>,
    sink: Arc<dyn LuauActionSink>,
    extension_ids: Vec<String>,
    input_mode: OverlayInput,
    visible_on_start: bool,
    layout_rects: Arc<Mutex<HashMap<String, LogicalRect>>>,
    wheel_accum: Arc<Mutex<HashMap<String, WheelAccumulator>>>,
    image_cache: Arc<ImageCache>,
}

impl LuauHudSurface {
    /// Creates a new fullscreen [`LuauHudSurface`] that automatically renders all active loaded
    /// extensions declaring `kinds = ["overlay"]` in their manifest.
    #[must_use]
    pub fn new(extensions: Arc<Mutex<ExtensionManager>>, sink: Arc<dyn LuauActionSink>) -> Self {
        Self {
            surface_id: LUAU_HUD_ID,
            extensions,
            sink,
            extension_ids: Vec::new(),
            input_mode: OverlayInput::Regions,
            visible_on_start: true,
            layout_rects: Arc::new(Mutex::new(HashMap::new())),
            wheel_accum: Arc::new(Mutex::new(HashMap::new())),
            image_cache: default_image_cache(),
        }
    }

    /// Replaces the persistent [`ImageCache`] used to decode local HUD overlay images and SVGs.
    #[must_use]
    pub fn with_image_cache(mut self, image_cache: Arc<ImageCache>) -> Self {
        self.image_cache = image_cache;
        self
    }

    /// Returns a shared handle to the persistent [`ImageCache`] owned by this HUD surface.
    #[must_use]
    pub fn image_cache(&self) -> Arc<ImageCache> {
        Arc::clone(&self.image_cache)
    }

    /// Pins this HUD surface to an explicit list of extension IDs (instead of auto-discovering all
    /// `ExtensionKind::Overlay` extensions).
    #[must_use]
    pub fn with_extensions(mut self, ids: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.extension_ids = ids.into_iter().map(Into::into).collect();
        self
    }

    /// Configures the pointer input policy (`OverlayInput::None` for pure click-through or
    /// `OverlayInput::Regions` for `hit_region = true` drag handles).
    #[must_use]
    pub const fn with_input_mode(mut self, input: OverlayInput) -> Self {
        self.input_mode = input;
        self
    }

    /// Configures whether the HUD surface starts visible on daemon launch.
    #[must_use]
    pub const fn with_visible_on_start(mut self, visible: bool) -> Self {
        self.visible_on_start = visible;
        self
    }

    /// Overrides the surface ID (default: [`LUAU_HUD_ID`]).
    #[must_use]
    pub const fn with_surface_id(mut self, id: &'static str) -> Self {
        self.surface_id = id;
        self
    }

    /// Evaluates `render_overlay(state, overlay_ctx)` for each target overlay extension.
    #[must_use]
    pub fn collect_overlay_nodes(&self, ctx: &SurfaceContext) -> Vec<(String, ViewNode)> {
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
        let overlay_ctx = OverlayCtx {
            monitor_name,
            width: ctx.monitor_width().round().max(1.0) as u32,
            height: ctx.monitor_height().round().max(1.0) as u32,
            scale,
            font_scale: ctx.snapshot.style.font_scale(),
            reduce_motion: !ctx.snapshot.geometry.animations_enabled,
        };

        let mut mgr = self
            .extensions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let target_ids: Vec<String> = if self.extension_ids.is_empty() {
            mgr.list_extensions()
                .into_iter()
                .filter(|summary| {
                    !matches!(summary.status, ExtensionStatus::Disabled)
                        && summary.manifest.kinds.contains(&ExtensionKind::Overlay)
                })
                .map(|summary| summary.id)
                .collect()
        } else {
            self.extension_ids.clone()
        };

        let mut rendered = Vec::new();
        for ext_id in target_ids {
            if ctx.snapshot.config.is_plugin_disabled(&ext_id) {
                continue;
            }
            if let Some(node) = mgr.render_overlay(&ext_id, &overlay_ctx) {
                rendered.push((ext_id, node));
            }
        }
        rendered
    }

    /// Composes all active overlay extension trees into a fullscreen transparent Rune [`El`].
    #[must_use]
    pub fn compose_hud_el(&self, ctx: &SurfaceContext) -> El {
        let look = &ctx.snapshot.theme.look;
        let metrics = BarMetrics::from_base_size(ctx.snapshot.style.font.base_size)
            .with_corner_radius(ctx.snapshot.geometry.corner_radius);
        let render_ctx = RenderViewCtx::from_surface_context_with_cache(
            ctx,
            BarEdge::Top,
            metrics,
            Arc::clone(&self.layout_rects),
            Arc::clone(&self.wheel_accum),
            Arc::clone(&self.image_cache),
        );

        let nodes = self.collect_overlay_nodes(ctx);
        let mut root = el().key("luau-hud-root").w_full().h_full();
        for (ext_id, node) in nodes {
            let lowered = render_view_node(&node, &ext_id, &render_ctx, look, &self.sink);
            root = root.child(
                el().key(format!("luau-hud-layer-{ext_id}"))
                    .absolute(0.0, 0.0)
                    .w_full()
                    .h_full()
                    .child(lowered),
            );
        }
        root
    }
}

impl ShellComponent for LuauHudSurface {
    fn spec(&self) -> SurfaceSpec {
        SurfaceSpec {
            id: self.surface_id,
            namespace: "runeshell-luau-hud",
            placement: SurfacePlacement::FullScreen,
            level: OverlayLevel::AboveStatus,
            keys: KeyPolicy::None,
            input: self.input_mode,
            visible_on_start: self.visible_on_start,
            fit_height: false,
        }
    }

    fn view(&self, ctx: &SurfaceContext, _cx: &mut Cx<SurfaceHost>) -> El {
        self.compose_hud_el(ctx)
    }

    fn on_ipc(
        &self,
        action: &str,
        _args: &[String],
        dispatcher: &ShellDispatcher,
    ) -> Result<String, String> {
        match action {
            "show" => {
                dispatcher.dispatch(ShellAction::ShowSurface(self.surface_id.to_owned()));
                Ok("shown Luau HUD surface".to_owned())
            }
            "hide" => {
                dispatcher.dispatch(ShellAction::HideSurface(self.surface_id.to_owned()));
                Ok("hidden Luau HUD surface".to_owned())
            }
            "toggle" => {
                dispatcher.dispatch(ShellAction::ToggleSurface(self.surface_id.to_owned()));
                Ok("toggled Luau HUD surface".to_owned())
            }
            other => Err(format!("luau-hud does not support action `{other}`")),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::sync::{Arc, Mutex};
    use std::time::Instant;

    use runeshell_core::{
        BarEdge, BarSection, FOCUS_PRIME_DURATION, KeyboardPanelSpec, LogicalRect, PopoutKind,
        PopupCoordinator, ShellPrefs, SurfaceContext,
    };
    use runeshell_luau::{ExtensionManager, NoopHostBridge, ViewNode};
    use runeshell_services::{ServiceHub, ThemeSource, WidgetEntry};

    use super::{LUAU_PANEL_ID, LuauPanelSurface, panel_inner_bounds};
    use crate::luau_renderer::NoopActionSink;

    fn sample_context(monitor_size: (f32, f32), active_owner: Option<&str>) -> SurfaceContext {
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
        snapshot
            .config
            .bar
            .layout
            .left
            .push(WidgetEntry::new("omarchy.workspaces"));
        snapshot
            .config
            .bar
            .layout
            .center
            .push(WidgetEntry::new("omarchy.clock"));
        snapshot
            .config
            .bar
            .layout
            .right
            .push(WidgetEntry::new("omarchy.power"));
        snapshot.geometry.gaps_out = 8.0;
        SurfaceContext {
            surface_id: LUAU_PANEL_ID,
            snapshot,
            prefs: ShellPrefs::default(),
            visible_surfaces: BTreeSet::new(),
            preview_mode: true,
            socket_label: "test.sock".to_owned(),
            monitor_name: Some("DP-1".to_owned()),
            monitor_global_id: Some(7),
            monitor_size,
            floating_margins: (10.0, 8.0),
            bar_hidden: false,
            under_fullscreen: false,
            active_popout_owner: active_owner.map(str::to_owned),
            elapsed_secs: 0.0,
        }
    }

    #[test]
    fn panel_inner_bounds_subtracts_frame_padding_and_border() {
        // 560px card with 1px border -> 560 - 28 - 2 = 530px inner width.
        let (inner_w, inner_h) = panel_inner_bounds(560.0, 560.0, 1.0);
        assert_eq!(inner_w, 530.0);
        assert_eq!(inner_h, 530.0);

        // Wider 3px border -> 380 - 28 - 6 = 346px inner width.
        let (inner_w2, _) = panel_inner_bounds(380.0, 400.0, 3.0);
        assert_eq!(inner_w2, 346.0);
    }

    #[test]
    fn luau_panel_surface_tracks_popup_coordinator_active_rect_and_passes_inner_width() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ext_dir = dir.path().join("omarchy.clock");
        std::fs::create_dir_all(&ext_dir).expect("mkdir");
        std::fs::write(
            ext_dir.join("manifest.toml"),
            r#"
id = "omarchy.clock"
name = "Clock"
version = "1.0.0"
kinds = ["bar-widget", "panel"]
"#,
        )
        .expect("write manifest");
        std::fs::write(
            ext_dir.join("init.luau"),
            r#"
local M = {}
function M.init(_ctx) return {} end
function M.render_panel(_state, panel_ctx)
    return ui.text(string.format("w=%d", math.floor(panel_ctx.width)))
end
return M
"#,
        )
        .expect("write init.luau");

        let bridge = Arc::new(NoopHostBridge);
        let mut mgr = ExtensionManager::with_dirs(bridge, Some(dir.path().to_path_buf()), None);
        let errs = mgr.discover_and_load();
        assert!(errs.is_empty(), "load errors: {errs:?}");

        let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
        let expected_rect = {
            let mut coord = popups.lock().expect("lock");
            coord.request_popout(
                PopoutKind::KeyboardPanel(KeyboardPanelSpec {
                    owner_id: "omarchy.clock".to_owned(),
                    namespace: "runeshell-panel-omarchy.clock".to_owned(),
                    section: BarSection::Center,
                    anchor_rect: LogicalRect {
                        x: 1860.0,
                        y: 0.0,
                        width: 120.0,
                        height: 26.0,
                    },
                    card_size: (560.0, 560.0),
                    bar_edge: BarEdge::Top,
                    bar_thickness: 26.0,
                    gaps_out: 8.0,
                    monitor_size: (3840.0, 2160.0),
                    monitor_global_id: Some(7),
                    focus_prime_duration: FOCUS_PRIME_DURATION,
                }),
                false,
                Instant::now(),
            );
            coord.active_rect().expect("active rect")
        };

        let surface = LuauPanelSurface::new(
            Arc::new(Mutex::new(mgr)),
            Arc::new(NoopActionSink),
            Arc::clone(&popups),
        );
        let ctx = sample_context((3840.0, 2160.0), Some("omarchy.clock"));
        let (owner, card_rect, _, _) = surface
            .resolve_active_target(&ctx)
            .expect("resolved active target");
        assert_eq!(owner, "omarchy.clock");
        assert_eq!(card_rect, expected_rect);
        assert_eq!(card_rect.x, 1640.0);
        assert_eq!(card_rect.y, 34.0);

        // PanelCtx receives inner content width (560 - 28 - 2 * effective_border_width = 528
        // with the default 2px Hyprland panel border) so Luau panels never overflow.
        let expected_inner =
            panel_inner_bounds(560.0, 560.0, super::effective_panel_border_width(&ctx)).0;
        let expected_label = format!("w={expected_inner:.0}");
        let (_, node) = surface
            .render_active_panel_node(&ctx)
            .expect("rendered panel node");
        assert!(
            matches!(node, ViewNode::Text { ref text, .. } if text == &expected_label),
            "expected PanelCtx {expected_label}, got {node:?}"
        );
    }

    #[test]
    fn luau_panel_standalone_fallback_aligns_by_bar_layout_zone_on_4k() {
        let bridge = Arc::new(NoopHostBridge);
        let mgr = ExtensionManager::with_dirs(bridge, None, None);
        let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
        let surface =
            LuauPanelSurface::new(Arc::new(Mutex::new(mgr)), Arc::new(NoopActionSink), popups);

        let left_ctx = sample_context((3840.0, 2160.0), Some("omarchy.workspaces"));
        let (_, left_rect, _, _) = surface
            .resolve_active_target(&left_ctx)
            .expect("left fallback");
        assert_eq!(left_rect.x, 8.0);

        let center_ctx = sample_context((3840.0, 2160.0), Some("omarchy.clock"));
        let (_, center_rect, _, _) = surface
            .resolve_active_target(&center_ctx)
            .expect("center fallback");
        assert_eq!(center_rect.x, 1920.0 - 190.0); // default_width 380 centered on 3840

        let right_ctx = sample_context((3840.0, 2160.0), Some("omarchy.power"));
        let (_, right_rect, _, _) = surface
            .resolve_active_target(&right_ctx)
            .expect("right fallback");
        assert_eq!(right_rect.x, 3840.0 - 380.0 - 8.0);
    }

    #[test]
    fn luau_panel_height_budget_respects_vertical_and_bottom_bar_edges() {
        let bridge = Arc::new(NoopHostBridge);
        let mgr = Arc::new(Mutex::new(ExtensionManager::with_dirs(bridge, None, None)));
        let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
        let surface = LuauPanelSurface::new(
            Arc::clone(&mgr),
            Arc::new(NoopActionSink),
            Arc::clone(&popups),
        )
        .with_default_bounds(380.0, 720.0);

        // 1. Vertical Left bar on 1280x720: top-anchored panel must NOT subtract bar_thickness (28px)
        //    from vertical space -> gets full `720 - 8 - 8 = 704px` (not `676px`).
        {
            let mut coord = popups.lock().expect("lock");
            coord.request_popout(
                PopoutKind::KeyboardPanel(KeyboardPanelSpec {
                    owner_id: "omarchy.clock".to_owned(),
                    namespace: "runeshell-panel-omarchy.clock".to_owned(),
                    section: BarSection::Left,
                    anchor_rect: LogicalRect {
                        x: 0.0,
                        y: 12.0,
                        width: 28.0,
                        height: 40.0,
                    },
                    card_size: (380.0, 704.0),
                    bar_edge: BarEdge::Left,
                    bar_thickness: 28.0,
                    gaps_out: 8.0,
                    monitor_size: (1280.0, 720.0),
                    monitor_global_id: Some(7),
                    focus_prime_duration: FOCUS_PRIME_DURATION,
                }),
                false,
                Instant::now(),
            );
        }
        let vert_ctx = sample_context((1280.0, 720.0), Some("omarchy.clock"));
        let (_, vert_rect, vert_max_h, _) = surface
            .resolve_active_target(&vert_ctx)
            .expect("vertical active target");
        assert_eq!(vert_rect.x, 36.0);
        assert_eq!(vert_rect.y, 8.0);
        assert_eq!(vert_max_h, 704.0);

        // 2. Bottom bar on 3840x2160 with 560x560 clock panel (default_max_height=720 > 560):
        //    max_h MUST cap to 560 so `rect.y + max_h == 2160 - 26 - 8 = 2126` (never overlapping bottom bar!).
        {
            let mut coord = popups.lock().expect("lock");
            coord.request_popout(
                PopoutKind::KeyboardPanel(KeyboardPanelSpec {
                    owner_id: "omarchy.clock".to_owned(),
                    namespace: "runeshell-panel-omarchy.clock".to_owned(),
                    section: BarSection::Center,
                    anchor_rect: LogicalRect {
                        x: 1860.0,
                        y: 2134.0,
                        width: 120.0,
                        height: 26.0,
                    },
                    card_size: (560.0, 560.0),
                    bar_edge: BarEdge::Bottom,
                    bar_thickness: 26.0,
                    gaps_out: 8.0,
                    monitor_size: (3840.0, 2160.0),
                    monitor_global_id: Some(7),
                    focus_prime_duration: FOCUS_PRIME_DURATION,
                }),
                false,
                Instant::now(),
            );
        }
        let bot_ctx = sample_context((3840.0, 2160.0), Some("omarchy.clock"));
        let (_, bot_rect, bot_max_h, _) = surface
            .resolve_active_target(&bot_ctx)
            .expect("bottom active target");
        assert_eq!(bot_rect.y, 2160.0 - 26.0 - 8.0 - 560.0);
        assert_eq!(bot_max_h, 560.0);
        assert!(
            bot_rect.y + bot_max_h <= 2160.0 - 26.0 - 8.0,
            "bottom-bar panel must never extend over the bottom bar"
        );
    }

    #[test]
    fn luau_panel_live_syncs_panel_tooltips_and_isolates_from_bar_tooltips() {
        use runeshell_core::{TOOLTIP_INITIAL_DELAY, TooltipManager, TooltipRequest};

        let dir = tempfile::tempdir().expect("tempdir");
        let ext_dir = dir.path().join("omarchy.demo");
        std::fs::create_dir_all(&ext_dir).expect("mkdir");
        std::fs::write(
            ext_dir.join("manifest.toml"),
            r#"
id = "omarchy.demo"
name = "Demo"
version = "1.0.0"
kinds = ["bar-widget", "panel"]
"#,
        )
        .expect("write manifest");
        std::fs::write(
            ext_dir.join("init.luau"),
            r#"
local M = {}
function M.init(_ctx)
    return { mode = "paused" }
end
function M.on_action(state, action_id, _payload)
    if action_id == "toggle" then
        state.mode = if state.mode == "paused" then "playing" else "paused"
    end
end
function M.render_panel(state, _panel_ctx)
    return ui.col({ tooltip = "Panel root (" .. state.mode .. ")" }, {
        ui.button({
            key = "mode_btn",
            label = state.mode,
            tooltip = "Playback: " .. state.mode,
        }),
    })
end
return M
"#,
        )
        .expect("write init.luau");

        let bridge = Arc::new(NoopHostBridge);
        let mut mgr = ExtensionManager::with_dirs(bridge, Some(dir.path().to_path_buf()), None);
        let errs = mgr.discover_and_load();
        assert!(errs.is_empty(), "load errors: {errs:?}");
        let extensions = Arc::new(Mutex::new(mgr));

        let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
        let tooltips = Arc::new(TooltipManager::headless());
        let tt_for_panel = Arc::clone(&tooltips);
        let surface = LuauPanelSurface::new(
            Arc::clone(&extensions),
            Arc::new(NoopActionSink),
            Arc::clone(&popups),
        )
        .with_monitor_tooltip_sync(move |mon_gid, updates| {
            let _ = tt_for_panel.sync_owner_texts_for_surface(mon_gid, true, updates);
        });

        let ctx = sample_context((1920.0, 1080.0), Some("omarchy.demo"));
        let t0 = Instant::now();

        // 1. Hovering a panel control ("omarchy.demo:mode_btn") updates live on re-render.
        let _ = tooltips.hover_enter(
            TooltipRequest {
                owner_id: "omarchy.demo:mode_btn".to_owned(),
                text: "Playback: paused".to_owned(),
                anchor_rect: LogicalRect {
                    x: 900.0,
                    y: 200.0,
                    width: 80.0,
                    height: 30.0,
                },
                bar_edge: BarEdge::Top,
                bar_exclusive_zone: 30.0,
                is_panel: true,
                monitor_size: (1920.0, 1080.0),
                monitor_global_id: Some(7),
            },
            t0,
        );
        let _ = tooltips.tick(t0 + TOOLTIP_INITIAL_DELAY);

        extensions
            .lock()
            .expect("lock")
            .on_action("omarchy.demo", "toggle", serde_json::Value::Null)
            .expect("toggle action");
        let _ = surface.compose_panel_el(&ctx);

        assert_eq!(
            tooltips
                .pending_or_visible_request()
                .as_ref()
                .map(|r| r.text.as_str()),
            Some("Playback: playing")
        );

        // 2. A bar tooltip sharing auto-generated root key `"omarchy.demo:n0"` MUST NOT be
        //    overwritten by the panel's own `"omarchy.demo:n0"` root tooltip!
        let _ = tooltips.hover_enter(
            TooltipRequest {
                owner_id: "omarchy.demo:n0".to_owned(),
                text: "Bar widget tooltip".to_owned(),
                anchor_rect: LogicalRect {
                    x: 900.0,
                    y: 0.0,
                    width: 30.0,
                    height: 30.0,
                },
                bar_edge: BarEdge::Top,
                bar_exclusive_zone: 30.0,
                is_panel: false,
                monitor_size: (1920.0, 1080.0),
                monitor_global_id: Some(7),
            },
            t0 + TOOLTIP_INITIAL_DELAY,
        );
        let _ = surface.compose_panel_el(&ctx);
        assert_eq!(
            tooltips
                .pending_or_visible_request()
                .as_ref()
                .map(|r| r.text.as_str()),
            Some("Bar widget tooltip")
        );
    }
}
