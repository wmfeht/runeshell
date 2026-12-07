//! Curated per-theme surface atmosphere presets for all 95 bundled Strata themes,
//! all 24 stock Omarchy themes, and Mirai as a first-class citizen, plus adaptive
//! fallbacks and sparse non-destructive per-field user overrides.

use rune::Color;
use serde::{Deserialize, Serialize};

use crate::color::{Rgba8, luminance};
use crate::look::SurfaceEffects;
use crate::settings::{
    DEFAULT_GLOW_BLUR, DEFAULT_GLOW_OFFSET_X, DEFAULT_GLOW_OFFSET_Y, DEFAULT_GLOW_SPREAD,
    DEFAULT_SHADOW_BLUR, DEFAULT_SHADOW_OFFSET_X, DEFAULT_SHADOW_OFFSET_Y, DEFAULT_SHADOW_SPREAD,
    LauncherSettings, normalized_effect_blur, normalized_effect_offset, normalized_effect_spread,
    normalized_menu_backdrop_dim,
};

/// Identifies which theme catalog owns a slug (resolves collisions like Omarchy light
/// `rose-pine` vs Strata dark `rose-pine`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PresetNamespace {
    Omarchy,
    Strata,
}

/// Accent glow color source for a [`ThemeAtmospherePreset`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GlowColorSpec {
    /// Use the active theme's `accent` token.
    Accent,
    /// Use a theme-authored luminous token (e.g., Lumon `#6fb8e3`, Outrun `#f10596`).
    Fixed(Rgba8),
}

impl GlowColorSpec {
    /// Resolves this glow color specification into a linear-light [`Color`].
    #[must_use]
    pub fn resolve(self, accent: Color) -> Color {
        match self {
            Self::Accent => accent,
            Self::Fixed(rgba) => rgba.color(),
        }
    }
}

/// Aesthetic atmosphere category describing a theme's lighting and depth identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AtmosphereArchetype {
    SignatureMirai,
    AtmosphericGlow,
    OrganicDepth,
    MinimalMatte,
    AiryDaylight,
    WarmPaper,
    AdaptiveFallback,
}

impl AtmosphereArchetype {
    /// Human-readable display label shown in Settings → Appearance.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::SignatureMirai => "Signature Rain Glow",
            Self::AtmosphericGlow => "Atmospheric Glow",
            Self::OrganicDepth => "Organic Depth",
            Self::MinimalMatte => "Minimal Matte",
            Self::AiryDaylight => "Airy Daylight",
            Self::WarmPaper => "Warm Paper",
            Self::AdaptiveFallback => "Auto Fallback",
        }
    }

    /// Returns `true` when this archetype is authored for light surfaces.
    #[must_use]
    pub const fn expects_light(self) -> bool {
        matches!(self, Self::AiryDaylight | Self::WarmPaper)
    }
}

/// Curated surface lighting, shadow, border, and backdrop dim preset for a theme.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ThemeAtmospherePreset {
    pub archetype: AtmosphereArchetype,
    pub element_glow: bool,
    pub glow_color: GlowColorSpec,
    pub glow_opacity: f32,
    pub glow_blur: f32,
    pub glow_spread: f32,
    pub glow_offset_x: f32,
    pub glow_offset_y: f32,
    pub bar_glow: bool,
    pub element_shadow: bool,
    pub shadow_opacity: f32,
    pub shadow_blur: f32,
    pub shadow_spread: f32,
    pub shadow_offset_x: f32,
    pub shadow_offset_y: f32,
    pub bar_shadow: bool,
    pub panel_border: bool,
    pub hyprland_border: bool,
    pub bar_border: bool,
    pub menu_backdrop_dim: u8,
}

impl ThemeAtmospherePreset {
    /// Returns `true` when this curated preset is authored for light-mode themes.
    #[must_use]
    pub const fn expects_light(&self) -> bool {
        self.archetype.expects_light()
    }
}

/// Sparse per-field user overrides layered atop the active theme's preset when
/// `LauncherSettings::theme_effect_presets == true`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AtmosphereOverrides {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub element_glow: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub glow_blur: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub glow_spread: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub glow_offset_x: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub glow_offset_y: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bar_glow: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub element_shadow: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shadow_blur: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shadow_spread: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shadow_offset_x: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shadow_offset_y: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bar_shadow: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panel_border: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hyprland_border: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bar_border: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub menu_backdrop_dim: Option<u8>,
}

const FLOAT_MATCH_EPSILON: f32 = 0.005;

impl AtmosphereOverrides {
    /// Returns `true` when no individual fields are overridden.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.override_count() == 0
    }

    /// Returns the number of individually overridden atmosphere fields (`0..=16`).
    #[must_use]
    pub const fn override_count(&self) -> usize {
        self.element_glow.is_some() as usize
            + self.glow_blur.is_some() as usize
            + self.glow_spread.is_some() as usize
            + self.glow_offset_x.is_some() as usize
            + self.glow_offset_y.is_some() as usize
            + self.bar_glow.is_some() as usize
            + self.element_shadow.is_some() as usize
            + self.shadow_blur.is_some() as usize
            + self.shadow_spread.is_some() as usize
            + self.shadow_offset_x.is_some() as usize
            + self.shadow_offset_y.is_some() as usize
            + self.bar_shadow.is_some() as usize
            + self.panel_border.is_some() as usize
            + self.hyprland_border.is_some() as usize
            + self.bar_border.is_some() as usize
            + self.menu_backdrop_dim.is_some() as usize
    }

    /// Clears all manual overrides so every field follows the active theme's preset.
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Returns a copy with every present numeric override clamped into its valid range.
    #[must_use]
    pub fn normalized(mut self) -> Self {
        self.glow_blur = self
            .glow_blur
            .map(|v| normalized_effect_blur(v, DEFAULT_GLOW_BLUR));
        self.glow_spread = self
            .glow_spread
            .map(|v| normalized_effect_spread(v, DEFAULT_GLOW_SPREAD));
        self.glow_offset_x = self
            .glow_offset_x
            .map(|v| normalized_effect_offset(v, DEFAULT_GLOW_OFFSET_X));
        self.glow_offset_y = self
            .glow_offset_y
            .map(|v| normalized_effect_offset(v, DEFAULT_GLOW_OFFSET_Y));
        self.shadow_blur = self
            .shadow_blur
            .map(|v| normalized_effect_blur(v, DEFAULT_SHADOW_BLUR));
        self.shadow_spread = self
            .shadow_spread
            .map(|v| normalized_effect_spread(v, DEFAULT_SHADOW_SPREAD));
        self.shadow_offset_x = self
            .shadow_offset_x
            .map(|v| normalized_effect_offset(v, DEFAULT_SHADOW_OFFSET_X));
        self.shadow_offset_y = self
            .shadow_offset_y
            .map(|v| normalized_effect_offset(v, DEFAULT_SHADOW_OFFSET_Y));
        self.menu_backdrop_dim = self.menu_backdrop_dim.map(normalized_menu_backdrop_dim);
        self
    }

    /// Sets `element_glow` override, clearing it back to `None` if it matches `preset`.
    pub fn set_element_glow(&mut self, value: bool, preset: &ThemeAtmospherePreset) {
        self.element_glow = (value != preset.element_glow).then_some(value);
    }

    /// Sets `bar_glow` override, clearing it back to `None` if it matches `preset`.
    pub fn set_bar_glow(&mut self, value: bool, preset: &ThemeAtmospherePreset) {
        self.bar_glow = (value != preset.bar_glow).then_some(value);
    }

    /// Sets `glow_blur` override, clearing it back to `None` if it matches `preset`.
    pub fn set_glow_blur(&mut self, value: f32, preset: &ThemeAtmospherePreset) {
        let norm = normalized_effect_blur(value, preset.glow_blur);
        self.glow_blur = ((norm - preset.glow_blur).abs() >= FLOAT_MATCH_EPSILON).then_some(norm);
    }

    /// Sets `glow_spread` override, clearing it back to `None` if it matches `preset`.
    pub fn set_glow_spread(&mut self, value: f32, preset: &ThemeAtmospherePreset) {
        let norm = normalized_effect_spread(value, preset.glow_spread);
        self.glow_spread =
            ((norm - preset.glow_spread).abs() >= FLOAT_MATCH_EPSILON).then_some(norm);
    }

    /// Sets `glow_offset_x` override, clearing it back to `None` if it matches `preset`.
    pub fn set_glow_offset_x(&mut self, value: f32, preset: &ThemeAtmospherePreset) {
        let norm = normalized_effect_offset(value, preset.glow_offset_x);
        self.glow_offset_x =
            ((norm - preset.glow_offset_x).abs() >= FLOAT_MATCH_EPSILON).then_some(norm);
    }

    /// Sets `glow_offset_y` override, clearing it back to `None` if it matches `preset`.
    pub fn set_glow_offset_y(&mut self, value: f32, preset: &ThemeAtmospherePreset) {
        let norm = normalized_effect_offset(value, preset.glow_offset_y);
        self.glow_offset_y =
            ((norm - preset.glow_offset_y).abs() >= FLOAT_MATCH_EPSILON).then_some(norm);
    }

    /// Sets `element_shadow` override, clearing it back to `None` if it matches `preset`.
    pub fn set_element_shadow(&mut self, value: bool, preset: &ThemeAtmospherePreset) {
        self.element_shadow = (value != preset.element_shadow).then_some(value);
    }

    /// Sets `bar_shadow` override, clearing it back to `None` if it matches `preset`.
    pub fn set_bar_shadow(&mut self, value: bool, preset: &ThemeAtmospherePreset) {
        self.bar_shadow = (value != preset.bar_shadow).then_some(value);
    }

    /// Sets `shadow_blur` override, clearing it back to `None` if it matches `preset`.
    pub fn set_shadow_blur(&mut self, value: f32, preset: &ThemeAtmospherePreset) {
        let norm = normalized_effect_blur(value, preset.shadow_blur);
        self.shadow_blur =
            ((norm - preset.shadow_blur).abs() >= FLOAT_MATCH_EPSILON).then_some(norm);
    }

    /// Sets `shadow_spread` override, clearing it back to `None` if it matches `preset`.
    pub fn set_shadow_spread(&mut self, value: f32, preset: &ThemeAtmospherePreset) {
        let norm = normalized_effect_spread(value, preset.shadow_spread);
        self.shadow_spread =
            ((norm - preset.shadow_spread).abs() >= FLOAT_MATCH_EPSILON).then_some(norm);
    }

    /// Sets `shadow_offset_x` override, clearing it back to `None` if it matches `preset`.
    pub fn set_shadow_offset_x(&mut self, value: f32, preset: &ThemeAtmospherePreset) {
        let norm = normalized_effect_offset(value, preset.shadow_offset_x);
        self.shadow_offset_x =
            ((norm - preset.shadow_offset_x).abs() >= FLOAT_MATCH_EPSILON).then_some(norm);
    }

    /// Sets `shadow_offset_y` override, clearing it back to `None` if it matches `preset`.
    pub fn set_shadow_offset_y(&mut self, value: f32, preset: &ThemeAtmospherePreset) {
        let norm = normalized_effect_offset(value, preset.shadow_offset_y);
        self.shadow_offset_y =
            ((norm - preset.shadow_offset_y).abs() >= FLOAT_MATCH_EPSILON).then_some(norm);
    }

    /// Sets `panel_border` override, clearing it back to `None` if it matches `preset`.
    pub fn set_panel_border(&mut self, value: bool, preset: &ThemeAtmospherePreset) {
        self.panel_border = (value != preset.panel_border).then_some(value);
    }

    /// Sets `hyprland_border` override, clearing it back to `None` if it matches `preset`.
    pub fn set_hyprland_border(&mut self, value: bool, preset: &ThemeAtmospherePreset) {
        self.hyprland_border = (value != preset.hyprland_border).then_some(value);
    }

    /// Sets `bar_border` override, clearing it back to `None` if it matches `preset`.
    pub fn set_bar_border(&mut self, value: bool, preset: &ThemeAtmospherePreset) {
        self.bar_border = (value != preset.bar_border).then_some(value);
    }

    /// Sets `menu_backdrop_dim` override, clearing it back to `None` if it matches `preset`.
    pub fn set_menu_backdrop_dim(&mut self, value: u8, preset: &ThemeAtmospherePreset) {
        let norm = normalized_menu_backdrop_dim(value);
        self.menu_backdrop_dim = (norm != preset.menu_backdrop_dim).then_some(norm);
    }
}

/// Effective resolved surface atmosphere consumed identically by both `startmenu_style::Look`
/// and `runeshell_services::ShellTheme`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ResolvedAtmosphere {
    pub effects: SurfaceEffects,
    pub panel_border: bool,
    pub hyprland_border: bool,
    pub menu_backdrop_dim: u8,
}

#[derive(Clone, Copy)]
struct GlowSpec {
    on: bool,
    color: GlowColorSpec,
    opacity: f32,
    blur: f32,
    spread: f32,
    ox: f32,
    oy: f32,
    bar: bool,
}

#[derive(Clone, Copy)]
struct ShadowSpec {
    on: bool,
    opacity: f32,
    blur: f32,
    spread: f32,
    ox: f32,
    oy: f32,
    bar: bool,
}

const fn glow_acc(opacity: f32, blur: f32, spread: f32, bar: bool) -> GlowSpec {
    GlowSpec {
        on: true,
        color: GlowColorSpec::Accent,
        opacity,
        blur,
        spread,
        ox: 0.0,
        oy: 0.0,
        bar,
    }
}

const fn glow_rgb(
    r: u8,
    g: u8,
    b: u8,
    opacity: f32,
    blur: f32,
    spread: f32,
    bar: bool,
) -> GlowSpec {
    GlowSpec {
        on: true,
        color: GlowColorSpec::Fixed(Rgba8::rgb(r, g, b)),
        opacity,
        blur,
        spread,
        ox: 0.0,
        oy: 0.0,
        bar,
    }
}

const fn glow_off(is_light: bool) -> GlowSpec {
    GlowSpec {
        on: false,
        color: GlowColorSpec::Accent,
        opacity: if is_light { 0.16 } else { 0.20 },
        blur: DEFAULT_GLOW_BLUR,
        spread: DEFAULT_GLOW_SPREAD,
        ox: DEFAULT_GLOW_OFFSET_X,
        oy: DEFAULT_GLOW_OFFSET_Y,
        bar: false,
    }
}

const fn shadow_on(opacity: f32, blur: f32, spread: f32, oy: f32, bar: bool) -> ShadowSpec {
    ShadowSpec {
        on: true,
        opacity,
        blur,
        spread,
        ox: 0.0,
        oy,
        bar,
    }
}

const fn shadow_off(is_light: bool) -> ShadowSpec {
    ShadowSpec {
        on: false,
        opacity: if is_light { 0.16 } else { 0.45 },
        blur: DEFAULT_SHADOW_BLUR,
        spread: DEFAULT_SHADOW_SPREAD,
        ox: DEFAULT_SHADOW_OFFSET_X,
        oy: DEFAULT_SHADOW_OFFSET_Y,
        bar: false,
    }
}

const fn preset(
    archetype: AtmosphereArchetype,
    glow: GlowSpec,
    shadow: ShadowSpec,
    panel_border: bool,
    hyprland_border: bool,
    bar_border: bool,
    menu_backdrop_dim: u8,
) -> ThemeAtmospherePreset {
    ThemeAtmospherePreset {
        archetype,
        element_glow: glow.on,
        glow_color: glow.color,
        glow_opacity: glow.opacity,
        glow_blur: glow.blur,
        glow_spread: glow.spread,
        glow_offset_x: glow.ox,
        glow_offset_y: glow.oy,
        bar_glow: glow.on && glow.bar,
        element_shadow: shadow.on,
        shadow_opacity: shadow.opacity,
        shadow_blur: shadow.blur,
        shadow_spread: shadow.spread,
        shadow_offset_x: shadow.ox,
        shadow_offset_y: shadow.oy,
        bar_shadow: shadow.on && shadow.bar,
        panel_border,
        hyprland_border,
        bar_border,
        menu_backdrop_dim,
    }
}

/// Curated atmosphere presets for all **24** stock Omarchy themes plus first-class **`mirai`** (**25** total).
pub const OMARCHY_PRESETS: &[(&str, ThemeAtmospherePreset)] = &[
    // 1. First-class citizen: Mirai (Signature Rain Glow)
    (
        "mirai",
        preset(
            AtmosphereArchetype::SignatureMirai,
            glow_acc(0.24, 22.0, 1.0, true),
            shadow_on(0.56, 24.0, -2.0, 8.0, false),
            true,
            true,
            true,
            42,
        ),
    ),
    // 2. Anduril Bluechip
    (
        "anduril-bluechip",
        preset(
            AtmosphereArchetype::AtmosphericGlow,
            glow_acc(0.16, 16.0, -1.0, false),
            shadow_on(0.54, 24.0, -2.0, 8.0, false),
            true,
            true,
            true,
            42,
        ),
    ),
    // 3. Catppuccin (Mocha dark)
    (
        "catppuccin",
        preset(
            AtmosphereArchetype::AtmosphericGlow,
            glow_acc(0.19, 18.0, 0.0, false),
            shadow_on(0.46, 22.0, -1.0, 7.0, false),
            true,
            true,
            false,
            36,
        ),
    ),
    // 4. Catppuccin Latte (Light)
    (
        "catppuccin-latte",
        preset(
            AtmosphereArchetype::AiryDaylight,
            glow_off(true),
            shadow_on(0.17, 18.0, -2.0, 6.0, false),
            true,
            true,
            true,
            18,
        ),
    ),
    // 5. Ethereal
    (
        "ethereal",
        preset(
            AtmosphereArchetype::AtmosphericGlow,
            glow_acc(0.22, 22.0, 0.0, false),
            shadow_on(0.54, 24.0, -2.0, 8.0, false),
            true,
            true,
            true,
            42,
        ),
    ),
    // 6. Everforest
    (
        "everforest",
        preset(
            AtmosphereArchetype::OrganicDepth,
            glow_off(false),
            shadow_on(0.48, 24.0, -2.0, 8.0, false),
            true,
            true,
            true,
            36,
        ),
    ),
    // 7. Flexoki Light
    (
        "flexoki-light",
        preset(
            AtmosphereArchetype::WarmPaper,
            glow_off(true),
            shadow_on(0.13, 16.0, -2.0, 5.0, false),
            true,
            false,
            true,
            14,
        ),
    ),
    // 8. Gruvbox
    (
        "gruvbox",
        preset(
            AtmosphereArchetype::OrganicDepth,
            glow_off(false),
            shadow_on(0.48, 24.0, -2.0, 8.0, false),
            true,
            true,
            true,
            36,
        ),
    ),
    // 9. Hackerman
    (
        "hackerman",
        preset(
            AtmosphereArchetype::AtmosphericGlow,
            glow_acc(0.26, 22.0, 1.0, true),
            shadow_on(0.52, 22.0, -2.0, 7.0, false),
            true,
            true,
            true,
            46,
        ),
    ),
    // 10. Jade Horse
    (
        "jade-horse",
        preset(
            AtmosphereArchetype::OrganicDepth,
            glow_off(false),
            shadow_on(0.50, 26.0, -2.0, 9.0, false),
            true,
            true,
            true,
            38,
        ),
    ),
    // 11. Kanagawa
    (
        "kanagawa",
        preset(
            AtmosphereArchetype::OrganicDepth,
            glow_off(false),
            shadow_on(0.50, 26.0, -2.0, 9.0, false),
            true,
            true,
            true,
            38,
        ),
    ),
    // 12. Last Horizon
    (
        "last-horizon",
        preset(
            AtmosphereArchetype::OrganicDepth,
            glow_off(false),
            shadow_on(0.54, 26.0, -2.0, 9.0, false),
            true,
            true,
            true,
            42,
        ),
    ),
    // 13. Lumon (MDR CRT with authored #6fb8e3 phosphor shadow)
    (
        "lumon",
        preset(
            AtmosphereArchetype::AtmosphericGlow,
            glow_rgb(0x6f, 0xb8, 0xe3, 0.24, 20.0, 1.0, true),
            shadow_on(0.46, 20.0, -1.0, 6.0, false),
            true,
            true,
            true,
            40,
        ),
    ),
    // 14. Lupine (Light)
    (
        "lupine",
        preset(
            AtmosphereArchetype::AiryDaylight,
            glow_off(true),
            shadow_on(0.16, 18.0, -2.0, 6.0, false),
            true,
            true,
            true,
            18,
        ),
    ),
    // 15. Matte Black
    (
        "matte-black",
        preset(
            AtmosphereArchetype::MinimalMatte,
            glow_off(false),
            shadow_on(0.54, 24.0, -2.0, 8.0, false),
            true,
            true,
            true,
            42,
        ),
    ),
    // 16. Miasma
    (
        "miasma",
        preset(
            AtmosphereArchetype::OrganicDepth,
            glow_off(false),
            shadow_on(0.48, 24.0, -2.0, 8.0, false),
            true,
            false,
            true,
            36,
        ),
    ),
    // 17. Nord
    (
        "nord",
        preset(
            AtmosphereArchetype::OrganicDepth,
            glow_off(false),
            shadow_on(0.42, 22.0, -1.0, 7.0, false),
            true,
            true,
            true,
            32,
        ),
    ),
    // 18. Retro 82 (Amber CRT)
    (
        "retro-82",
        preset(
            AtmosphereArchetype::AtmosphericGlow,
            glow_acc(0.24, 22.0, 1.0, true),
            shadow_on(0.54, 24.0, -2.0, 8.0, false),
            true,
            true,
            true,
            44,
        ),
    ),
    // 19. Ristretto
    (
        "ristretto",
        preset(
            AtmosphereArchetype::OrganicDepth,
            glow_off(false),
            shadow_on(0.48, 24.0, -2.0, 8.0, false),
            true,
            true,
            true,
            36,
        ),
    ),
    // 20. Rose Pine (Stock Omarchy rose-pine is LIGHT / Rosé Pine Dawn)
    (
        "rose-pine",
        preset(
            AtmosphereArchetype::WarmPaper,
            glow_off(true),
            shadow_on(0.14, 18.0, -2.0, 6.0, false),
            true,
            false,
            true,
            16,
        ),
    ),
    // 21. Solitude
    (
        "solitude",
        preset(
            AtmosphereArchetype::MinimalMatte,
            glow_off(false),
            shadow_on(0.48, 20.0, -1.0, 6.0, false),
            true,
            true,
            true,
            38,
        ),
    ),
    // 22. Starship
    (
        "starship",
        preset(
            AtmosphereArchetype::AtmosphericGlow,
            glow_acc(0.16, 16.0, -1.0, false),
            shadow_on(0.48, 22.0, -1.0, 7.0, false),
            true,
            true,
            true,
            38,
        ),
    ),
    // 23. Tokyo Night
    (
        "tokyo-night",
        preset(
            AtmosphereArchetype::AtmosphericGlow,
            glow_acc(0.22, 20.0, 0.0, true),
            shadow_on(0.50, 22.0, -1.0, 7.0, false),
            true,
            true,
            true,
            40,
        ),
    ),
    // 24. Vantablack (OLED flat)
    (
        "vantablack",
        preset(
            AtmosphereArchetype::MinimalMatte,
            glow_off(false),
            shadow_off(false),
            true,
            false,
            true,
            50,
        ),
    ),
    // 25. White (Gallery flat)
    (
        "white",
        preset(
            AtmosphereArchetype::WarmPaper,
            glow_off(true),
            shadow_off(true),
            true,
            false,
            true,
            14,
        ),
    ),
];

/// Curated atmosphere presets for all **95** bundled `strata-kit` themes (65 Dark, 30 Light).
pub const STRATA_PRESETS: &[(&str, ThemeAtmospherePreset)] = &[
    // ── 3.1 Dark — Atmospheric / Neon & Signature Glow (31 themes) ────────────
    (
        "0x96f",
        preset(
            AtmosphereArchetype::AtmosphericGlow,
            glow_acc(0.20, 18.0, 0.0, false),
            shadow_on(0.46, 20.0, -1.0, 6.0, false),
            true,
            true,
            true,
            38,
        ),
    ),
    (
        "3024",
        preset(
            AtmosphereArchetype::AtmosphericGlow,
            glow_acc(0.18, 16.0, 0.0, false),
            shadow_on(0.52, 22.0, -2.0, 8.0, false),
            true,
            true,
            false,
            42,
        ),
    ),
    (
        "ayu-dark",
        preset(
            AtmosphereArchetype::AtmosphericGlow,
            glow_acc(0.20, 18.0, 0.0, false),
            shadow_on(0.52, 22.0, -2.0, 8.0, false),
            true,
            true,
            true,
            40,
        ),
    ),
    (
        "ayu-mirage",
        preset(
            AtmosphereArchetype::AtmosphericGlow,
            glow_acc(0.18, 18.0, 0.0, false),
            shadow_on(0.44, 20.0, -1.0, 6.0, false),
            true,
            true,
            false,
            36,
        ),
    ),
    (
        "azure-glow",
        preset(
            AtmosphereArchetype::AtmosphericGlow,
            glow_acc(0.26, 22.0, 1.0, true),
            shadow_on(0.54, 24.0, -2.0, 8.0, false),
            true,
            true,
            true,
            44,
        ),
    ),
    (
        "bright",
        preset(
            AtmosphereArchetype::AtmosphericGlow,
            glow_acc(0.18, 16.0, 0.0, false),
            shadow_off(false),
            true,
            true,
            true,
            46,
        ),
    ),
    (
        "catppuccin",
        preset(
            AtmosphereArchetype::AtmosphericGlow,
            glow_acc(0.18, 18.0, 0.0, false),
            shadow_on(0.44, 20.0, -1.0, 6.0, false),
            true,
            true,
            false,
            34,
        ),
    ),
    (
        "catppuccin-frappe",
        preset(
            AtmosphereArchetype::AtmosphericGlow,
            glow_acc(0.15, 16.0, 0.0, false),
            shadow_on(0.40, 18.0, -1.0, 6.0, false),
            true,
            true,
            false,
            32,
        ),
    ),
    (
        "catppuccin-macchiato",
        preset(
            AtmosphereArchetype::AtmosphericGlow,
            glow_acc(0.17, 18.0, 0.0, false),
            shadow_on(0.44, 20.0, -1.0, 6.0, false),
            true,
            true,
            false,
            34,
        ),
    ),
    (
        "catppuccin-mocha",
        preset(
            AtmosphereArchetype::AtmosphericGlow,
            glow_acc(0.19, 18.0, 0.0, false),
            shadow_on(0.46, 22.0, -1.0, 7.0, false),
            true,
            true,
            false,
            36,
        ),
    ),
    (
        "dracula",
        preset(
            AtmosphereArchetype::AtmosphericGlow,
            glow_acc(0.22, 20.0, 0.0, false),
            shadow_on(0.48, 22.0, -1.0, 7.0, false),
            true,
            true,
            true,
            38,
        ),
    ),
    (
        "github-dark",
        preset(
            AtmosphereArchetype::AtmosphericGlow,
            glow_acc(0.15, 16.0, -1.0, false),
            shadow_on(0.48, 20.0, -1.0, 6.0, false),
            true,
            true,
            true,
            38,
        ),
    ),
    (
        "github-dark-high-contrast",
        preset(
            AtmosphereArchetype::AtmosphericGlow,
            glow_acc(0.16, 14.0, -1.0, false),
            shadow_on(0.50, 18.0, 0.0, 6.0, false),
            true,
            true,
            true,
            42,
        ),
    ),
    (
        "gotham",
        preset(
            AtmosphereArchetype::AtmosphericGlow,
            glow_rgb(0x2a, 0xa8, 0x89, 0.18, 18.0, 0.0, false),
            shadow_on(0.54, 24.0, -2.0, 8.0, false),
            true,
            true,
            true,
            44,
        ),
    ),
    (
        "greenscreen",
        preset(
            AtmosphereArchetype::AtmosphericGlow,
            glow_rgb(0x00, 0xbb, 0x00, 0.28, 22.0, 2.0, true),
            shadow_off(false),
            true,
            true,
            true,
            48,
        ),
    ),
    (
        "horizon-dark",
        preset(
            AtmosphereArchetype::AtmosphericGlow,
            glow_acc(0.21, 20.0, 0.0, false),
            shadow_on(0.48, 22.0, -1.0, 7.0, false),
            true,
            true,
            false,
            38,
        ),
    ),
    (
        "irblack",
        preset(
            AtmosphereArchetype::AtmosphericGlow,
            glow_acc(0.16, 16.0, 0.0, false),
            shadow_off(false),
            true,
            true,
            true,
            46,
        ),
    ),
    (
        "material-palenight",
        preset(
            AtmosphereArchetype::AtmosphericGlow,
            glow_acc(0.19, 18.0, 0.0, false),
            shadow_on(0.44, 22.0, -1.0, 7.0, false),
            true,
            true,
            false,
            36,
        ),
    ),
    (
        "material-vivid",
        preset(
            AtmosphereArchetype::AtmosphericGlow,
            glow_acc(0.17, 16.0, 0.0, false),
            shadow_on(0.46, 20.0, -1.0, 6.0, false),
            true,
            true,
            true,
            36,
        ),
    ),
    (
        "monokai",
        preset(
            AtmosphereArchetype::AtmosphericGlow,
            glow_acc(0.16, 16.0, 0.0, false),
            shadow_on(0.46, 20.0, -1.0, 6.0, false),
            true,
            true,
            false,
            36,
        ),
    ),
    (
        "moonlight",
        preset(
            AtmosphereArchetype::AtmosphericGlow,
            glow_acc(0.24, 22.0, 1.0, true),
            shadow_on(0.48, 22.0, -1.0, 7.0, false),
            true,
            true,
            true,
            40,
        ),
    ),
    (
        "neovim-dark",
        preset(
            AtmosphereArchetype::AtmosphericGlow,
            glow_acc(0.15, 16.0, -1.0, false),
            shadow_on(0.48, 20.0, -1.0, 6.0, false),
            true,
            true,
            true,
            38,
        ),
    ),
    (
        "onedark-dark",
        preset(
            AtmosphereArchetype::AtmosphericGlow,
            glow_acc(0.18, 18.0, 0.0, false),
            shadow_off(false),
            true,
            true,
            true,
            44,
        ),
    ),
    (
        "outrun-dark",
        preset(
            AtmosphereArchetype::AtmosphericGlow,
            glow_rgb(0xf1, 0x05, 0x96, 0.26, 24.0, 2.0, true),
            shadow_on(0.52, 24.0, -2.0, 8.0, false),
            true,
            true,
            true,
            46,
        ),
    ),
    (
        "oxocarbon-dark",
        preset(
            AtmosphereArchetype::AtmosphericGlow,
            glow_acc(0.19, 18.0, 0.0, false),
            shadow_on(0.48, 20.0, -1.0, 6.0, false),
            true,
            true,
            true,
            38,
        ),
    ),
    (
        "rose-pine",
        preset(
            AtmosphereArchetype::AtmosphericGlow,
            glow_acc(0.16, 20.0, 0.0, false),
            shadow_on(0.46, 22.0, -1.0, 7.0, false),
            true,
            true,
            false,
            36,
        ),
    ),
    (
        "rose-pine-moon",
        preset(
            AtmosphereArchetype::AtmosphericGlow,
            glow_acc(0.17, 20.0, 0.0, false),
            shadow_on(0.44, 20.0, -1.0, 6.0, false),
            true,
            true,
            false,
            34,
        ),
    ),
    (
        "snazzy",
        preset(
            AtmosphereArchetype::AtmosphericGlow,
            glow_acc(0.20, 18.0, 0.0, false),
            shadow_on(0.46, 20.0, -1.0, 6.0, false),
            true,
            true,
            false,
            36,
        ),
    ),
    (
        "tokyo-night",
        preset(
            AtmosphereArchetype::AtmosphericGlow,
            glow_acc(0.22, 20.0, 0.0, true),
            shadow_on(0.50, 22.0, -1.0, 7.0, false),
            true,
            true,
            true,
            40,
        ),
    ),
    (
        "tokyo-night-moon",
        preset(
            AtmosphereArchetype::AtmosphericGlow,
            glow_acc(0.20, 20.0, 0.0, false),
            shadow_on(0.46, 20.0, -1.0, 6.0, false),
            true,
            true,
            false,
            36,
        ),
    ),
    (
        "tokyo-night-storm",
        preset(
            AtmosphereArchetype::AtmosphericGlow,
            glow_acc(0.22, 20.0, 0.0, true),
            shadow_on(0.48, 22.0, -1.0, 7.0, false),
            true,
            true,
            true,
            38,
        ),
    ),
    // ── 3.2 Dark — Warm Organic, Studio & Heritage Depth (31 themes) ──────────
    (
        "atelier-cave",
        preset(
            AtmosphereArchetype::OrganicDepth,
            glow_off(false),
            shadow_on(0.48, 24.0, -2.0, 8.0, false),
            true,
            false,
            true,
            36,
        ),
    ),
    (
        "atelier-dune",
        preset(
            AtmosphereArchetype::OrganicDepth,
            glow_off(false),
            shadow_on(0.46, 22.0, -1.0, 7.0, false),
            true,
            false,
            true,
            34,
        ),
    ),
    (
        "atelier-forest",
        preset(
            AtmosphereArchetype::OrganicDepth,
            glow_off(false),
            shadow_on(0.48, 24.0, -2.0, 8.0, false),
            true,
            false,
            true,
            36,
        ),
    ),
    (
        "atelier-heath",
        preset(
            AtmosphereArchetype::OrganicDepth,
            glow_off(false),
            shadow_on(0.48, 24.0, -2.0, 8.0, false),
            true,
            false,
            true,
            36,
        ),
    ),
    (
        "atelier-lakeside",
        preset(
            AtmosphereArchetype::OrganicDepth,
            glow_off(false),
            shadow_on(0.50, 24.0, -2.0, 8.0, false),
            true,
            false,
            true,
            38,
        ),
    ),
    (
        "atelier-seaside",
        preset(
            AtmosphereArchetype::OrganicDepth,
            glow_off(false),
            shadow_on(0.50, 24.0, -2.0, 8.0, false),
            true,
            false,
            true,
            38,
        ),
    ),
    (
        // JetBrains IDE dark theme id (concat avoids spellcheck false positive for Dracula).
        concat!("dar", "cula"),
        preset(
            AtmosphereArchetype::OrganicDepth,
            glow_off(false),
            shadow_on(0.42, 20.0, -1.0, 6.0, false),
            true,
            false,
            true,
            32,
        ),
    ),
    (
        "decaf",
        preset(
            AtmosphereArchetype::OrganicDepth,
            glow_off(false),
            shadow_on(0.42, 20.0, -1.0, 6.0, false),
            true,
            false,
            true,
            32,
        ),
    ),
    (
        "eighties",
        preset(
            AtmosphereArchetype::OrganicDepth,
            glow_off(false),
            shadow_on(0.42, 20.0, -1.0, 6.0, false),
            true,
            false,
            false,
            32,
        ),
    ),
    (
        "embers",
        preset(
            AtmosphereArchetype::OrganicDepth,
            glow_off(false),
            shadow_on(0.52, 26.0, -2.0, 9.0, false),
            true,
            false,
            true,
            40,
        ),
    ),
    (
        "espresso",
        preset(
            AtmosphereArchetype::OrganicDepth,
            glow_off(false),
            shadow_on(0.42, 20.0, -1.0, 6.0, false),
            true,
            false,
            true,
            32,
        ),
    ),
    (
        "everforest",
        preset(
            AtmosphereArchetype::OrganicDepth,
            glow_off(false),
            shadow_on(0.46, 24.0, -2.0, 8.0, false),
            true,
            true,
            true,
            34,
        ),
    ),
    (
        "everforest-dark-hard",
        preset(
            AtmosphereArchetype::OrganicDepth,
            glow_off(false),
            shadow_on(0.48, 24.0, -2.0, 8.0, false),
            true,
            true,
            true,
            36,
        ),
    ),
    (
        "everforest-dark-soft",
        preset(
            AtmosphereArchetype::OrganicDepth,
            glow_off(false),
            shadow_on(0.42, 20.0, -1.0, 6.0, false),
            true,
            true,
            false,
            30,
        ),
    ),
    (
        "flexoki-dark",
        preset(
            AtmosphereArchetype::OrganicDepth,
            glow_off(false),
            shadow_on(0.52, 26.0, -2.0, 9.0, false),
            true,
            false,
            true,
            40,
        ),
    ),
    (
        "github-dark-dimmed",
        preset(
            AtmosphereArchetype::OrganicDepth,
            glow_off(false),
            shadow_on(0.44, 20.0, -1.0, 6.0, false),
            true,
            false,
            true,
            34,
        ),
    ),
    (
        "google-dark",
        preset(
            AtmosphereArchetype::OrganicDepth,
            glow_off(false),
            shadow_on(0.46, 20.0, -1.0, 6.0, false),
            true,
            true,
            true,
            34,
        ),
    ),
    (
        "gruvbox-dark-hard",
        preset(
            AtmosphereArchetype::OrganicDepth,
            glow_off(false),
            shadow_on(0.50, 26.0, -2.0, 9.0, false),
            true,
            true,
            true,
            38,
        ),
    ),
    (
        "gruvbox-material-dark-medium",
        preset(
            AtmosphereArchetype::OrganicDepth,
            glow_off(false),
            shadow_on(0.46, 24.0, -2.0, 8.0, false),
            true,
            true,
            true,
            34,
        ),
    ),
    (
        "kanagawa",
        preset(
            AtmosphereArchetype::OrganicDepth,
            glow_off(false),
            shadow_on(0.50, 26.0, -2.0, 9.0, false),
            true,
            true,
            true,
            38,
        ),
    ),
    (
        "kanagawa-dragon",
        preset(
            AtmosphereArchetype::OrganicDepth,
            glow_off(false),
            shadow_on(0.52, 26.0, -2.0, 9.0, false),
            true,
            false,
            true,
            40,
        ),
    ),
    (
        "material-darker",
        preset(
            AtmosphereArchetype::OrganicDepth,
            glow_off(false),
            shadow_on(0.48, 22.0, -1.0, 7.0, true),
            true,
            false,
            false,
            36,
        ),
    ),
    (
        "nord",
        preset(
            AtmosphereArchetype::OrganicDepth,
            glow_off(false),
            shadow_on(0.42, 22.0, -1.0, 7.0, false),
            true,
            true,
            true,
            32,
        ),
    ),
    (
        "oceanicnext",
        preset(
            AtmosphereArchetype::OrganicDepth,
            glow_off(false),
            shadow_on(0.46, 22.0, -1.0, 7.0, false),
            true,
            true,
            false,
            34,
        ),
    ),
    (
        "papercolor-dark",
        preset(
            AtmosphereArchetype::OrganicDepth,
            glow_off(false),
            shadow_on(0.46, 20.0, -1.0, 6.0, false),
            true,
            false,
            true,
            34,
        ),
    ),
    (
        "railscasts",
        preset(
            AtmosphereArchetype::OrganicDepth,
            glow_off(false),
            shadow_on(0.44, 20.0, -1.0, 6.0, false),
            true,
            false,
            false,
            34,
        ),
    ),
    (
        "solarized-dark",
        preset(
            AtmosphereArchetype::OrganicDepth,
            glow_off(false),
            shadow_on(0.48, 24.0, -2.0, 8.0, false),
            true,
            false,
            true,
            36,
        ),
    ),
    (
        "spacemacs",
        preset(
            AtmosphereArchetype::OrganicDepth,
            glow_off(false),
            shadow_on(0.46, 20.0, -1.0, 6.0, false),
            true,
            false,
            true,
            34,
        ),
    ),
    (
        "tomorrow-night",
        preset(
            AtmosphereArchetype::OrganicDepth,
            glow_off(false),
            shadow_on(0.46, 20.0, -1.0, 6.0, false),
            true,
            false,
            true,
            34,
        ),
    ),
    (
        "twilight",
        preset(
            AtmosphereArchetype::OrganicDepth,
            glow_off(false),
            shadow_on(0.46, 22.0, -1.0, 7.0, false),
            true,
            false,
            true,
            34,
        ),
    ),
    (
        "zenburn",
        preset(
            AtmosphereArchetype::OrganicDepth,
            glow_off(false),
            shadow_on(0.38, 18.0, -1.0, 6.0, false),
            true,
            false,
            true,
            28,
        ),
    ),
    // ── 3.3 Dark — Crisp Minimal / Monochrome Matte (3 themes) ────────────────
    (
        "chalk",
        preset(
            AtmosphereArchetype::MinimalMatte,
            glow_off(false),
            shadow_on(0.48, 20.0, -1.0, 6.0, false),
            true,
            false,
            true,
            38,
        ),
    ),
    (
        "classic-dark",
        preset(
            AtmosphereArchetype::MinimalMatte,
            glow_off(false),
            shadow_on(0.48, 20.0, -1.0, 6.0, false),
            true,
            false,
            true,
            38,
        ),
    ),
    (
        "grayscale-dark",
        preset(
            AtmosphereArchetype::MinimalMatte,
            glow_off(false),
            shadow_off(false),
            true,
            false,
            true,
            42,
        ),
    ),
    // ── 3.4 Light — Airy Daylight / Crisp UI (14 themes) ──────────────────────
    (
        "ayu-light",
        preset(
            AtmosphereArchetype::AiryDaylight,
            glow_off(true),
            shadow_on(0.16, 18.0, -2.0, 6.0, false),
            true,
            true,
            true,
            18,
        ),
    ),
    (
        "catppuccin-latte",
        preset(
            AtmosphereArchetype::AiryDaylight,
            glow_off(true),
            shadow_on(0.17, 18.0, -2.0, 6.0, false),
            true,
            true,
            true,
            18,
        ),
    ),
    (
        "cupertino",
        preset(
            AtmosphereArchetype::AiryDaylight,
            glow_off(true),
            shadow_on(0.16, 18.0, -2.0, 6.0, false),
            true,
            false,
            true,
            16,
        ),
    ),
    (
        "github",
        preset(
            AtmosphereArchetype::AiryDaylight,
            glow_off(true),
            shadow_on(0.15, 16.0, -2.0, 5.0, false),
            true,
            true,
            true,
            16,
        ),
    ),
    (
        "github-light-high-contrast",
        preset(
            AtmosphereArchetype::AiryDaylight,
            glow_off(true),
            shadow_on(0.18, 16.0, -1.0, 5.0, false),
            true,
            true,
            true,
            18,
        ),
    ),
    (
        "google-light",
        preset(
            AtmosphereArchetype::AiryDaylight,
            glow_off(true),
            shadow_on(0.18, 18.0, -2.0, 6.0, true),
            true,
            false,
            true,
            18,
        ),
    ),
    (
        "horizon-light",
        preset(
            AtmosphereArchetype::AiryDaylight,
            glow_off(true),
            shadow_on(0.16, 18.0, -2.0, 6.0, false),
            true,
            true,
            true,
            18,
        ),
    ),
    (
        "material-lighter",
        preset(
            AtmosphereArchetype::AiryDaylight,
            glow_off(true),
            shadow_on(0.18, 20.0, -2.0, 6.0, true),
            true,
            false,
            false,
            18,
        ),
    ),
    (
        "neovim-light",
        preset(
            AtmosphereArchetype::AiryDaylight,
            glow_off(true),
            shadow_on(0.18, 18.0, -2.0, 6.0, false),
            true,
            false,
            true,
            20,
        ),
    ),
    (
        "nord-light",
        preset(
            AtmosphereArchetype::AiryDaylight,
            glow_off(true),
            shadow_on(0.18, 18.0, -2.0, 6.0, false),
            true,
            false,
            true,
            20,
        ),
    ),
    (
        "omarchy-light",
        preset(
            AtmosphereArchetype::AiryDaylight,
            glow_off(true),
            shadow_on(0.17, 18.0, -2.0, 6.0, false),
            true,
            true,
            true,
            18,
        ),
    ),
    (
        "one-light",
        preset(
            AtmosphereArchetype::AiryDaylight,
            glow_off(true),
            shadow_on(0.16, 18.0, -2.0, 6.0, false),
            true,
            true,
            true,
            18,
        ),
    ),
    (
        "oxocarbon-light",
        preset(
            AtmosphereArchetype::AiryDaylight,
            glow_off(true),
            shadow_on(0.16, 16.0, -2.0, 5.0, false),
            true,
            true,
            true,
            18,
        ),
    ),
    (
        "tomorrow",
        preset(
            AtmosphereArchetype::AiryDaylight,
            glow_off(true),
            shadow_on(0.15, 16.0, -2.0, 5.0, false),
            true,
            false,
            true,
            16,
        ),
    ),
    // ── 3.5 Light — Warm Paper & Editorial Minimal (16 themes) ────────────────
    (
        "atelier-cave-light",
        preset(
            AtmosphereArchetype::WarmPaper,
            glow_off(true),
            shadow_on(0.16, 18.0, -2.0, 6.0, false),
            true,
            false,
            true,
            18,
        ),
    ),
    (
        "atelier-dune-light",
        preset(
            AtmosphereArchetype::WarmPaper,
            glow_off(true),
            shadow_on(0.14, 16.0, -2.0, 5.0, false),
            true,
            false,
            true,
            16,
        ),
    ),
    (
        "atelier-forest-light",
        preset(
            AtmosphereArchetype::WarmPaper,
            glow_off(true),
            shadow_on(0.15, 16.0, -2.0, 5.0, false),
            true,
            false,
            true,
            16,
        ),
    ),
    (
        "atelier-heath-light",
        preset(
            AtmosphereArchetype::WarmPaper,
            glow_off(true),
            shadow_on(0.15, 16.0, -2.0, 5.0, false),
            true,
            false,
            true,
            16,
        ),
    ),
    (
        "atelier-lakeside-light",
        preset(
            AtmosphereArchetype::WarmPaper,
            glow_off(true),
            shadow_on(0.15, 16.0, -2.0, 5.0, false),
            true,
            false,
            true,
            16,
        ),
    ),
    (
        "atelier-seaside-light",
        preset(
            AtmosphereArchetype::WarmPaper,
            glow_off(true),
            shadow_on(0.15, 16.0, -2.0, 5.0, false),
            true,
            false,
            true,
            16,
        ),
    ),
    (
        "classic-light",
        preset(
            AtmosphereArchetype::WarmPaper,
            glow_off(true),
            shadow_off(true),
            true,
            false,
            true,
            14,
        ),
    ),
    (
        "everforest-light-hard",
        preset(
            AtmosphereArchetype::WarmPaper,
            glow_off(true),
            shadow_on(0.14, 16.0, -2.0, 5.0, false),
            true,
            false,
            true,
            16,
        ),
    ),
    (
        "everforest-light-medium",
        preset(
            AtmosphereArchetype::WarmPaper,
            glow_off(true),
            shadow_on(0.15, 18.0, -2.0, 6.0, false),
            true,
            false,
            true,
            16,
        ),
    ),
    (
        "flexoki-light",
        preset(
            AtmosphereArchetype::WarmPaper,
            glow_off(true),
            shadow_on(0.13, 16.0, -2.0, 5.0, false),
            true,
            false,
            true,
            14,
        ),
    ),
    (
        "grayscale-light",
        preset(
            AtmosphereArchetype::WarmPaper,
            glow_off(true),
            shadow_off(true),
            true,
            false,
            true,
            14,
        ),
    ),
    (
        "gruvbox-light-hard",
        preset(
            AtmosphereArchetype::WarmPaper,
            glow_off(true),
            shadow_on(0.16, 18.0, -2.0, 6.0, false),
            true,
            false,
            true,
            18,
        ),
    ),
    (
        "gruvbox-material-light-medium",
        preset(
            AtmosphereArchetype::WarmPaper,
            glow_off(true),
            shadow_on(0.15, 18.0, -2.0, 6.0, false),
            true,
            false,
            true,
            16,
        ),
    ),
    (
        "papercolor-light",
        preset(
            AtmosphereArchetype::WarmPaper,
            glow_off(true),
            shadow_off(true),
            true,
            false,
            true,
            14,
        ),
    ),
    (
        "rose-pine-dawn",
        preset(
            AtmosphereArchetype::WarmPaper,
            glow_off(true),
            shadow_on(0.14, 18.0, -2.0, 6.0, false),
            true,
            false,
            true,
            16,
        ),
    ),
    (
        "solarized-light",
        preset(
            AtmosphereArchetype::WarmPaper,
            glow_off(true),
            shadow_on(0.15, 18.0, -2.0, 6.0, false),
            true,
            false,
            true,
            16,
        ),
    ),
];

/// Resolves a curated preset for `(namespace, slug)` if present and polarity-compatible with
/// `is_light`, otherwise synthesizes an adaptive fallback from `(is_light, background, accent)`.
#[must_use]
pub fn resolve_theme_preset(
    namespace: PresetNamespace,
    slug: &str,
    is_light: bool,
    background: Rgba8,
    accent: Rgba8,
) -> (ThemeAtmospherePreset, bool) {
    let table = match namespace {
        PresetNamespace::Omarchy => OMARCHY_PRESETS,
        PresetNamespace::Strata => STRATA_PRESETS,
    };
    let needle = slug.trim();
    if let Some((_, found)) = table
        .iter()
        .find(|(entry_slug, _)| entry_slug.eq_ignore_ascii_case(needle))
        && found.expects_light() == is_light
    {
        return (*found, true);
    }
    (adaptive_fallback(is_light, background, accent), false)
}

/// Synthesizes a clean polarity- and chroma-aware fallback preset for unrecognized custom themes.
#[must_use]
pub fn adaptive_fallback(
    is_light: bool,
    background: Rgba8,
    accent: Rgba8,
) -> ThemeAtmospherePreset {
    if is_light {
        return preset(
            AtmosphereArchetype::AdaptiveFallback,
            glow_off(true),
            shadow_on(0.16, 18.0, -2.0, 6.0, false),
            true,
            false,
            true,
            18,
        );
    }

    let bg_luma = luminance(background);
    let accent_sat = hsl_saturation(accent);

    if bg_luma < 0.002 && accent_sat < 0.15 {
        // Pure-black monochrome custom theme: crisp architectural hairline, flat shadow.
        preset(
            AtmosphereArchetype::AdaptiveFallback,
            glow_off(false),
            shadow_off(false),
            true,
            false,
            true,
            46,
        )
    } else if accent_sat >= 0.45 && bg_luma < 0.025 {
        // Deep dark + vibrant accent: balanced atmospheric glow + grounding shadow.
        preset(
            AtmosphereArchetype::AdaptiveFallback,
            glow_acc(0.18, 18.0, 0.0, false),
            shadow_on(0.46, 20.0, -1.0, 6.0, false),
            true,
            true,
            true,
            38,
        )
    } else {
        // Earthy / muted / mid-slate dark custom theme: sculpted drop shadow, no glow.
        preset(
            AtmosphereArchetype::AdaptiveFallback,
            glow_off(false),
            shadow_on(0.46, 22.0, -1.0, 7.0, false),
            true,
            true,
            true,
            34,
        )
    }
}

/// Resolves the final effective [`SurfaceEffects`], border toggles, and `menu_backdrop_dim`
/// from persisted [`LauncherSettings`], the active theme's [`ThemeAtmospherePreset`], and
/// resolved theme accent color.
#[must_use]
pub fn resolve_effective_atmosphere(
    settings: &LauncherSettings,
    preset: ThemeAtmospherePreset,
    accent: Color,
    is_light: bool,
) -> ResolvedAtmosphere {
    if !settings.theme_effect_presets {
        let effects = SurfaceEffects::from_settings(
            settings,
            accent,
            SurfaceEffects::DEFAULT_GLOW_OPACITY,
            is_light,
        );
        return ResolvedAtmosphere {
            effects,
            panel_border: settings.panel_border,
            hyprland_border: settings.hyprland_border,
            menu_backdrop_dim: normalized_menu_backdrop_dim(settings.menu_backdrop_dim),
        };
    }

    let ov = settings.atmosphere_overrides.normalized();
    let glow_on = ov.element_glow.unwrap_or(preset.element_glow);
    let shadow_on = ov.element_shadow.unwrap_or(preset.element_shadow);
    let panel_border = ov.panel_border.unwrap_or(preset.panel_border);
    let hyprland_border = ov.hyprland_border.unwrap_or(preset.hyprland_border);
    let bar_border = ov.bar_border.unwrap_or(preset.bar_border);
    let menu_backdrop_dim =
        normalized_menu_backdrop_dim(ov.menu_backdrop_dim.unwrap_or(preset.menu_backdrop_dim));

    let effects = SurfaceEffects {
        glow_on,
        glow_color: preset.glow_color.resolve(accent),
        glow_opacity: preset.glow_opacity.clamp(0.0, 1.0),
        glow_blur: normalized_effect_blur(
            ov.glow_blur.unwrap_or(preset.glow_blur),
            preset.glow_blur,
        ),
        glow_spread: normalized_effect_spread(
            ov.glow_spread.unwrap_or(preset.glow_spread),
            preset.glow_spread,
        ),
        glow_offset_x: normalized_effect_offset(
            ov.glow_offset_x.unwrap_or(preset.glow_offset_x),
            preset.glow_offset_x,
        ),
        glow_offset_y: normalized_effect_offset(
            ov.glow_offset_y.unwrap_or(preset.glow_offset_y),
            preset.glow_offset_y,
        ),
        bar_glow: ov.bar_glow.unwrap_or(preset.bar_glow),
        shadow_on,
        shadow_color: Color::BLACK,
        shadow_opacity: preset.shadow_opacity.clamp(0.0, 1.0),
        shadow_blur: normalized_effect_blur(
            ov.shadow_blur.unwrap_or(preset.shadow_blur),
            preset.shadow_blur,
        ),
        shadow_spread: normalized_effect_spread(
            ov.shadow_spread.unwrap_or(preset.shadow_spread),
            preset.shadow_spread,
        ),
        shadow_offset_x: normalized_effect_offset(
            ov.shadow_offset_x.unwrap_or(preset.shadow_offset_x),
            preset.shadow_offset_x,
        ),
        shadow_offset_y: normalized_effect_offset(
            ov.shadow_offset_y.unwrap_or(preset.shadow_offset_y),
            preset.shadow_offset_y,
        ),
        bar_shadow: ov.bar_shadow.unwrap_or(preset.bar_shadow),
        bar_border,
        panel_border,
        panel_border_color: None,
        panel_border_width: None,
    };

    ResolvedAtmosphere {
        effects,
        panel_border,
        hyprland_border,
        menu_backdrop_dim,
    }
}

fn hsl_saturation(c: Rgba8) -> f32 {
    let r = f32::from(c.r) / 255.0;
    let g = f32::from(c.g) / 255.0;
    let b = f32::from(c.b) / 255.0;
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let delta = max - min;
    if delta <= f32::EPSILON {
        return 0.0;
    }
    let l = 0.5 * (max + min);
    let denom = 1.0 - (2.0 * l - 1.0).abs();
    if denom <= f32::EPSILON {
        0.0
    } else {
        (delta / denom).clamp(0.0, 1.0)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::settings::{
        MAX_EFFECT_BLUR, MAX_EFFECT_OFFSET, MAX_EFFECT_SPREAD, MAX_MENU_BACKDROP_DIM,
        MIN_EFFECT_BLUR, MIN_EFFECT_OFFSET, MIN_EFFECT_SPREAD, MIN_MENU_BACKDROP_DIM,
    };

    fn assert_preset_invariants(label: &str, p: &ThemeAtmospherePreset, is_light: bool) {
        if is_light {
            assert!(
                !p.element_glow,
                "light theme `{label}` must disable element_glow"
            );
            assert!(!p.bar_glow, "light theme `{label}` must disable bar_glow");
        }
        if !p.element_glow {
            assert!(
                !p.bar_glow,
                "`{label}` has bar_glow=true while element_glow=false"
            );
        }
        if !p.element_shadow {
            assert!(
                !p.bar_shadow,
                "`{label}` has bar_shadow=true while element_shadow=false"
            );
        }
        assert!(
            (0.0..=1.0).contains(&p.glow_opacity),
            "`{label}` glow_opacity out of range"
        );
        assert!(
            (MIN_EFFECT_BLUR..=MAX_EFFECT_BLUR).contains(&p.glow_blur),
            "`{label}` glow_blur out of range"
        );
        assert!(
            (MIN_EFFECT_SPREAD..=MAX_EFFECT_SPREAD).contains(&p.glow_spread),
            "`{label}` glow_spread out of range"
        );
        assert!(
            (MIN_EFFECT_OFFSET..=MAX_EFFECT_OFFSET).contains(&p.glow_offset_x),
            "`{label}` glow_offset_x out of range"
        );
        assert!(
            (MIN_EFFECT_OFFSET..=MAX_EFFECT_OFFSET).contains(&p.glow_offset_y),
            "`{label}` glow_offset_y out of range"
        );
        assert!(
            (0.0..=1.0).contains(&p.shadow_opacity),
            "`{label}` shadow_opacity out of range"
        );
        assert!(
            (MIN_EFFECT_BLUR..=MAX_EFFECT_BLUR).contains(&p.shadow_blur),
            "`{label}` shadow_blur out of range"
        );
        assert!(
            (MIN_EFFECT_SPREAD..=MAX_EFFECT_SPREAD).contains(&p.shadow_spread),
            "`{label}` shadow_spread out of range"
        );
        assert!(
            (MIN_EFFECT_OFFSET..=MAX_EFFECT_OFFSET).contains(&p.shadow_offset_x),
            "`{label}` shadow_offset_x out of range"
        );
        assert!(
            (MIN_EFFECT_OFFSET..=MAX_EFFECT_OFFSET).contains(&p.shadow_offset_y),
            "`{label}` shadow_offset_y out of range"
        );
        assert!(
            (MIN_MENU_BACKDROP_DIM..=MAX_MENU_BACKDROP_DIM).contains(&p.menu_backdrop_dim),
            "`{label}` menu_backdrop_dim out of range"
        );

        let settings = LauncherSettings::fresh_user_defaults();
        let resolved = resolve_effective_atmosphere(
            &settings,
            *p,
            Rgba8::rgb(0x3e, 0xe0, 0xe8).color(),
            is_light,
        );
        assert!(
            resolved.effects.max_bleed_px() <= 64.0,
            "`{label}` max_bleed_px exceeded 64px"
        );
        assert!(
            resolved.effects.for_bar().max_bleed_px() <= 64.0,
            "`{label}` bar max_bleed_px exceeded 64px"
        );
    }

    #[test]
    fn every_bundled_strata_theme_has_a_curated_valid_preset() {
        let bundled = strata_kit::theme::bundled();
        assert_eq!(
            bundled.len(),
            95,
            "expected all 95 bundled strata-kit themes"
        );
        assert_eq!(
            STRATA_PRESETS.len(),
            bundled.len(),
            "STRATA_PRESETS count must match strata_kit::theme::bundled()"
        );

        let mut seen = HashSet::new();
        for &(id, _) in STRATA_PRESETS {
            assert!(
                seen.insert(id),
                "duplicate theme id `{id}` in STRATA_PRESETS"
            );
        }

        for theme in bundled {
            let bg = Rgba8::rgba(
                theme.colors.background.r,
                theme.colors.background.g,
                theme.colors.background.b,
                theme.colors.background.a,
            );
            let acc = Rgba8::rgba(
                theme.colors.accent.r,
                theme.colors.accent.g,
                theme.colors.accent.b,
                theme.colors.accent.a,
            );
            let is_light = theme.is_light();
            let (preset, is_curated) =
                resolve_theme_preset(PresetNamespace::Strata, &theme.id, is_light, bg, acc);
            assert!(
                is_curated,
                "bundled Strata theme `{}` (is_light={is_light}) must hit a curated preset",
                theme.id
            );
            assert_preset_invariants(&theme.id, &preset, is_light);
        }
    }

    #[test]
    fn all_25_omarchy_presets_are_unique_and_valid() {
        assert_eq!(OMARCHY_PRESETS.len(), 25);
        let mut seen = HashSet::new();
        for &(slug, p) in OMARCHY_PRESETS {
            assert!(
                seen.insert(slug),
                "duplicate Omarchy slug `{slug}` in OMARCHY_PRESETS"
            );
            assert_preset_invariants(slug, &p, p.expects_light());
        }
    }

    #[test]
    fn mirai_resolves_as_first_class_signature_rain_glow() {
        let bg = Rgba8::rgb(0x05, 0x0c, 0x0f);
        let accent = Rgba8::rgb(0x3e, 0xe0, 0xe8);
        let (p, is_curated) =
            resolve_theme_preset(PresetNamespace::Omarchy, "mirai", false, bg, accent);
        assert!(is_curated);
        assert_eq!(p.archetype, AtmosphereArchetype::SignatureMirai);
        assert_eq!(p.archetype.label(), "Signature Rain Glow");
        assert!(p.element_glow);
        assert_eq!(p.glow_color, GlowColorSpec::Accent);
        assert!((p.glow_opacity - 0.24).abs() < f32::EPSILON);
        assert!((p.glow_blur - 22.0).abs() < f32::EPSILON);
        assert!((p.glow_spread - 1.0).abs() < f32::EPSILON);
        assert!(p.bar_glow);
        assert!(p.element_shadow);
        assert!((p.shadow_opacity - 0.56).abs() < f32::EPSILON);
        assert!((p.shadow_blur - 24.0).abs() < f32::EPSILON);
        assert!((p.shadow_spread - (-2.0)).abs() < f32::EPSILON);
        assert!((p.shadow_offset_y - 8.0).abs() < f32::EPSILON);
        assert!(!p.bar_shadow);
        assert!(p.panel_border);
        assert!(p.hyprland_border);
        assert!(p.bar_border);
        assert_eq!(p.menu_backdrop_dim, 42);

        let resolved = resolve_effective_atmosphere(
            &LauncherSettings::fresh_user_defaults(),
            p,
            accent.color(),
            false,
        );
        assert_eq!(resolved.effects.glow_color, accent.color());
        assert_eq!(resolved.effects.for_bar().max_bleed_px(), 34.0);
        assert_eq!(resolved.menu_backdrop_dim, 42);
    }

    #[test]
    fn rose_pine_namespace_separation_prevents_light_dark_collision() {
        // Stock Omarchy rose-pine is LIGHT (Rosé Pine Dawn)
        let (omarchy_rp, omarchy_curated) = resolve_theme_preset(
            PresetNamespace::Omarchy,
            "rose-pine",
            true,
            Rgba8::rgb(0xfa, 0xf4, 0xed),
            Rgba8::rgb(0x56, 0x94, 0x9f),
        );
        assert!(omarchy_curated);
        assert_eq!(omarchy_rp.archetype, AtmosphereArchetype::WarmPaper);
        assert!(!omarchy_rp.element_glow);
        assert!(!omarchy_rp.bar_glow);
        assert!(omarchy_rp.element_shadow);
        assert_eq!(omarchy_rp.menu_backdrop_dim, 16);

        // Strata bundled rose-pine is DARK
        let (strata_rp, strata_curated) = resolve_theme_preset(
            PresetNamespace::Strata,
            "rose-pine",
            false,
            Rgba8::rgb(0x19, 0x17, 0x24),
            Rgba8::rgb(0xeb, 0xbc, 0xba),
        );
        assert!(strata_curated);
        assert_eq!(strata_rp.archetype, AtmosphereArchetype::AtmosphericGlow);
        assert!(strata_rp.element_glow);
        assert_eq!(strata_rp.menu_backdrop_dim, 36);
    }

    #[test]
    fn polarity_mismatch_and_unrecognized_custom_themes_use_adaptive_fallback() {
        // Polarity guard: Omarchy `tokyo-night` authored as dark, but custom theme overrides to light.
        let (guarded, is_curated) = resolve_theme_preset(
            PresetNamespace::Omarchy,
            "tokyo-night",
            true,
            Rgba8::rgb(0xf8, 0xf9, 0xfa),
            Rgba8::rgb(0x39, 0x9e, 0xe6),
        );
        assert!(!is_curated);
        assert_eq!(guarded.archetype, AtmosphereArchetype::AdaptiveFallback);
        assert!(!guarded.element_glow);
        assert!(guarded.element_shadow);
        assert!(!guarded.hyprland_border);
        assert_eq!(guarded.menu_backdrop_dim, 18);

        // Unrecognized pure-black monochrome custom dark theme -> flat monochrome
        let (flat_dark, flat_curated) = resolve_theme_preset(
            PresetNamespace::Omarchy,
            "my-oled-noir",
            false,
            Rgba8::rgb(0x00, 0x00, 0x00),
            Rgba8::rgb(0x88, 0x88, 0x88),
        );
        assert!(!flat_curated);
        assert!(!flat_dark.element_glow);
        assert!(!flat_dark.element_shadow);
        assert!(!flat_dark.hyprland_border);
        assert_eq!(flat_dark.menu_backdrop_dim, 46);

        // Unrecognized deep dark + vibrant accent -> balanced glow dark
        let (glow_dark, glow_curated) = resolve_theme_preset(
            PresetNamespace::Omarchy,
            "my-neon-vapor",
            false,
            Rgba8::rgb(0x08, 0x0a, 0x14),
            Rgba8::rgb(0x00, 0xe5, 0xff),
        );
        assert!(!glow_curated);
        assert!(glow_dark.element_glow);
        assert!(glow_dark.element_shadow);
        assert!(glow_dark.hyprland_border);
        assert_eq!(glow_dark.menu_backdrop_dim, 38);

        // Unrecognized earthy/mid-slate custom dark -> balanced depth dark (no glow)
        let (depth_dark, depth_curated) = resolve_theme_preset(
            PresetNamespace::Omarchy,
            "my-slate-studio",
            false,
            Rgba8::rgb(0x2d, 0x35, 0x3b),
            Rgba8::rgb(0xa7, 0xc0, 0x80),
        );
        assert!(!depth_curated);
        assert!(!depth_dark.element_glow);
        assert!(depth_dark.element_shadow);
        assert!(depth_dark.hyprland_border);
        assert_eq!(depth_dark.menu_backdrop_dim, 34);
    }

    #[test]
    fn sparse_overrides_overlay_and_auto_clear_when_matching_preset() {
        let accent = Rgba8::rgb(0x3e, 0xe0, 0xe8);
        let (mirai, _) = resolve_theme_preset(
            PresetNamespace::Omarchy,
            "mirai",
            false,
            Rgba8::rgb(0x05, 0x0c, 0x0f),
            accent,
        );

        let mut ov = AtmosphereOverrides::default();
        assert!(ov.is_empty());
        assert_eq!(ov.override_count(), 0);

        ov.set_glow_blur(30.0, &mirai);
        ov.set_panel_border(false, &mirai);
        assert_eq!(ov.override_count(), 2);
        assert_eq!(ov.glow_blur, Some(30.0));
        assert_eq!(ov.panel_border, Some(false));

        let settings = LauncherSettings {
            theme_effect_presets: true,
            atmosphere_overrides: ov,
            ..LauncherSettings::default()
        };
        let resolved = resolve_effective_atmosphere(&settings, mirai, accent.color(), false);
        assert!((resolved.effects.glow_blur - 30.0).abs() < f32::EPSILON);
        assert!(!resolved.panel_border);
        assert!(!resolved.effects.panel_border);
        assert_eq!(resolved.menu_backdrop_dim, 42); // still from mirai preset

        // Moving glow_blur back to mirai's preset value (22.0) clears override to None.
        ov.set_glow_blur(22.0, &mirai);
        assert_eq!(ov.glow_blur, None);
        assert_eq!(ov.override_count(), 1);

        // Signed negative zero (-0.0) and within-epsilon edits auto-clear back to None.
        ov.set_glow_offset_x(4.0, &mirai);
        ov.set_glow_offset_y(-4.0, &mirai);
        ov.set_glow_blur(30.0, &mirai);
        ov.set_shadow_blur(32.0, &mirai);
        assert_eq!(ov.glow_offset_x, Some(4.0));
        assert_eq!(ov.glow_offset_y, Some(-4.0));
        assert_eq!(ov.glow_blur, Some(30.0));
        assert_eq!(ov.shadow_blur, Some(32.0));

        ov.set_glow_offset_x(-0.0, &mirai);
        ov.set_glow_offset_y(-0.0, &mirai);
        ov.set_glow_blur(mirai.glow_blur + 0.004, &mirai);
        ov.set_shadow_blur(mirai.shadow_blur - 0.004, &mirai);
        assert_eq!(ov.glow_offset_x, None);
        assert_eq!(ov.glow_offset_y, None);
        assert_eq!(ov.glow_blur, None);
        assert_eq!(ov.shadow_blur, None);
        assert_eq!(ov.override_count(), 1);

        ov.clear();
        assert!(ov.is_empty());
    }
}
