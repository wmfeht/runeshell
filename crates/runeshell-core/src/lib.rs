//! Core shell runtime, declarative surface specifications, and multi-overlay Wayland host
//! built on top of `rune` (`wgpu` + `zwlr_layer_shell_v1`) and `strata-kit`.

pub mod background_layer;
pub mod cutout;
pub mod exclusive_zone;
pub mod fonts;
pub mod host;
pub mod luau_host;
pub mod omarchy_compat;
pub mod overlay_host;
pub mod preview;
pub mod session_lock;
pub mod settings_host;
pub mod surface;

#[cfg(test)]
mod tests;

pub use background_layer::{
    BACKGROUND_LAYER_NAMESPACE, BackgroundCommand, BackgroundLayerManager, DEFAULT_FALLBACK_RGB,
    MAX_DECODE_ALLOC_BYTES, MAX_DECODE_DIMENSION, MAX_TARGET_DIMENSION, blend_xrgb8888,
    compute_cover_crop_rect, decode_image_bounded, decode_image_bytes_bounded,
    render_cover_argb8888, render_path_or_fallback_xrgb8888, render_solid_xrgb8888,
};
pub use cutout::{DEFAULT_CUTOUTS_PATH, DisplayCutouts, NotchSpec};
pub use exclusive_zone::{
    ExclusiveZoneManager, OutputChangeEvent, OutputInfo, StrutLayerGeometry,
    compute_output_logical_size, is_rotated_90_or_270, strut_layer_geometry,
};
pub use fonts::{
    DEFAULT_NERD_FONT_FAMILY, FontCandidate, OMARCHY_ICON_FONT_FAMILY, ShellFonts,
    active_nerd_font_family, build_shell_family_lists, is_nerd_family_name, is_nerd_font_candidate,
    parse_fc_output, rank_nerd_font_candidates, scan_nerd_font_dirs, select_best_nerd_font,
    select_registered_family, shell_fonts,
};
pub use host::{
    BarComponentFactory, LAUNCHER_SURFACE_ID, NOTIFICATION_CENTER_EXTENSION_ID,
    NOTIFICATION_TOAST_SURFACE_ID, ShellController, ShellHost, bar_off_state_path,
    convert_hyprland_clients_to_open_windows, effective_bar_input, effective_bar_input_with_bleed,
    hyprland_border_from_geometry, is_bar_off_at, merge_configure_size, set_bar_off_at,
};
pub use luau_host::{
    EXTENSION_EVENT_SLICES, ExtensionEventGuard, ExtensionHotReloadGuard, LUAU_HUD_SURFACE_ID,
    LUAU_MODAL_SURFACE_ID, LUAU_PANEL_SURFACE_ID, RealHostBridge, detect_local_iana_zone,
    discover_xdg_paths, dispatch_tz_query, read_merged_extension_config,
    spawn_extension_hot_reload, theme_tokens_from_snapshot, wire_service_events_to_bridge,
    wire_service_events_to_extensions,
};
pub use omarchy_compat::{
    BackgroundThemeTransitionRequest, ImageSelectorOpenRequest, ImageSelectorPreloadRequest,
    LEGACY_EXTENSION_ALIASES, OmarchyCompatBackend, OmarchyCompatRouter, START_MENU_APPS_PAYLOAD,
    dispatch_omarchy_compat, find_bar_layout_entry, is_plugin_disabled_aliased,
    legacy_extension_alias, resolve_canonical_extension_id,
};
pub use overlay_host::{
    ActivePopout, BackdropClickOutcome, BarAnchorRegistry, BarHitTarget, BarSection,
    BarWidgetAnchor, DismissBackdropHandle, FOCUS_PRIME_DURATION, FocusPrimePhase,
    HudOverlayHandle, HudOverlaySpec, KeyboardPanelSpec, LogicalRect, PopoutKind, PopoutTransition,
    PopupCardSpec, PopupCoordinator, TOOLTIP_BORDER_WIDTH, TOOLTIP_INITIAL_DELAY,
    TOOLTIP_OFFSET_PX, TOOLTIP_PAD_X, TOOLTIP_PAD_Y, TOOLTIP_WARM_WINDOW,
    TOOLTIP_WATCHDOG_INTERVAL, TooltipCommand, TooltipManager, TooltipPhase, TooltipRequest,
    TooltipStateMachine, bar_surface_origin, bar_surface_origin_with_bleed, bar_zone_to_section,
    compute_popup_rect, compute_tooltip_rect, display_target_for_output, estimate_tooltip_size,
    fallback_anchor_for_section, is_point_in_bar_strip, keyboard_panel_backdrop,
    translate_bar_rect_to_monitor, translate_bar_rect_to_monitor_with_bleed,
};
pub use session_lock::{
    LockAuthOutcome, LockFontEngine, LockOutputRecord, LockPhase, LockRenderParams,
    LockRequestReply, LockRuntimeConfig, LockScreenRenderer, LockStateMachine, LockStatusSnapshot,
    LockThemePalette, MAX_DISPLAYED_PASSWORD_DOTS, MAX_PASSWORD_CHARS, MAX_TARGET_RENDER_DIM,
    MAX_WALLPAPER_DECODE_ALLOC, MAX_WALLPAPER_DIM, MAX_WALLPAPER_FILE_BYTES, NativeSessionLocker,
    WallpaperBackdrop, render_lock_frame_xrgb8888, resolve_default_wallpaper_path,
    rgba_to_xrgb8888,
};
pub use settings_host::{
    RuntimeShellSettings, ShellControllerSettingsHost, convert_luau_extension_summary,
    load_monitor_workspace_blocks, parse_monitor_workspace_blocks,
};
pub use surface::{
    ActiveModal, ActiveModalState, BarBleedInsets, BarEdge, ShellAction, ShellComponent,
    ShellDispatcher, ShellPrefs, SurfaceContext, SurfaceHost, SurfacePlacement, SurfaceSpec,
    SurfaceSummary, compute_bar_bleed_insets, monitor_logical_size, monitor_logical_width,
};

/// Wayland `app_id` registered for the shell daemon and preview host.
pub const APP_ID: &str = "org.runeshell.Shell";
