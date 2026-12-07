//! Strata-inspired design system, settings persistence, and icon catalogs for the standalone Omarchy start menu.

pub mod color;
pub mod entry_icon;
pub mod hyprland;
pub mod icons;
pub mod look;
pub mod omarchy;
pub mod settings;

pub use hyprland::{
    HyprlandBorder, LiveHyprlandBorder, MAX_HYPRLAND_BORDER_WIDTH, MIN_HYPRLAND_BORDER_WIDTH,
    parse_hyprland_color, read_live_hyprland_border_raw,
};
pub use icons::{AppIconSpec, IconName, IconSet, IconStrokeContext};
pub use look::{FileIconColors, LiveThemeSnapshot, Look};
pub use omarchy::{OmarchyTheme, OmarchyVariant, PaletteColors, read_live_omarchy_raw};
pub use settings::{
    CornerRoundness, DEFAULT_BACKGROUND_TRANSPARENCY, DEFAULT_RAISED_SURFACE_TRANSPARENCY,
    DEFAULT_UNFOCUSED_TRANSPARENCY_MULTIPLIER, LauncherLayout, LauncherSettings,
    MAX_SURFACE_TRANSPARENCY, MAX_UNFOCUSED_TRANSPARENCY_MULTIPLIER, MIN_SURFACE_TRANSPARENCY,
    MIN_UNFOCUSED_TRANSPARENCY_MULTIPLIER, PinnedLayout, ThemeMode, TransparencySettings,
    UNFOCUSED_TRANSPARENCY_MULTIPLIER_STEP, normalized_font_family,
    normalized_surface_transparency, normalized_unfocused_multiplier,
};
pub use strata_kit::fonts::FONTS as BUNDLED_FONTS;
pub use strata_kit::look::Families;
pub use strata_kit::theme::{Theme as BundledTheme, bundled as bundled_themes, bundled_theme};
pub use strata_kit::transparency::Transparency;
pub use strata_kit::typography::{font_choices, font_label_matches};

/// Default UI and monospace font family stack matching Omarchy's JetBrainsMono Nerd Font.
pub const FONT_FAMILY: &str = "JetBrainsMono Nerd Font";

/// `(sans, mono)` tuple passed into Rune's `AppSpec::families`.
pub const FAMILIES: (&str, &str) = (FONT_FAMILY, FONT_FAMILY);

/// Default UI and monospace font families as a [`Families`] pair.
#[must_use]
pub fn default_families() -> Families {
    Families::new(FAMILIES.0, FAMILIES.1)
}
