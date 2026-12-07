//! Persistent launcher appearance, corner roundness, and transparency settings.
//!
//! Settings are stored in `$XDG_CONFIG_HOME/omarchy-startmenu/settings.toml` (default
//! `~/.config/omarchy-startmenu/settings.toml`) using the same field names and ranges as
//! Strata's `settings.toml`.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Deserializer, Serialize};
use strata_kit::transparency::TransparencyParams;

use crate::look::FileIconColors;
use crate::omarchy::OmarchyVariant;
use crate::presets::AtmosphereOverrides;

/// Minimum Start Menu backdrop dimming percentage (`0` = no darkening).
pub const MIN_MENU_BACKDROP_DIM: u8 = 0;
/// Maximum Start Menu backdrop dimming percentage (`100` = opaque black scrim).
pub const MAX_MENU_BACKDROP_DIM: u8 = 100;
/// Default Start Menu backdrop dimming percentage (`36%`).
pub const DEFAULT_MENU_BACKDROP_DIM: u8 = 36;

/// Minimum expanded scrollbar width in logical pixels when hovered or dragged.
pub const MIN_SCROLLBAR_HOVER_WIDTH: u32 = 6;
/// Maximum expanded scrollbar width in logical pixels when hovered or dragged.
pub const MAX_SCROLLBAR_HOVER_WIDTH: u32 = 24;
/// Default expanded scrollbar width in logical pixels when hovered or dragged.
pub const DEFAULT_SCROLLBAR_HOVER_WIDTH: u32 = 8;

/// Minimum surface transparency percentage (`0` = opaque).
pub const MIN_SURFACE_TRANSPARENCY: u8 = 0;
/// Maximum surface transparency percentage (`100` = fully clear).
pub const MAX_SURFACE_TRANSPARENCY: u8 = 100;
/// Default background surface transparency percentage when enabled.
pub const DEFAULT_BACKGROUND_TRANSPARENCY: u8 = 15;
/// Default raised chrome surface transparency percentage when enabled.
pub const DEFAULT_RAISED_SURFACE_TRANSPARENCY: u8 = 10;

/// Minimum unfocused window transparency multiplier (`0.0` = opaque when unfocused).
pub const MIN_UNFOCUSED_TRANSPARENCY_MULTIPLIER: f64 = 0.0;
/// Maximum unfocused window transparency multiplier.
pub const MAX_UNFOCUSED_TRANSPARENCY_MULTIPLIER: f64 = 2.0;
/// Default unfocused window transparency multiplier.
pub const DEFAULT_UNFOCUSED_TRANSPARENCY_MULTIPLIER: f64 = 1.25;
/// Step increment for the unfocused window transparency multiplier.
pub const UNFOCUSED_TRANSPARENCY_MULTIPLIER_STEP: f64 = 0.05;

/// Minimum blur radius (px) for element glow and drop shadow effects.
pub const MIN_EFFECT_BLUR: f32 = 0.0;
/// Maximum blur radius (px) for element glow and drop shadow effects.
pub const MAX_EFFECT_BLUR: f32 = 48.0;
/// Minimum spread radius (px) for element glow and drop shadow effects.
pub const MIN_EFFECT_SPREAD: f32 = -12.0;
/// Maximum spread radius (px) for element glow and drop shadow effects.
pub const MAX_EFFECT_SPREAD: f32 = 24.0;
/// Minimum X/Y offset (px) for element glow and drop shadow effects.
pub const MIN_EFFECT_OFFSET: f32 = -24.0;
/// Maximum X/Y offset (px) for element glow and drop shadow effects.
pub const MAX_EFFECT_OFFSET: f32 = 24.0;

/// Default accent glow blur radius (px).
pub const DEFAULT_GLOW_BLUR: f32 = 18.0;
/// Default accent glow spread radius (px).
pub const DEFAULT_GLOW_SPREAD: f32 = 0.0;
/// Default accent glow horizontal offset (px).
pub const DEFAULT_GLOW_OFFSET_X: f32 = 0.0;
/// Default accent glow vertical offset (px).
pub const DEFAULT_GLOW_OFFSET_Y: f32 = 0.0;

/// Default drop shadow blur radius (px).
pub const DEFAULT_SHADOW_BLUR: f32 = 20.0;
/// Default drop shadow spread radius (px).
pub const DEFAULT_SHADOW_SPREAD: f32 = 0.0;
/// Default drop shadow horizontal offset (px).
pub const DEFAULT_SHADOW_OFFSET_X: f32 = 0.0;
/// Default drop shadow vertical offset (px).
pub const DEFAULT_SHADOW_OFFSET_Y: f32 = 6.0;

const OS_RELEASE_PATH: &str = "/etc/os-release";
const SYSTEM_OMARCHY_VERSION_PATH: &str = "/usr/share/omarchy/version";

const LEGACY_ATMOSPHERE_KEYS: &[&str] = &[
    "element_glow",
    "glow_blur",
    "glow_spread",
    "glow_offset_x",
    "glow_offset_y",
    "bar_glow",
    "element_shadow",
    "shadow_blur",
    "shadow_spread",
    "shadow_offset_x",
    "shadow_offset_y",
    "bar_shadow",
    "panel_border",
    "hyprland_border",
    "bar_border",
    "menu_backdrop_dim",
];

fn has_legacy_atmosphere_key(table: &toml::Table) -> bool {
    LEGACY_ATMOSPHERE_KEYS
        .iter()
        .any(|key| table.contains_key(*key))
}

/// Theme source mode matching Strata's Appearance settings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    /// Follow Omarchy's active Quattro theme live.
    #[default]
    Omarchy,
    /// Use a manually chosen theme from Strata's bundled catalog.
    Theme,
}

/// Display layout for pinned applications and shortcuts in the right column.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PinnedLayout {
    /// 3-column (or 4-column in Omacast mode) card tile grid with app name and `Alt+1–0` hint.
    #[default]
    Tiles,
    /// Vertical list with icon, label, subtitle, and `Alt+1–0` shortcut badge.
    List,
}

/// Overall launcher presentation layout (`start_menu` top-left panel or centered `omacast` dialog).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LauncherLayout {
    /// Classic Start Menu anchored below the top-left bar (`780 × 760`, 3 pinned tile columns).
    #[default]
    StartMenu,
    /// Wider, centered Omacast-style command dialog (`960 × 600`, 4 pinned tile columns).
    Omacast,
}

/// Corner roundness in percent (`0..=200`), matching Strata's `CornerRoundness`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
pub struct CornerRoundness(u16);

impl CornerRoundness {
    pub const MIN: u16 = 0;
    pub const MAX: u16 = 200;
    pub const STEP: u16 = 10;
    pub const SQUARE: Self = Self(0);
    pub const DEFAULT: Self = Self(60);

    /// Creates a corner roundness clamped to `0..=200`.
    #[must_use]
    pub const fn new(percent: u16) -> Self {
        if percent > Self::MAX {
            Self(Self::MAX)
        } else {
            Self(percent)
        }
    }

    /// Corner roundness percentage (`0..=200`).
    #[must_use]
    pub const fn percent(self) -> u16 {
        self.0
    }

    /// Scale multiplier applied to base corner radii (`0.0..=2.0`).
    #[must_use]
    pub fn factor(self) -> f32 {
        f32::from(self.0) / 100.0
    }

    /// Default corner roundness for the host desktop: square (`0%`) on Omarchy, `60%` elsewhere.
    #[must_use]
    pub fn default_for_system() -> Self {
        let user_version = std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(|home| PathBuf::from(home).join(".local/share/omarchy/version"));
        Self::default_for_paths(
            Path::new(OS_RELEASE_PATH),
            Path::new(SYSTEM_OMARCHY_VERSION_PATH),
            user_version.as_deref(),
        )
    }

    fn default_for_paths(
        os_release: &Path,
        system_version: &Path,
        user_version: Option<&Path>,
    ) -> Self {
        if is_omarchy(os_release, system_version, user_version) {
            Self::SQUARE
        } else {
            Self::DEFAULT
        }
    }
}

impl Default for CornerRoundness {
    fn default() -> Self {
        Self::SQUARE
    }
}

impl<'de> Deserialize<'de> for CornerRoundness {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = i64::deserialize(deserializer)?;
        let clamped = raw.clamp(0, i64::from(Self::MAX)) as u16;
        Ok(Self::new(clamped))
    }
}

/// Scrollbar thickness in logical pixels when hovered or dragged (`6..=24`, default `8`),
/// matching Strata's `ScrollbarHoverWidth`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
pub struct ScrollbarHoverWidth(u32);

impl ScrollbarHoverWidth {
    pub const MIN: u32 = MIN_SCROLLBAR_HOVER_WIDTH;
    pub const MAX: u32 = MAX_SCROLLBAR_HOVER_WIDTH;
    pub const DEFAULT: Self = Self(DEFAULT_SCROLLBAR_HOVER_WIDTH);

    /// Creates a scrollbar hover width clamped to `6..=24` logical pixels.
    #[must_use]
    pub const fn new(pixels: u32) -> Self {
        if pixels < Self::MIN {
            Self(Self::MIN)
        } else if pixels > Self::MAX {
            Self(Self::MAX)
        } else {
            Self(pixels)
        }
    }

    /// Expanded scrollbar width in logical pixels (`6..=24`).
    #[must_use]
    pub const fn get(self) -> u32 {
        self.0
    }
}

impl Default for ScrollbarHoverWidth {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl<'de> Deserialize<'de> for ScrollbarHoverWidth {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let pixels = i64::deserialize(deserializer)?;
        Ok(Self::new(
            pixels.clamp(i64::from(Self::MIN), i64::from(Self::MAX)) as u32,
        ))
    }
}

fn is_omarchy(os_release: &Path, system_version: &Path, user_version: Option<&Path>) -> bool {
    os_release_is_omarchy(os_release)
        || system_version.is_file()
        || user_version.is_some_and(Path::is_file)
}

fn os_release_is_omarchy(path: &Path) -> bool {
    fs::read_to_string(path).is_ok_and(|contents| {
        contents.lines().any(|line| {
            line.strip_prefix("ID=").is_some_and(|value| {
                value
                    .trim()
                    .trim_matches(|ch| ch == '\'' || ch == '"')
                    .eq_ignore_ascii_case("omarchy")
            })
        })
    })
}

/// Normalizes an optional font family name: trims whitespace and turns blank strings into `None`
/// so the default bundled font stack is kept rather than naming an empty family.
#[must_use]
pub fn normalized_font_family(family: Option<String>) -> Option<String> {
    family
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
}

/// Clamps a surface transparency percentage to `0..=100`.
#[must_use]
pub const fn normalized_surface_transparency(percent: u8) -> u8 {
    if percent > MAX_SURFACE_TRANSPARENCY {
        MAX_SURFACE_TRANSPARENCY
    } else {
        percent
    }
}

/// Clamps a Start Menu backdrop dimming percentage to `0..=100`.
#[must_use]
pub const fn normalized_menu_backdrop_dim(percent: u8) -> u8 {
    if percent > MAX_MENU_BACKDROP_DIM {
        MAX_MENU_BACKDROP_DIM
    } else {
        percent
    }
}

/// Clamps and rounds an unfocused transparency multiplier to `0.0..=2.0` at 0.01 resolution.
#[must_use]
pub fn normalized_unfocused_multiplier(multiplier: f64) -> f64 {
    if !multiplier.is_finite() {
        return DEFAULT_UNFOCUSED_TRANSPARENCY_MULTIPLIER;
    }
    let clamped = multiplier.clamp(
        MIN_UNFOCUSED_TRANSPARENCY_MULTIPLIER,
        MAX_UNFOCUSED_TRANSPARENCY_MULTIPLIER,
    );
    (clamped * 100.0).round() / 100.0
}

fn normalize_effect_value(value: f32, min: f32, max: f32, default: f32) -> f32 {
    if !value.is_finite() {
        return default;
    }
    let rounded = (value.clamp(min, max) * 100.0).round() / 100.0;
    if rounded == 0.0 { 0.0 } else { rounded }
}

/// Clamps an effect blur radius into `0.0..=48.0`.
#[must_use]
pub fn normalized_effect_blur(value: f32, default: f32) -> f32 {
    normalize_effect_value(value, MIN_EFFECT_BLUR, MAX_EFFECT_BLUR, default)
}

/// Clamps an effect spread radius into `-12.0..=24.0`.
#[must_use]
pub fn normalized_effect_spread(value: f32, default: f32) -> f32 {
    normalize_effect_value(value, MIN_EFFECT_SPREAD, MAX_EFFECT_SPREAD, default)
}

/// Clamps an effect X or Y offset into `-24.0..=24.0`.
#[must_use]
pub fn normalized_effect_offset(value: f32, default: f32) -> f32 {
    normalize_effect_value(value, MIN_EFFECT_OFFSET, MAX_EFFECT_OFFSET, default)
}

const fn default_background_transparency() -> u8 {
    DEFAULT_BACKGROUND_TRANSPARENCY
}

const fn default_raised_surface_transparency() -> u8 {
    DEFAULT_RAISED_SURFACE_TRANSPARENCY
}

const fn default_true() -> bool {
    true
}

const fn default_menu_backdrop_dim() -> u8 {
    DEFAULT_MENU_BACKDROP_DIM
}

const fn default_unfocused_multiplier() -> f64 {
    DEFAULT_UNFOCUSED_TRANSPARENCY_MULTIPLIER
}

const fn default_glow_blur() -> f32 {
    DEFAULT_GLOW_BLUR
}

const fn default_glow_spread() -> f32 {
    DEFAULT_GLOW_SPREAD
}

const fn default_glow_offset_x() -> f32 {
    DEFAULT_GLOW_OFFSET_X
}

const fn default_glow_offset_y() -> f32 {
    DEFAULT_GLOW_OFFSET_Y
}

const fn default_shadow_blur() -> f32 {
    DEFAULT_SHADOW_BLUR
}

const fn default_shadow_spread() -> f32 {
    DEFAULT_SHADOW_SPREAD
}

const fn default_shadow_offset_x() -> f32 {
    DEFAULT_SHADOW_OFFSET_X
}

const fn default_shadow_offset_y() -> f32 {
    DEFAULT_SHADOW_OFFSET_Y
}

fn default_theme_id() -> String {
    strata_kit::theme::DEFAULT_ID.to_owned()
}

/// Surface transparency and frosted glass preferences, modeled on Strata's `TransparencyPreferences`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct TransparencySettings {
    /// Master switch; when `false`, all surfaces stay opaque.
    #[serde(default, rename = "transparency_enabled")]
    pub enabled: bool,
    /// Transparency of main panel/window backgrounds (`0..=100`; `0` is opaque).
    #[serde(default = "default_background_transparency")]
    pub background_transparency: u8,
    /// Independent transparency for raised chrome such as search fields, cards, and tiles (`0..=100`).
    #[serde(default = "default_raised_surface_transparency")]
    pub raised_surface_transparency: u8,
    /// Apply GPU backdrop blur and frosted border highlight on translucent surfaces.
    #[serde(default = "default_true")]
    pub frosted_glass: bool,
    /// Multiplier applied to transparency percentages when a window is unfocused (`0.0..=2.0`).
    #[serde(
        default = "default_unfocused_multiplier",
        rename = "unfocused_transparency_multiplier"
    )]
    pub unfocused_multiplier: f64,
}

impl Default for TransparencySettings {
    fn default() -> Self {
        Self {
            enabled: false,
            background_transparency: DEFAULT_BACKGROUND_TRANSPARENCY,
            raised_surface_transparency: DEFAULT_RAISED_SURFACE_TRANSPARENCY,
            frosted_glass: true,
            unfocused_multiplier: DEFAULT_UNFOCUSED_TRANSPARENCY_MULTIPLIER,
        }
    }
}

impl TransparencySettings {
    /// Clamps every numeric field into its valid range.
    pub fn normalize(&mut self) {
        self.background_transparency =
            normalized_surface_transparency(self.background_transparency);
        self.raised_surface_transparency =
            normalized_surface_transparency(self.raised_surface_transparency);
        self.unfocused_multiplier = normalized_unfocused_multiplier(self.unfocused_multiplier);
    }

    /// Returns a normalized copy.
    #[must_use]
    pub fn normalized(mut self) -> Self {
        self.normalize();
        self
    }

    /// Converts into `strata-kit`'s [`TransparencyParams`] for a given window focus state.
    #[must_use]
    pub fn to_params(self, window_active: bool) -> TransparencyParams {
        let norm = self.normalized();
        TransparencyParams {
            enabled: norm.enabled,
            background_percent: norm.background_transparency,
            raised_percent: norm.raised_surface_transparency,
            frosted_glass: norm.frosted_glass,
            unfocused_multiplier: norm.unfocused_multiplier as f32,
            window_active,
        }
    }
}

/// Complete persistent launcher settings for appearance, corner roundness, and transparency.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LauncherSettings {
    /// Active theme source (`omarchy` or `theme`).
    #[serde(default)]
    pub mode: ThemeMode,
    /// Selected bundled Strata theme id when `mode == ThemeMode::Theme`.
    #[serde(default = "default_theme_id")]
    pub theme: String,
    /// Per-Omarchy-theme surface variant overrides (`lighter`, `darker`, `contrast`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub omarchy_variants: BTreeMap<String, OmarchyVariant>,
    /// Custom interface font family name (`None` = default JetBrainsMono Nerd Font stack).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interface_font: Option<String>,
    /// Corner roundness percentage (`0..=200`, step `10`).
    #[serde(default = "CornerRoundness::default_for_system")]
    pub corner_roundness: CornerRoundness,
    /// File icon coloring (`brand` = Catppuccin, `theme` = Lucide accent).
    #[serde(default)]
    pub file_icon_colors: FileIconColors,
    /// Layout for pinned applications and shortcuts (`tiles` or `list`).
    #[serde(default)]
    pub pinned_layout: PinnedLayout,
    /// Overall launcher presentation (`start_menu` or wider centered `omacast` dialog).
    #[serde(default)]
    pub launcher_layout: LauncherLayout,
    /// Show a border around the Start Menu and bar popout panels.
    #[serde(default = "default_true")]
    pub panel_border: bool,
    /// Apply Hyprland's active border colors and width around the launcher panel and bar popout panels.
    #[serde(default = "default_true")]
    pub hyprland_border: bool,
    /// How much to darken the desktop behind the Start Menu (`0..=100`; `0` disables dimming).
    #[serde(default = "default_menu_backdrop_dim")]
    pub menu_backdrop_dim: u8,
    /// Widen scrollbars when hovering over them so they are easier to grab.
    #[serde(default = "default_true")]
    pub scrollbar_expand_on_hover: bool,
    /// Expanded scrollbar thickness in logical pixels when hovered or dragged (`6..=24`).
    #[serde(default)]
    pub scrollbar_hover_width: ScrollbarHoverWidth,
    /// Show accent glow around the launcher panel and dialogs.
    #[serde(default = "default_true")]
    pub element_glow: bool,
    /// Accent glow blur radius in logical pixels (`0.0..=48.0`).
    #[serde(default = "default_glow_blur")]
    pub glow_blur: f32,
    /// Accent glow spread radius in logical pixels (`-12.0..=24.0`).
    #[serde(default = "default_glow_spread")]
    pub glow_spread: f32,
    /// Accent glow horizontal offset in logical pixels (`-24.0..=24.0`).
    #[serde(default = "default_glow_offset_x")]
    pub glow_offset_x: f32,
    /// Accent glow vertical offset in logical pixels (`-24.0..=24.0`).
    #[serde(default = "default_glow_offset_y")]
    pub glow_offset_y: f32,
    /// Apply the configured accent glow to the status bar.
    #[serde(default)]
    pub bar_glow: bool,
    /// Show drop shadow behind the launcher panel and floating shell surfaces.
    #[serde(default)]
    pub element_shadow: bool,
    /// Drop shadow blur radius in logical pixels (`0.0..=48.0`).
    #[serde(default = "default_shadow_blur")]
    pub shadow_blur: f32,
    /// Drop shadow spread radius in logical pixels (`-12.0..=24.0`).
    #[serde(default = "default_shadow_spread")]
    pub shadow_spread: f32,
    /// Drop shadow horizontal offset in logical pixels (`-24.0..=24.0`).
    #[serde(default = "default_shadow_offset_x")]
    pub shadow_offset_x: f32,
    /// Drop shadow vertical offset in logical pixels (`-24.0..=24.0`).
    #[serde(default = "default_shadow_offset_y")]
    pub shadow_offset_y: f32,
    /// Apply the configured drop shadow to the status bar.
    #[serde(default)]
    pub bar_shadow: bool,
    /// Draw a 1px border along the bar's inner edge when docked, or all sides when floating.
    #[serde(default)]
    pub bar_border: bool,
    /// Follow each theme's curated surface atmosphere preset (glow, shadow, borders, backdrop dim).
    #[serde(default)]
    pub theme_effect_presets: bool,
    /// Sparse manual overrides applied on top of the active theme preset without detaching from presets.
    #[serde(default, skip_serializing_if = "AtmosphereOverrides::is_empty")]
    pub atmosphere_overrides: AtmosphereOverrides,
    /// Surface transparency and frosted glass settings (flattened at top-level in TOML).
    #[serde(default, flatten)]
    pub transparency: TransparencySettings,
}

impl Default for LauncherSettings {
    fn default() -> Self {
        Self {
            mode: ThemeMode::Omarchy,
            theme: default_theme_id(),
            omarchy_variants: BTreeMap::new(),
            interface_font: None,
            corner_roundness: CornerRoundness::default_for_system(),
            file_icon_colors: FileIconColors::Brand,
            pinned_layout: PinnedLayout::Tiles,
            launcher_layout: LauncherLayout::StartMenu,
            panel_border: true,
            hyprland_border: true,
            menu_backdrop_dim: DEFAULT_MENU_BACKDROP_DIM,
            scrollbar_expand_on_hover: true,
            scrollbar_hover_width: ScrollbarHoverWidth::DEFAULT,
            element_glow: true,
            glow_blur: DEFAULT_GLOW_BLUR,
            glow_spread: DEFAULT_GLOW_SPREAD,
            glow_offset_x: DEFAULT_GLOW_OFFSET_X,
            glow_offset_y: DEFAULT_GLOW_OFFSET_Y,
            bar_glow: false,
            element_shadow: false,
            shadow_blur: DEFAULT_SHADOW_BLUR,
            shadow_spread: DEFAULT_SHADOW_SPREAD,
            shadow_offset_x: DEFAULT_SHADOW_OFFSET_X,
            shadow_offset_y: DEFAULT_SHADOW_OFFSET_Y,
            bar_shadow: false,
            bar_border: false,
            theme_effect_presets: false,
            atmosphere_overrides: AtmosphereOverrides::default(),
            transparency: TransparencySettings::default(),
        }
    }
}

impl LauncherSettings {
    /// Returns fresh-install user defaults with curated per-theme surface atmosphere presets enabled.
    #[must_use]
    pub fn fresh_user_defaults() -> Self {
        Self {
            theme_effect_presets: true,
            ..Self::default()
        }
    }
    /// Resolves `$XDG_CONFIG_HOME/omarchy-startmenu/settings.toml` (or `~/.config/omarchy-startmenu/settings.toml`).
    #[must_use]
    pub fn default_path() -> Option<PathBuf> {
        if let Some(config) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(config).join("omarchy-startmenu/settings.toml"));
        }
        let home = std::env::var_os("HOME").filter(|v| !v.is_empty())?;
        Some(PathBuf::from(home).join(".config/omarchy-startmenu/settings.toml"))
    }

    /// Resolves Strata's settings path (`~/.config/strata/settings.toml`) for initial first-run seeding.
    #[must_use]
    pub fn strata_seed_path() -> Option<PathBuf> {
        if let Some(config) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(config).join("strata/settings.toml"));
        }
        let home = std::env::var_os("HOME").filter(|v| !v.is_empty())?;
        Some(PathBuf::from(home).join(".config/strata/settings.toml"))
    }

    /// Loads launcher settings from the user's config file, falling back to Strata's visual
    /// defaults on first run before the launcher has its own `settings.toml`.
    #[must_use]
    pub fn load_live() -> Self {
        if let Some(path) = Self::default_path()
            && let Ok(raw) = fs::read_to_string(&path)
        {
            return Self::parse_tolerant(&raw);
        }
        if let Some(strata_path) = Self::strata_seed_path()
            && let Ok(raw) = fs::read_to_string(&strata_path)
        {
            return Self::parse_tolerant(&raw);
        }
        Self::fresh_user_defaults()
    }

    /// Loads settings from an explicit path, returning defaults if missing or unreadable.
    #[must_use]
    pub fn load_from(path: &Path) -> Self {
        match fs::read_to_string(path) {
            Ok(raw) => Self::parse_tolerant(&raw),
            Err(_) => Self::default(),
        }
    }

    /// Parses settings from a TOML string, clamping numeric fields and tolerating unknown or
    /// malformed individual keys so a partial edit never discards valid preferences.
    ///
    /// Upgrade migration: when `theme_effect_presets` is omitted, configs containing any legacy
    /// atmosphere key default to `false` (preserving exact existing appearance), whereas fresh
    /// configs without legacy atmosphere keys default to `true`.
    #[must_use]
    pub fn parse_tolerant(raw: &str) -> Self {
        let Ok(table) = toml::from_str::<toml::Table>(raw) else {
            return Self::default();
        };
        let has_presets_key = table.contains_key("theme_effect_presets");
        let inferred_presets = !has_presets_key && !has_legacy_atmosphere_key(&table);

        if let Ok(mut parsed) = toml::from_str::<Self>(raw) {
            if !has_presets_key {
                parsed.theme_effect_presets = inferred_presets;
            }
            return parsed.normalized();
        }
        let mut settings = Self::default();
        if let Some(presets) = table
            .get("theme_effect_presets")
            .and_then(toml::Value::as_bool)
        {
            settings.theme_effect_presets = presets;
        } else {
            settings.theme_effect_presets = inferred_presets;
        }
        if let Some(overrides_table) = table
            .get("atmosphere_overrides")
            .and_then(toml::Value::as_table)
        {
            settings.atmosphere_overrides = parse_atmosphere_overrides(overrides_table);
        }

        if let Some(mode) = table.get("mode").and_then(toml::Value::as_str) {
            settings.mode = match mode.trim().to_ascii_lowercase().as_str() {
                "theme" | "system" => ThemeMode::Theme,
                _ => ThemeMode::Omarchy,
            };
        }
        if let Some(theme) = table.get("theme").and_then(toml::Value::as_str) {
            let trimmed = theme.trim();
            if !trimmed.is_empty() {
                settings.theme = trimmed.to_owned();
            }
        }
        if let Some(variants) = table
            .get("omarchy_variants")
            .and_then(toml::Value::as_table)
        {
            for (slug, value) in variants {
                if let Some(raw_variant) = value.as_str()
                    && let Some(variant) = parse_omarchy_variant(raw_variant)
                {
                    settings.omarchy_variants.insert(slug.clone(), variant);
                }
            }
        }
        if let Some(font) = table.get("interface_font").and_then(toml::Value::as_str) {
            settings.interface_font = normalized_font_family(Some(font.to_owned()));
        }
        if let Some(raw_roundness) = table
            .get("corner_roundness")
            .and_then(toml::Value::as_integer)
        {
            let clamped = raw_roundness.clamp(0, i64::from(CornerRoundness::MAX)) as u16;
            settings.corner_roundness = CornerRoundness::new(clamped);
        }
        if let Some(raw_icons) = table.get("file_icon_colors").and_then(toml::Value::as_str) {
            settings.file_icon_colors = match raw_icons.trim().to_ascii_lowercase().as_str() {
                "theme" => FileIconColors::Theme,
                _ => FileIconColors::Brand,
            };
        }
        if let Some(raw_layout) = table.get("pinned_layout").and_then(toml::Value::as_str) {
            settings.pinned_layout = match raw_layout.trim().to_ascii_lowercase().as_str() {
                "list" => PinnedLayout::List,
                _ => PinnedLayout::Tiles,
            };
        }
        if let Some(raw_launcher) = table.get("launcher_layout").and_then(toml::Value::as_str) {
            settings.launcher_layout = match raw_launcher.trim().to_ascii_lowercase().as_str() {
                "omacast" => LauncherLayout::Omacast,
                _ => LauncherLayout::StartMenu,
            };
        }
        if let Some(panel_border) = table.get("panel_border").and_then(toml::Value::as_bool) {
            settings.panel_border = panel_border;
        }
        if let Some(border) = table.get("hyprland_border").and_then(toml::Value::as_bool) {
            settings.hyprland_border = border;
        }
        if let Some(dim) = table
            .get("menu_backdrop_dim")
            .and_then(toml::Value::as_integer)
        {
            settings.menu_backdrop_dim = dim.clamp(
                i64::from(MIN_MENU_BACKDROP_DIM),
                i64::from(MAX_MENU_BACKDROP_DIM),
            ) as u8;
        }
        if let Some(expand) = table
            .get("scrollbar_expand_on_hover")
            .and_then(toml::Value::as_bool)
        {
            settings.scrollbar_expand_on_hover = expand;
        }
        if let Some(width) = table
            .get("scrollbar_hover_width")
            .and_then(toml::Value::as_integer)
        {
            settings.scrollbar_hover_width = ScrollbarHoverWidth::new(width.clamp(
                i64::from(MIN_SCROLLBAR_HOVER_WIDTH),
                i64::from(MAX_SCROLLBAR_HOVER_WIDTH),
            ) as u32);
        }
        if let Some(glow) = table.get("element_glow").and_then(toml::Value::as_bool) {
            settings.element_glow = glow;
        }
        if let Some(val) = table.get("glow_blur").and_then(toml_as_f32) {
            settings.glow_blur = normalized_effect_blur(val, DEFAULT_GLOW_BLUR);
        }
        if let Some(val) = table.get("glow_spread").and_then(toml_as_f32) {
            settings.glow_spread = normalized_effect_spread(val, DEFAULT_GLOW_SPREAD);
        }
        if let Some(val) = table.get("glow_offset_x").and_then(toml_as_f32) {
            settings.glow_offset_x = normalized_effect_offset(val, DEFAULT_GLOW_OFFSET_X);
        }
        if let Some(val) = table.get("glow_offset_y").and_then(toml_as_f32) {
            settings.glow_offset_y = normalized_effect_offset(val, DEFAULT_GLOW_OFFSET_Y);
        }
        if let Some(bar_glow) = table.get("bar_glow").and_then(toml::Value::as_bool) {
            settings.bar_glow = bar_glow;
        }
        if let Some(shadow) = table.get("element_shadow").and_then(toml::Value::as_bool) {
            settings.element_shadow = shadow;
        }
        if let Some(val) = table.get("shadow_blur").and_then(toml_as_f32) {
            settings.shadow_blur = normalized_effect_blur(val, DEFAULT_SHADOW_BLUR);
        }
        if let Some(val) = table.get("shadow_spread").and_then(toml_as_f32) {
            settings.shadow_spread = normalized_effect_spread(val, DEFAULT_SHADOW_SPREAD);
        }
        if let Some(val) = table.get("shadow_offset_x").and_then(toml_as_f32) {
            settings.shadow_offset_x = normalized_effect_offset(val, DEFAULT_SHADOW_OFFSET_X);
        }
        if let Some(val) = table.get("shadow_offset_y").and_then(toml_as_f32) {
            settings.shadow_offset_y = normalized_effect_offset(val, DEFAULT_SHADOW_OFFSET_Y);
        }
        if let Some(bar_shadow) = table.get("bar_shadow").and_then(toml::Value::as_bool) {
            settings.bar_shadow = bar_shadow;
        }
        if let Some(bar_border) = table.get("bar_border").and_then(toml::Value::as_bool) {
            settings.bar_border = bar_border;
        }
        if let Some(enabled) = table
            .get("transparency_enabled")
            .and_then(toml::Value::as_bool)
        {
            settings.transparency.enabled = enabled;
        }
        if let Some(bg) = table
            .get("background_transparency")
            .and_then(toml::Value::as_integer)
        {
            settings.transparency.background_transparency =
                bg.clamp(0, i64::from(MAX_SURFACE_TRANSPARENCY)) as u8;
        }
        if let Some(raised) = table
            .get("raised_surface_transparency")
            .and_then(toml::Value::as_integer)
        {
            settings.transparency.raised_surface_transparency =
                raised.clamp(0, i64::from(MAX_SURFACE_TRANSPARENCY)) as u8;
        }
        if let Some(frosted) = table.get("frosted_glass").and_then(toml::Value::as_bool) {
            settings.transparency.frosted_glass = frosted;
        }
        if let Some(mult) = table.get("unfocused_transparency_multiplier")
            && let Some(num) = mult
                .as_float()
                .or_else(|| mult.as_integer().map(|v| v as f64))
        {
            settings.transparency.unfocused_multiplier = normalized_unfocused_multiplier(num);
        }

        settings.normalized()
    }

    /// Normalizes all bounded fields in place and returns `self`.
    #[must_use]
    pub fn normalized(mut self) -> Self {
        self.interface_font = normalized_font_family(self.interface_font.take());
        self.corner_roundness = CornerRoundness::new(self.corner_roundness.percent());
        self.menu_backdrop_dim = normalized_menu_backdrop_dim(self.menu_backdrop_dim);
        self.scrollbar_hover_width = ScrollbarHoverWidth::new(self.scrollbar_hover_width.get());
        self.glow_blur = normalized_effect_blur(self.glow_blur, DEFAULT_GLOW_BLUR);
        self.glow_spread = normalized_effect_spread(self.glow_spread, DEFAULT_GLOW_SPREAD);
        self.glow_offset_x = normalized_effect_offset(self.glow_offset_x, DEFAULT_GLOW_OFFSET_X);
        self.glow_offset_y = normalized_effect_offset(self.glow_offset_y, DEFAULT_GLOW_OFFSET_Y);
        self.shadow_blur = normalized_effect_blur(self.shadow_blur, DEFAULT_SHADOW_BLUR);
        self.shadow_spread = normalized_effect_spread(self.shadow_spread, DEFAULT_SHADOW_SPREAD);
        self.shadow_offset_x =
            normalized_effect_offset(self.shadow_offset_x, DEFAULT_SHADOW_OFFSET_X);
        self.shadow_offset_y =
            normalized_effect_offset(self.shadow_offset_y, DEFAULT_SHADOW_OFFSET_Y);
        self.atmosphere_overrides = self.atmosphere_overrides.normalized();
        self.transparency.normalize();
        if self.theme.trim().is_empty() {
            self.theme = default_theme_id();
        }
        self
    }

    /// Returns the active [`OmarchyVariant`] for `slug` (defaulting to [`OmarchyVariant::Darker`]).
    #[must_use]
    pub fn omarchy_variant(&self, slug: Option<&str>) -> OmarchyVariant {
        slug.and_then(|s| self.omarchy_variants.get(s).copied())
            .unwrap_or_default()
    }

    /// Updates the per-theme Omarchy surface variant for `slug`, returning `true` if changed.
    pub fn set_omarchy_variant(&mut self, slug: &str, variant: OmarchyVariant) -> bool {
        let current = self.omarchy_variant(Some(slug));
        if current == variant {
            return false;
        }
        if variant == OmarchyVariant::default() {
            self.omarchy_variants.remove(slug);
        } else {
            self.omarchy_variants.insert(slug.to_owned(), variant);
        }
        true
    }

    /// Serializes a normalized copy of these settings to pretty TOML.
    ///
    /// # Errors
    /// Returns a [`toml::ser::Error`] if serialization fails.
    pub fn to_toml(&self) -> Result<String, toml::ser::Error> {
        let normalized = self.clone().normalized();
        toml::to_string_pretty(&normalized)
    }

    /// Saves settings atomically to `path`.
    ///
    /// # Errors
    /// Returns an [`io::Error`] if creating parent directories, serializing, writing, or renaming fails.
    pub fn save_to(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let body = self
            .to_toml()
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
        let tmp_path = temp_sibling(path);
        fs::write(&tmp_path, body)?;
        if let Err(err) = fs::rename(&tmp_path, path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }
        Ok(())
    }

    /// Saves settings atomically to [`LauncherSettings::default_path`].
    ///
    /// # Errors
    /// Returns an [`io::Error`] if the config path cannot be resolved or writing fails.
    pub fn save_live(&self) -> io::Result<()> {
        let path = Self::default_path().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "could not resolve XDG_CONFIG_HOME or HOME for settings.toml",
            )
        })?;
        self.save_to(&path)
    }
}

fn toml_as_f32(value: &toml::Value) -> Option<f32> {
    value
        .as_float()
        .or_else(|| value.as_integer().map(|v| v as f64))
        .map(|v| v as f32)
}

fn parse_atmosphere_overrides(table: &toml::Table) -> AtmosphereOverrides {
    AtmosphereOverrides {
        element_glow: table.get("element_glow").and_then(toml::Value::as_bool),
        glow_blur: table
            .get("glow_blur")
            .and_then(toml_as_f32)
            .map(|v| normalized_effect_blur(v, DEFAULT_GLOW_BLUR)),
        glow_spread: table
            .get("glow_spread")
            .and_then(toml_as_f32)
            .map(|v| normalized_effect_spread(v, DEFAULT_GLOW_SPREAD)),
        glow_offset_x: table
            .get("glow_offset_x")
            .and_then(toml_as_f32)
            .map(|v| normalized_effect_offset(v, DEFAULT_GLOW_OFFSET_X)),
        glow_offset_y: table
            .get("glow_offset_y")
            .and_then(toml_as_f32)
            .map(|v| normalized_effect_offset(v, DEFAULT_GLOW_OFFSET_Y)),
        bar_glow: table.get("bar_glow").and_then(toml::Value::as_bool),
        element_shadow: table.get("element_shadow").and_then(toml::Value::as_bool),
        shadow_blur: table
            .get("shadow_blur")
            .and_then(toml_as_f32)
            .map(|v| normalized_effect_blur(v, DEFAULT_SHADOW_BLUR)),
        shadow_spread: table
            .get("shadow_spread")
            .and_then(toml_as_f32)
            .map(|v| normalized_effect_spread(v, DEFAULT_SHADOW_SPREAD)),
        shadow_offset_x: table
            .get("shadow_offset_x")
            .and_then(toml_as_f32)
            .map(|v| normalized_effect_offset(v, DEFAULT_SHADOW_OFFSET_X)),
        shadow_offset_y: table
            .get("shadow_offset_y")
            .and_then(toml_as_f32)
            .map(|v| normalized_effect_offset(v, DEFAULT_SHADOW_OFFSET_Y)),
        bar_shadow: table.get("bar_shadow").and_then(toml::Value::as_bool),
        panel_border: table.get("panel_border").and_then(toml::Value::as_bool),
        hyprland_border: table.get("hyprland_border").and_then(toml::Value::as_bool),
        bar_border: table.get("bar_border").and_then(toml::Value::as_bool),
        menu_backdrop_dim: table
            .get("menu_backdrop_dim")
            .and_then(toml::Value::as_integer)
            .map(|v| {
                v.clamp(
                    i64::from(MIN_MENU_BACKDROP_DIM),
                    i64::from(MAX_MENU_BACKDROP_DIM),
                ) as u8
            }),
    }
}

pub(crate) fn parse_omarchy_variant(raw: &str) -> Option<OmarchyVariant> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "lighter" => Some(OmarchyVariant::Lighter),
        "darker" => Some(OmarchyVariant::Darker),
        "contrast" | "high_contrast" => Some(OmarchyVariant::Contrast),
        _ => None,
    }
}

fn temp_sibling(path: &Path) -> PathBuf {
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "settings.toml".to_owned());
    let pid = std::process::id();
    path.with_file_name(format!(".{file_name}.{pid}.tmp"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_launcher_settings_toml_and_clamps_ranges() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("omarchy-startmenu/settings.toml");

        let mut settings = LauncherSettings {
            mode: ThemeMode::Theme,
            theme: "catppuccin-mocha".to_owned(),
            interface_font: Some("IBM Plex Sans".to_owned()),
            corner_roundness: CornerRoundness::new(120),
            file_icon_colors: FileIconColors::Theme,
            pinned_layout: PinnedLayout::List,
            launcher_layout: LauncherLayout::Omacast,
            hyprland_border: false,
            element_glow: false,
            transparency: TransparencySettings {
                enabled: true,
                background_transparency: 28,
                raised_surface_transparency: 16,
                frosted_glass: true,
                unfocused_multiplier: 1.5,
            },
            ..LauncherSettings::default()
        };
        settings.set_omarchy_variant("mirai", OmarchyVariant::Contrast);

        settings.save_to(&path).expect("save settings");
        let loaded = LauncherSettings::load_from(&path);
        assert_eq!(loaded, settings);
        let serialized = fs::read_to_string(&path).expect("read saved toml");
        assert!(serialized.contains("interface_font = \"IBM Plex Sans\""));

        // Clearing interface_font removes the key from settings.toml.
        settings.interface_font = Some("   ".to_owned());
        settings.save_to(&path).expect("save default font");
        let cleared = LauncherSettings::load_from(&path);
        assert_eq!(cleared.interface_font, None);
        let cleared_toml = fs::read_to_string(&path).expect("read cleared toml");
        assert!(!cleared_toml.contains("interface_font"));
    }

    #[test]
    fn tolerant_parser_handles_strata_fields_and_out_of_range_values() {
        let raw = r#"
mode = "theme"
theme = "nord"
interface_font = "  Fira Sans  "
corner_roundness = 350
file_icon_colors = "theme"
pinned_layout = "list"
launcher_layout = "omacast"
hyprland_border = false
element_glow = false
transparency_enabled = true
background_transparency = 140
raised_surface_transparency = -5
frosted_glass = false
unfocused_transparency_multiplier = 3.5
unknown_strata_key = "ignored"
"#;
        let parsed = LauncherSettings::parse_tolerant(raw);
        assert_eq!(parsed.mode, ThemeMode::Theme);
        assert_eq!(parsed.theme, "nord");
        assert_eq!(parsed.interface_font.as_deref(), Some("Fira Sans"));
        assert_eq!(parsed.corner_roundness.percent(), 200);
        assert_eq!(parsed.file_icon_colors, FileIconColors::Theme);
        assert_eq!(parsed.pinned_layout, PinnedLayout::List);
        assert_eq!(parsed.launcher_layout, LauncherLayout::Omacast);
        assert!(!parsed.hyprland_border);
        assert!(!parsed.element_glow);
        assert!(parsed.transparency.enabled);
        assert_eq!(parsed.transparency.background_transparency, 100);
        assert_eq!(parsed.transparency.raised_surface_transparency, 0);
        assert!(!parsed.transparency.frosted_glass);
        assert!((parsed.transparency.unfocused_multiplier - 2.0).abs() < f64::EPSILON);
    }

    #[test]
    fn glow_and_shadow_settings_roundtrip_default_and_clamp() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("settings.toml");

        // Legacy settings.toml without new glow/shadow keys gets exact backwards-compatible defaults.
        let legacy = LauncherSettings::parse_tolerant("element_glow = true\n");
        assert!(legacy.element_glow);
        assert!((legacy.glow_blur - DEFAULT_GLOW_BLUR).abs() < f32::EPSILON);
        assert!((legacy.glow_spread - DEFAULT_GLOW_SPREAD).abs() < f32::EPSILON);
        assert!((legacy.glow_offset_x - DEFAULT_GLOW_OFFSET_X).abs() < f32::EPSILON);
        assert!((legacy.glow_offset_y - DEFAULT_GLOW_OFFSET_Y).abs() < f32::EPSILON);
        assert!(!legacy.bar_glow);
        assert!(!legacy.element_shadow);
        assert!((legacy.shadow_blur - DEFAULT_SHADOW_BLUR).abs() < f32::EPSILON);
        assert!((legacy.shadow_spread - DEFAULT_SHADOW_SPREAD).abs() < f32::EPSILON);
        assert!((legacy.shadow_offset_x - DEFAULT_SHADOW_OFFSET_X).abs() < f32::EPSILON);
        assert!((legacy.shadow_offset_y - DEFAULT_SHADOW_OFFSET_Y).abs() < f32::EPSILON);
        assert!(!legacy.bar_shadow);
        assert!(!legacy.bar_border);

        // Save + load roundtrip with custom negative/positive spread and offsets.
        let custom = LauncherSettings {
            element_glow: true,
            glow_blur: 28.0,
            glow_spread: 4.0,
            glow_offset_x: -3.0,
            glow_offset_y: 5.0,
            bar_glow: true,
            element_shadow: true,
            shadow_blur: 32.0,
            shadow_spread: -4.0,
            shadow_offset_x: 2.0,
            shadow_offset_y: 12.0,
            bar_shadow: true,
            bar_border: true,
            ..LauncherSettings::default()
        };
        custom.save_to(&path).expect("save custom glow/shadow");
        let loaded = LauncherSettings::load_from(&path);
        assert_eq!(loaded, custom);

        // Out-of-range values clamp in tolerant parser even when another key forces fallback path.
        let clamped = LauncherSettings::parse_tolerant(
            r#"
raised_surface_transparency = -5
element_glow = true
glow_blur = 120.0
glow_spread = -99
glow_offset_x = 80
glow_offset_y = -80.5
bar_glow = true
element_shadow = true
shadow_blur = -10.0
shadow_spread = 99.0
shadow_offset_x = -40
shadow_offset_y = 40
bar_shadow = true
bar_border = true
"#,
        );
        assert!((clamped.glow_blur - MAX_EFFECT_BLUR).abs() < f32::EPSILON);
        assert!((clamped.glow_spread - MIN_EFFECT_SPREAD).abs() < f32::EPSILON);
        assert!((clamped.glow_offset_x - MAX_EFFECT_OFFSET).abs() < f32::EPSILON);
        assert!((clamped.glow_offset_y - MIN_EFFECT_OFFSET).abs() < f32::EPSILON);
        assert!(clamped.bar_glow);
        assert!(clamped.element_shadow);
        assert!((clamped.shadow_blur - MIN_EFFECT_BLUR).abs() < f32::EPSILON);
        assert!((clamped.shadow_spread - MAX_EFFECT_SPREAD).abs() < f32::EPSILON);
        assert!((clamped.shadow_offset_x - MIN_EFFECT_OFFSET).abs() < f32::EPSILON);
        assert!((clamped.shadow_offset_y - MAX_EFFECT_OFFSET).abs() < f32::EPSILON);
        assert!(clamped.bar_shadow);
        assert!(clamped.bar_border);

        // Non-finite values recover to defaults cleanly.
        let non_finite = LauncherSettings {
            glow_blur: f32::NAN,
            glow_spread: f32::INFINITY,
            shadow_offset_y: f32::NEG_INFINITY,
            ..LauncherSettings::default()
        }
        .normalized();
        assert!((non_finite.glow_blur - DEFAULT_GLOW_BLUR).abs() < f32::EPSILON);
        assert!((non_finite.glow_spread - DEFAULT_GLOW_SPREAD).abs() < f32::EPSILON);
        assert!((non_finite.shadow_offset_y - DEFAULT_SHADOW_OFFSET_Y).abs() < f32::EPSILON);
    }

    #[test]
    fn panel_border_backdrop_dim_and_scrollbar_settings_roundtrip_and_clamp() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("settings.toml");

        // Legacy settings.toml without new keys gets exact backwards-compatible defaults.
        let legacy = LauncherSettings::parse_tolerant("hyprland_border = true\n");
        assert!(legacy.panel_border);
        assert!(legacy.hyprland_border);
        assert_eq!(legacy.menu_backdrop_dim, DEFAULT_MENU_BACKDROP_DIM);
        assert!(legacy.scrollbar_expand_on_hover);
        assert_eq!(legacy.scrollbar_hover_width, ScrollbarHoverWidth::DEFAULT);
        assert_eq!(legacy.scrollbar_hover_width.get(), 8);

        // Save + load roundtrip with non-default values.
        let custom = LauncherSettings {
            panel_border: false,
            hyprland_border: false,
            menu_backdrop_dim: 0,
            scrollbar_expand_on_hover: false,
            scrollbar_hover_width: ScrollbarHoverWidth::new(18),
            ..LauncherSettings::default()
        };
        custom.save_to(&path).expect("save custom settings");
        let loaded = LauncherSettings::load_from(&path);
        assert_eq!(loaded, custom);

        // Out-of-range values clamp in tolerant parser (including fallback path with invalid sibling key).
        let clamped_high = LauncherSettings::parse_tolerant(
            r#"
raised_surface_transparency = -5
panel_border = false
menu_backdrop_dim = 180
scrollbar_expand_on_hover = true
scrollbar_hover_width = 99
"#,
        );
        assert!(!clamped_high.panel_border);
        assert_eq!(clamped_high.menu_backdrop_dim, MAX_MENU_BACKDROP_DIM);
        assert!(clamped_high.scrollbar_expand_on_hover);
        assert_eq!(
            clamped_high.scrollbar_hover_width.get(),
            MAX_SCROLLBAR_HOVER_WIDTH
        );

        let clamped_low = LauncherSettings::parse_tolerant(
            r#"
menu_backdrop_dim = -12
scrollbar_expand_on_hover = false
scrollbar_hover_width = 2
"#,
        );
        assert_eq!(clamped_low.menu_backdrop_dim, MIN_MENU_BACKDROP_DIM);
        assert!(!clamped_low.scrollbar_expand_on_hover);
        assert_eq!(
            clamped_low.scrollbar_hover_width.get(),
            MIN_SCROLLBAR_HOVER_WIDTH
        );

        // Direct fast-path deserialization also clamps ScrollbarHoverWidth & menu_backdrop_dim.
        let fast = LauncherSettings::parse_tolerant(
            "menu_backdrop_dim = 200\nscrollbar_hover_width = 40\n",
        );
        assert_eq!(fast.menu_backdrop_dim, 100);
        assert_eq!(fast.scrollbar_hover_width.get(), MAX_SCROLLBAR_HOVER_WIDTH);
    }

    #[test]
    fn theme_effect_presets_migration_and_sparse_overrides_roundtrip() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("settings.toml");

        // 1. Legacy config with an atmosphere key and no `theme_effect_presets` stays manual (false).
        let legacy =
            LauncherSettings::parse_tolerant("element_glow = false\nmenu_backdrop_dim = 20\n");
        assert!(!legacy.theme_effect_presets);
        assert!(!legacy.element_glow);
        assert_eq!(legacy.menu_backdrop_dim, 20);
        assert!(legacy.atmosphere_overrides.is_empty());

        // 2. Clean config / Strata seed without legacy atmosphere keys defaults to presets enabled (true).
        let fresh_seed = LauncherSettings::parse_tolerant(
            "mode = \"omarchy\"\ncorner_roundness = 80\ntransparency_enabled = true\n",
        );
        assert!(fresh_seed.theme_effect_presets);
        assert!(fresh_seed.atmosphere_overrides.is_empty());

        let empty = LauncherSettings::parse_tolerant("");
        assert!(empty.theme_effect_presets);

        // 3. Explicit `theme_effect_presets = true` with empty overrides omits `[atmosphere_overrides]` table.
        let presets_clean = LauncherSettings::fresh_user_defaults();
        let serialized_clean = presets_clean.to_toml().expect("serialize clean presets");
        assert!(serialized_clean.contains("theme_effect_presets = true"));
        assert!(!serialized_clean.contains("atmosphere_overrides"));

        // 4. Explicit `theme_effect_presets = true` + sparse overrides roundtrip cleanly.
        let presets_custom = LauncherSettings {
            theme_effect_presets: true,
            atmosphere_overrides: AtmosphereOverrides {
                glow_blur: Some(26.0),
                panel_border: Some(false),
                menu_backdrop_dim: Some(12),
                ..AtmosphereOverrides::default()
            },
            ..LauncherSettings::default()
        };
        presets_custom.save_to(&path).expect("save presets_custom");
        let raw = fs::read_to_string(&path).expect("read saved toml");
        assert!(raw.contains("[atmosphere_overrides]"));
        assert!(raw.contains("glow_blur = 26.0"));
        assert!(raw.contains("panel_border = false"));
        assert!(raw.contains("menu_backdrop_dim = 12"));
        assert!(!raw.contains("shadow_blur = 26")); // sparse: unset overrides not serialized
        let loaded = LauncherSettings::load_from(&path);
        assert_eq!(loaded, presets_custom);

        // 5. Fallback parser path (triggered by invalid sibling key) preserves & clamps atmosphere_overrides.
        let fallback = LauncherSettings::parse_tolerant(
            r#"
raised_surface_transparency = -5
theme_effect_presets = true

[atmosphere_overrides]
glow_blur = 120.0
shadow_spread = -99.0
menu_backdrop_dim = 200
panel_border = false
"#,
        );
        assert!(fallback.theme_effect_presets);
        assert_eq!(
            fallback.atmosphere_overrides.glow_blur,
            Some(MAX_EFFECT_BLUR)
        );
        assert_eq!(
            fallback.atmosphere_overrides.shadow_spread,
            Some(MIN_EFFECT_SPREAD)
        );
        assert_eq!(
            fallback.atmosphere_overrides.menu_backdrop_dim,
            Some(MAX_MENU_BACKDROP_DIM)
        );
        assert_eq!(fallback.atmosphere_overrides.panel_border, Some(false));
        assert_eq!(fallback.atmosphere_overrides.override_count(), 4);
    }
}
