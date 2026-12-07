//! Strata-inspired design system, settings persistence, and icon catalogs for the standalone Omarchy start menu.

pub mod border_el;
pub mod color;
pub mod entry_icon;
pub mod hyprland;
pub mod icons;
pub mod look;
pub mod omarchy;
pub mod presets;
pub mod scrollbar;
pub mod settings;

pub use border_el::hyprland_border_overlay;
pub use hyprland::{
    HyprlandBorder, LiveHyprlandBorder, MAX_HYPRLAND_BORDER_WIDTH, MIN_HYPRLAND_BORDER_WIDTH,
    parse_hyprland_color, read_live_hyprland_border_raw,
};
pub use icons::{AppIconSpec, IconName, IconSet, IconStrokeContext};
pub use look::{FileIconColors, Glow, LiveThemeSnapshot, Look, SurfaceEffects};
pub use omarchy::{OmarchyTheme, OmarchyVariant, PaletteColors, read_live_omarchy_raw};
pub use presets::{
    AtmosphereArchetype, AtmosphereOverrides, GlowColorSpec, OMARCHY_PRESETS, PresetNamespace,
    ResolvedAtmosphere, STRATA_PRESETS, ThemeAtmospherePreset, adaptive_fallback,
    resolve_effective_atmosphere, resolve_theme_preset,
};
pub use scrollbar::{ScrollBar, ScrollBarLook, ScrollBarMode, bounded_scroll_with_bar};
pub use settings::{
    CornerRoundness, DEFAULT_BACKGROUND_TRANSPARENCY, DEFAULT_GLOW_BLUR, DEFAULT_GLOW_OFFSET_X,
    DEFAULT_GLOW_OFFSET_Y, DEFAULT_GLOW_SPREAD, DEFAULT_MENU_BACKDROP_DIM,
    DEFAULT_RAISED_SURFACE_TRANSPARENCY, DEFAULT_SCROLLBAR_HOVER_WIDTH, DEFAULT_SHADOW_BLUR,
    DEFAULT_SHADOW_OFFSET_X, DEFAULT_SHADOW_OFFSET_Y, DEFAULT_SHADOW_SPREAD,
    DEFAULT_UNFOCUSED_TRANSPARENCY_MULTIPLIER, LauncherLayout, LauncherSettings, MAX_EFFECT_BLUR,
    MAX_EFFECT_OFFSET, MAX_EFFECT_SPREAD, MAX_MENU_BACKDROP_DIM, MAX_SCROLLBAR_HOVER_WIDTH,
    MAX_SURFACE_TRANSPARENCY, MAX_UNFOCUSED_TRANSPARENCY_MULTIPLIER, MIN_EFFECT_BLUR,
    MIN_EFFECT_OFFSET, MIN_EFFECT_SPREAD, MIN_MENU_BACKDROP_DIM, MIN_SCROLLBAR_HOVER_WIDTH,
    MIN_SURFACE_TRANSPARENCY, MIN_UNFOCUSED_TRANSPARENCY_MULTIPLIER, PinnedLayout,
    ScrollbarHoverWidth, ThemeMode, TransparencySettings, UNFOCUSED_TRANSPARENCY_MULTIPLIER_STEP,
    normalized_effect_blur, normalized_effect_offset, normalized_effect_spread,
    normalized_font_family, normalized_menu_backdrop_dim, normalized_surface_transparency,
    normalized_unfocused_multiplier,
};
pub use strata_kit::fonts::FONTS as BUNDLED_FONTS;
pub use strata_kit::look::Families;
pub use strata_kit::theme::{Theme as BundledTheme, bundled as bundled_themes, bundled_theme};
pub use strata_kit::transparency::Transparency;
pub use strata_kit::typography::{font_choices, font_label_matches, gtk_line, hinted};

/// Default UI and monospace font family stack matching Omarchy's JetBrainsMono Nerd Font.
pub const FONT_FAMILY: &str = "JetBrainsMono Nerd Font";

/// `(sans, mono)` tuple passed into Rune's `AppSpec::families`.
pub const FAMILIES: (&str, &str) = (FONT_FAMILY, FONT_FAMILY);

/// Default UI and monospace font families as a [`Families`] pair.
#[must_use]
pub fn default_families() -> Families {
    Families::new(FAMILIES.0, FAMILIES.1)
}
