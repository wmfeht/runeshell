//! Standalone fullscreen Luau modal surface ([`LuauModalSurface`]) hosting
//! [`runeshell_luau::ExtensionKind::Modal`] extensions such as the Theme Picker and Background
//! Picker.
//!
//! Renders a fullscreen `menu_backdrop_dim` scrim, optional outside-click dismissal, placement
//! framing (`Center`, `BottomDock`, `TopDock`, `Fullscreen`), optional Strata card chrome, and
//! direct first-class keyboard routing via [`ExtensionManager::on_modal_key`].

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use rune::{Cx, El, ImageCache, Key, KeyEvent, KeyPolicy, OverlayInput, OverlayLevel, Tx, col, el};
use runeshell_core::{
    ActiveModal, ActiveModalState, LUAU_MODAL_SURFACE_ID, LogicalRect, ShellAction, ShellComponent,
    ShellDispatcher, SurfaceContext, SurfaceHost, SurfacePlacement, SurfaceSpec,
};
use runeshell_luau::{ExtensionManager, ModalChrome, ModalCtx, ModalPlacement, ViewNode};
use runeshell_services::{HyprlandBorder, hyprland_border_overlay};

use crate::bar_chrome::BarMetrics;
use crate::luau_bar::{TooltipSyncCallback, bar_position_to_edge, collect_view_node_tooltips};
use crate::luau_renderer::{
    LuauActionSink, RenderViewCtx, ScaledImagePool, WheelAccumulator, alloc_scrollbar_pool_id,
    default_image_cache, drop_scrollbar_pool, key_event_to_json_with_repeat, render_view_node,
    sync_scrollbar_pool_owner,
};
use crate::panel_ui::panel_card_frame_with_effects;

/// Stable surface & IPC ID for the standalone fullscreen Luau modal overlay surface.
pub const LUAU_MODAL_ID: &str = LUAU_MODAL_SURFACE_ID;
/// Dedicated LRU handle cap for modal raster decodes (covers 50+ clipboard thumbnails + preview
/// without LRU eviction thrashing; cleared automatically when the modal closes or drops).
pub const MODAL_SCALED_IMAGE_LRU_CAP: usize = 64;

const MODAL_DOCK_MARGIN: f32 = 24.0;

/// Fullscreen Rune [`ShellComponent`] rendering whichever [`runeshell_luau::ExtensionKind::Modal`]
/// extension is currently active in [`ActiveModalState`].
pub struct LuauModalSurface {
    surface_id: &'static str,
    extensions: Arc<Mutex<ExtensionManager>>,
    sink: Arc<dyn LuauActionSink>,
    active_modal: ActiveModalState,
    layout_rects: Arc<Mutex<HashMap<String, LogicalRect>>>,
    wheel_accum: Arc<Mutex<HashMap<String, WheelAccumulator>>>,
    image_cache: Arc<ImageCache>,
    scaled_image_pool: Arc<ScaledImagePool>,
    tooltip_sync: Option<TooltipSyncCallback>,
    scrollbar_pool_id: u64,
}

impl Drop for LuauModalSurface {
    fn drop(&mut self) {
        self.scaled_image_pool.clear();
        drop_scrollbar_pool(self.scrollbar_pool_id);
    }
}

impl LuauModalSurface {
    /// Creates a new [`LuauModalSurface`] coordinated with `active_modal`.
    #[must_use]
    pub fn new(
        extensions: Arc<Mutex<ExtensionManager>>,
        sink: Arc<dyn LuauActionSink>,
        active_modal: ActiveModalState,
    ) -> Self {
        let image_cache = default_image_cache();
        let scaled_image_pool =
            Arc::new(ScaledImagePool::with_capacity(MODAL_SCALED_IMAGE_LRU_CAP));
        Self {
            surface_id: LUAU_MODAL_ID,
            extensions,
            sink,
            active_modal,
            layout_rects: Arc::new(Mutex::new(HashMap::new())),
            wheel_accum: Arc::new(Mutex::new(HashMap::new())),
            image_cache,
            scaled_image_pool,
            tooltip_sync: None,
            scrollbar_pool_id: alloc_scrollbar_pool_id(),
        }
    }

    /// Replaces the persistent [`ImageCache`] while preserving this modal's dedicated
    /// [`ScaledImagePool`] so modal wallpaper decodes stay isolated from bar/panel icons.
    #[must_use]
    pub fn with_image_cache(mut self, image_cache: Arc<ImageCache>) -> Self {
        self.image_cache = image_cache;
        self
    }

    /// Replaces the bounded [`ScaledImagePool`] backing raster wallpaper/preview decodes.
    #[must_use]
    pub fn with_scaled_image_pool(mut self, pool: Arc<ScaledImagePool>) -> Self {
        self.scaled_image_pool = pool;
        self
    }

    /// Drops all retained raster handles in this modal's dedicated [`ScaledImagePool`].
    pub fn clear_image_pool(&self) {
        self.scaled_image_pool.clear();
    }

    /// Returns a shared handle to the persistent [`ImageCache`] attached to this surface.
    #[must_use]
    pub fn image_cache(&self) -> Arc<ImageCache> {
        Arc::clone(&self.image_cache)
    }

    /// Returns a shared handle to the bounded [`ScaledImagePool`] attached to this surface.
    #[must_use]
    pub fn scaled_image_pool(&self) -> Arc<ScaledImagePool> {
        Arc::clone(&self.scaled_image_pool)
    }

    /// Returns a shared handle to the coordinated [`ActiveModalState`].
    #[must_use]
    pub fn active_modal_state(&self) -> ActiveModalState {
        Arc::clone(&self.active_modal)
    }

    /// Attaches a monitor-aware tooltip synchronization callback for rendered modal nodes.
    #[must_use]
    pub fn with_monitor_tooltip_sync(
        mut self,
        hook: impl Fn(Option<u32>, &[(String, String)]) + Send + Sync + 'static,
    ) -> Self {
        self.tooltip_sync = Some(Arc::new(hook));
        self
    }

    /// Overrides the surface ID (default: [`LUAU_MODAL_ID`]).
    #[must_use]
    pub const fn with_surface_id(mut self, id: &'static str) -> Self {
        self.surface_id = id;
        self
    }

    /// Builds the [`ModalCtx`] passed to `render_modal` for `active` on `ctx`.
    #[must_use]
    pub fn build_modal_ctx(&self, ctx: &SurfaceContext, active: &ActiveModal) -> ModalCtx {
        let mon_w = ctx.monitor_width();
        let mon_h = ctx.monitor_height();
        let scale = ctx
            .monitor_name
            .as_deref()
            .and_then(|name| {
                ctx.snapshot
                    .hyprland
                    .monitors
                    .iter()
                    .find(|m| m.name == name)
                    .map(|m| m.scale)
            })
            .filter(|s| s.is_finite() && *s > 0.0)
            .unwrap_or(1.0);
        let corner_radius = if ctx.snapshot.geometry.corner_radius.is_finite() {
            ctx.snapshot.geometry.corner_radius.max(0.0)
        } else {
            0.0
        };
        ModalCtx {
            monitor_name: active
                .monitor_name
                .clone()
                .or_else(|| ctx.monitor_name.clone())
                .unwrap_or_else(|| "primary".to_owned()),
            monitor_width: mon_w.round().max(1.0) as u32,
            monitor_height: mon_h.round().max(1.0) as u32,
            scale: f64::from(scale),
            font_scale: ctx.snapshot.style.font_scale(),
            corner_radius,
            reduce_motion: !ctx.snapshot.geometry.animations_enabled,
            is_light: ctx.snapshot.theme.is_light,
            open_generation: active.open_generation,
            args: active.args.clone(),
        }
    }

    /// Evaluates the currently active modal extension's `render_modal(state, modal_ctx)` hook.
    #[must_use]
    pub fn render_active_modal_node(
        &self,
        ctx: &SurfaceContext,
    ) -> Option<(ActiveModal, ViewNode)> {
        let active = self
            .active_modal
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()?;
        let modal_ctx = self.build_modal_ctx(ctx, &active);
        let node = {
            let mut mgr = self
                .extensions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            mgr.render_modal(&active.ext_id, &modal_ctx)
        }?;
        Some((active, node))
    }

    /// Lowers the active modal's `ViewNode` inside a fullscreen `menu_backdrop_dim` scrim and
    /// placement container.
    #[must_use]
    pub fn compose_modal_el(&self, ctx: &SurfaceContext) -> El {
        let mon_w = ctx.monitor_width();
        let mon_h = ctx.monitor_height();
        let Some((active, view_node)) = self.render_active_modal_node(ctx) else {
            self.scaled_image_pool.clear();
            sync_scrollbar_pool_owner(self.scrollbar_pool_id, None);
            return el().key("luau-modal-empty").size(mon_w, mon_h);
        };

        sync_scrollbar_pool_owner(self.scrollbar_pool_id, Some(&active.ext_id));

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
        )
        .with_scaled_image_pool(Arc::clone(&self.scaled_image_pool));
        render_ctx.scrollbar_pool_id = Some(self.scrollbar_pool_id);

        if let Some(sync) = &self.tooltip_sync {
            let mut tooltip_updates = Vec::new();
            collect_view_node_tooltips(
                &view_node,
                &active.ext_id,
                &render_ctx.slot_nodes,
                &mut tooltip_updates,
            );
            if !tooltip_updates.is_empty() {
                sync(
                    active.monitor_global_id.or(ctx.monitor_global_id),
                    &tooltip_updates,
                );
            }
        }

        let body_el = render_view_node(&view_node, &active.ext_id, &render_ctx, look, &self.sink);

        let max_w = (mon_w * active.spec.max_width_fraction.clamp(0.1, 1.0))
            .max(200.0)
            .min(mon_w);
        let max_h = (mon_h * active.spec.max_height_fraction.clamp(0.1, 1.0))
            .max(160.0)
            .min(mon_h);
        let target_w = active
            .spec
            .width
            .filter(|v| v.is_finite() && *v > 0.0)
            .map(|w| w.min(max_w));
        let target_h = active
            .spec
            .height
            .filter(|v| v.is_finite() && *v > 0.0)
            .map(|h| h.min(max_h));
        let corner_radius = if ctx.snapshot.geometry.corner_radius.is_finite() {
            ctx.snapshot.geometry.corner_radius.max(0.0)
        } else {
            0.0
        };

        let content = match active.spec.chrome {
            ModalChrome::Card => {
                let is_fullscreen = active.spec.placement == ModalPlacement::Fullscreen;
                let card_w = if is_fullscreen {
                    mon_w
                } else {
                    target_w.unwrap_or_else(|| (mon_w * 0.6).min(max_w))
                };
                let card_h_opt = if is_fullscreen { Some(mon_h) } else { target_h };
                let use_gradient_overlay = ctx.snapshot.theme.effects.panel_border
                    && card_h_opt.is_some()
                    && ctx
                        .snapshot
                        .theme
                        .hyprland_border
                        .as_ref()
                        .is_some_and(HyprlandBorder::is_gradient);
                let mut card_effects = ctx.snapshot.theme.effects;
                if use_gradient_overlay {
                    // Avoid double-drawing a solid border beneath the gradient overlay while
                    // preserving `glow` and `shadow` effects identically to `luau_renderer.rs`.
                    card_effects.panel_border = false;
                }
                let mut card = panel_card_frame_with_effects(
                    &format!("luau-modal-card-{}", active.ext_id),
                    &active.ext_id,
                    card_w,
                    corner_radius,
                    if use_gradient_overlay { 0.0 } else { 1.0 },
                    look,
                    Some(&card_effects),
                    [body_el],
                )
                .on_background_press(|_: &mut SurfaceHost| {});
                if is_fullscreen {
                    card = card.size(mon_w, mon_h);
                } else {
                    card = card.max_w(max_w).max_h(max_h);
                    if let Some(h) = target_h {
                        card = card.h(h);
                    }
                }
                if use_gradient_overlay
                    && let (Some(hb), Some(ch)) =
                        (ctx.snapshot.theme.hyprland_border.as_ref(), card_h_opt)
                {
                    card = card.child(hyprland_border_overlay(
                        &format!("luau-modal-card-{}-hypr-border", active.ext_id),
                        hb,
                        card_w,
                        ch,
                        corner_radius,
                    ));
                }
                card
            }
            ModalChrome::Frameless => {
                let mut frame = el()
                    .key(format!("luau-modal-content-{}", active.ext_id))
                    .role("dialog")
                    .label(&active.ext_id);
                if active.spec.placement == ModalPlacement::Fullscreen {
                    frame = frame.size(mon_w, mon_h);
                } else {
                    frame = frame
                        .max_w(max_w)
                        .max_h(max_h)
                        .on_background_press(|_: &mut SurfaceHost| {});
                    if let Some(w) = target_w {
                        frame = frame.w(w);
                    }
                    if let Some(h) = target_h {
                        frame = frame.h(h);
                    }
                }
                frame.child(body_el)
            }
        };

        let scrim_alpha = if active.spec.backdrop_dim {
            f32::from(ctx.snapshot.theme.menu_backdrop_dim.min(100)) / 100.0
        } else {
            0.0
        };
        let scrim_color = look.kit.c.bg_deep.alpha(scrim_alpha);

        let mut scrim = col()
            .key(format!("luau-modal-scrim-{}", active.ext_id))
            .w_full()
            .h_full()
            .fill(scrim_color);

        if active.spec.dismiss_on_outside_click {
            let active_slot = Arc::clone(&self.active_modal);
            let extensions = Arc::clone(&self.extensions);
            let scaled_image_pool = Arc::clone(&self.scaled_image_pool);
            let scrollbar_pool_id = self.scrollbar_pool_id;
            let expected_id = active.ext_id.clone();
            scrim = scrim.on_background_press(move |host: &mut SurfaceHost| {
                let closed_id = {
                    let mut guard = active_slot
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if guard.as_ref().is_some_and(|m| m.ext_id == expected_id) {
                        guard.take().map(|m| m.ext_id)
                    } else {
                        None
                    }
                };
                if let Some(ext_id) = closed_id {
                    scaled_image_pool.clear();
                    sync_scrollbar_pool_owner(scrollbar_pool_id, None);
                    {
                        let mut mgr = extensions
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        mgr.on_modal_close(&ext_id, "outside-click");
                    }
                    host.dispatch(ShellAction::CloseModal {
                        modal_id: Some(ext_id),
                        reason: Some("outside-click".to_owned()),
                    });
                }
            });
        }

        scrim = match active.spec.placement {
            ModalPlacement::Center => scrim.items_center().justify_center(),
            ModalPlacement::BottomDock => scrim.items_center().justify_end().pb(MODAL_DOCK_MARGIN),
            ModalPlacement::TopDock => scrim.items_center().justify_start().pt(MODAL_DOCK_MARGIN),
            ModalPlacement::Fullscreen => scrim,
        };

        scrim.child(content)
    }

    /// Processes a keyboard event for the currently active modal without requiring a Rune `Tx`
    /// (`repeat` defaults to `false`; prefer [`Self::handle_key_event_with_repeat`] when a Rune
    /// [`Tx`] is available).
    pub fn handle_key_event(&mut self, key: &KeyEvent, dispatcher: &ShellDispatcher) -> bool {
        self.handle_key_event_with_repeat(key, false, dispatcher)
    }

    /// Processes a keyboard event and `repeat` flag (`tx.key_repeat()`) for the currently active
    /// modal.
    pub fn handle_key_event_with_repeat(
        &mut self,
        key: &KeyEvent,
        repeat: bool,
        dispatcher: &ShellDispatcher,
    ) -> bool {
        let Some(active) = self
            .active_modal
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
        else {
            return false;
        };

        let event_json = key_event_to_json_with_repeat(key, repeat);
        let consumed = {
            let mut mgr = self
                .extensions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            mgr.on_modal_key(&active.ext_id, event_json)
        };
        if consumed {
            return true;
        }

        if key.key == Key::Escape && active.spec.dismiss_on_escape {
            let closed_id = {
                let mut guard = self
                    .active_modal
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if guard.as_ref().is_some_and(|m| m.ext_id == active.ext_id) {
                    guard.take().map(|m| m.ext_id)
                } else {
                    None
                }
            };
            if let Some(ext_id) = closed_id {
                self.clear_image_pool();
                sync_scrollbar_pool_owner(self.scrollbar_pool_id, None);
                {
                    let mut mgr = self
                        .extensions
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    mgr.on_modal_close(&ext_id, "escape");
                }
                dispatcher.dispatch(ShellAction::CloseModal {
                    modal_id: Some(ext_id),
                    reason: Some("escape".to_owned()),
                });
            }
            return true;
        }

        false
    }
}

impl ShellComponent for LuauModalSurface {
    fn spec(&self) -> SurfaceSpec {
        SurfaceSpec {
            id: self.surface_id,
            namespace: "runeshell-modal",
            placement: SurfacePlacement::FullScreen,
            level: OverlayLevel::AboveStatus,
            keys: KeyPolicy::Exclusive,
            input: OverlayInput::All,
            visible_on_start: false,
            fit_height: false,
        }
    }

    fn view(&self, ctx: &SurfaceContext, _cx: &mut Cx<SurfaceHost>) -> El {
        self.compose_modal_el(ctx)
    }

    fn on_hide(&mut self) {
        self.clear_image_pool();
        sync_scrollbar_pool_owner(self.scrollbar_pool_id, None);
    }

    fn on_key(
        &mut self,
        _ctx: &SurfaceContext,
        key: &KeyEvent,
        tx: &mut Tx,
        dispatcher: &ShellDispatcher,
    ) -> bool {
        self.handle_key_event_with_repeat(key, tx.key_repeat(), dispatcher)
    }
}
