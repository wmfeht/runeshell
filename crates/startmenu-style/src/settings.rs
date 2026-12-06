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

const OS_RELEASE_PATH: &str = "/etc/os-release";
const SYSTEM_OMARCHY_VERSION_PATH: &str = "/usr/share/omarchy/version";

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

const fn default_background_transparency() -> u8 {
    DEFAULT_BACKGROUND_TRANSPARENCY
}

const fn default_raised_surface_transparency() -> u8 {
    DEFAULT_RAISED_SURFACE_TRANSPARENCY
}

const fn default_true() -> bool {
    true
}

const fn default_unfocused_multiplier() -> f64 {
    DEFAULT_UNFOCUSED_TRANSPARENCY_MULTIPLIER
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
    /// Apply Hyprland's active border colors and width around the launcher panel.
    #[serde(default = "default_true")]
    pub hyprland_border: bool,
    /// Show accent glow around the launcher panel and dialogs.
    #[serde(default = "default_true")]
    pub element_glow: bool,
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
            hyprland_border: true,
            element_glow: true,
            transparency: TransparencySettings::default(),
        }
    }
}

impl LauncherSettings {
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
        Self::default()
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
    #[must_use]
    pub fn parse_tolerant(raw: &str) -> Self {
        if let Ok(parsed) = toml::from_str::<Self>(raw) {
            return parsed.normalized();
        }
        let Ok(table) = toml::from_str::<toml::Table>(raw) else {
            return Self::default();
        };
        let mut settings = Self::default();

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
        if let Some(border) = table.get("hyprland_border").and_then(toml::Value::as_bool) {
            settings.hyprland_border = border;
        }
        if let Some(glow) = table.get("element_glow").and_then(toml::Value::as_bool) {
            settings.element_glow = glow;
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

    /// Saves settings atomically to `path`.
    ///
    /// # Errors
    /// Returns an [`io::Error`] if creating parent directories, serializing, writing, or renaming fails.
    pub fn save_to(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let normalized = self.clone().normalized();
        let body = toml::to_string_pretty(&normalized)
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
}
