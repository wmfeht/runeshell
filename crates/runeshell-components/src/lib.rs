//! Desktop shell chrome, 5-zone bar composer, shared panel UI primitives, Luau `ViewNode` IR
//! renderer, and built-in/Luau-driven shell components built with `runeshell-core`,
//! `runeshell-luau`, `rune`, and `strata-kit`.

pub mod bar_chrome;
pub mod luau_bar;
pub mod luau_modal;
pub mod luau_panel;
pub mod luau_renderer;
pub mod notifications_overlay;
pub mod panel_ui;
pub mod quick_panel;
pub mod status_bar;

#[cfg(test)]
mod luau_tests;
#[cfg(test)]
mod tests;

pub use bar_chrome::{
    BarBackgroundMode, BarChromePalette, BarGlyph, BarIconButtonSpec, BarMetrics, BarSlotKind,
    FiveZoneBarOptions, FiveZoneGeometry, FiveZoneSizes, FiveZoneSlots, NERD_FONT_FAMILY,
    OMARCHY_ICON_FONT_FAMILY, ZoneSpan, bar_icon_button, bar_icon_button_el, compose_five_zone_bar,
    compute_five_zone_geometry, nerd_font_family, optical_glyph,
};
pub use luau_bar::{
    LUAU_STATUS_BAR_ID, LuauStatusBar, RenderedBarZones, TRAY_DRAWER_SLOT_KEY, TRAY_EXTENSION_ID,
    bar_background_to_mode, bar_position_to_edge,
};
pub use luau_modal::{LUAU_MODAL_ID, LuauModalSurface, MODAL_SCALED_IMAGE_LRU_CAP};
pub use luau_panel::{LUAU_HUD_ID, LUAU_PANEL_ID, LuauHudSurface, LuauPanelSurface};
pub use luau_renderer::{
    CanvasLayerKind, DEFAULT_SCALED_IMAGE_LRU_CAP, DEFAULT_WHEEL_STEP_THRESHOLD,
    ExtensionActionSink, LuauActionSink, MAX_SCALED_DECODE_PT, MAX_SCALED_DECODE_PX,
    NoopActionSink, RenderViewCtx, ScaledImagePool, ScaledImageStatus, WheelAccumulator,
    build_canvas_shape, build_marquee_loop_spec, describe_key, key_event_to_json,
    key_event_to_json_with_repeat, merge_event_payload, parse_hex_color, partition_canvas_layers,
    render_view_node, resolve_color, resolve_font_family, resolve_named_icon, resolve_spring_spec,
    scaled_image_pool_for_cache, select_marquee_dwell_curve, snap_slider_value,
};
pub use notifications_overlay::{
    DispatcherNotificationCallbacks, MAX_EXPANDED_DECK_VISIBLE, MAX_NOTIFICATION_DECODE_PX,
    NOTIFICATION_CENTER_EXTENSION_ID, NOTIFICATION_IMAGE_POOL_CAP, NOTIFICATION_TOAST_NAMESPACE,
    NOTIFICATION_TOAST_SURFACE_ID, NoopNotificationCallbacks, NotificationImageKey,
    NotificationImagePool, NotificationImageStatus, NotificationToastCallbacks,
    NotificationToastHooks, NotificationToastMargins, NotificationToastSurface,
    ServiceNotificationCallbacks, ToastDeckEntry, ToastDisplayPlan, compute_toast_margins,
    deck_key_for_toast, format_relative_time, plan_toast_display, unpremultiply_rgba_to_straight,
    visible_actions_for_toast,
};
pub use panel_ui::{
    ActionTone, MenuRowSpec, PanelSliderSpec, SegmentOption, menu_row, normalize_slider_position,
    panel_action_button, panel_card_frame, panel_card_frame_with_effects, panel_hero,
    panel_section_header, panel_separator, panel_slider, segmented_control, toggle_switch,
};
pub use quick_panel::{QUICK_PANEL_ID, QuickPanel};
pub use status_bar::{BAR_HEIGHT, STATUS_BAR_ID, StatusBar};
