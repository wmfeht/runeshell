use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use toml::de::{DeTable, DeValue};

use crate::color::{Rgba8, blend, contrast, luminance, readable, toward};
use crate::hyprland::{HyprlandBorder, MIN_HYPRLAND_BORDER_WIDTH};

const DEFAULT_DANGER: Rgba8 = Rgba8::rgb(0xef, 0x44, 0x44);

/// Strata's Omarchy theme surface variants.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OmarchyVariant {
    /// Uses `background` for the main surface and `dark_background` for recessed chrome.
    Lighter,
    /// Uses `dark_background` across the surface (Strata's default).
    #[default]
    Darker,
    /// Darker, with foregrounds and borders lifted to WCAG contrast targets.
    Contrast,
}

/// Semantic color set extracted from an Omarchy Quattro `colors.toml` theme.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PaletteColors {
    pub background: Rgba8,
    pub surface: Rgba8,
    pub text: Rgba8,
    pub dim_text: Rgba8,
    pub accent: Rgba8,
    pub danger: Rgba8,
    pub muted: Rgba8,
    pub highlight: Rgba8,
    pub border: Rgba8,
    pub is_light: bool,
}

/// Loaded Omarchy theme identity + resolved palette.
#[derive(Clone, Debug, PartialEq)]
pub struct OmarchyTheme {
    pub slug: String,
    pub name: String,
    pub colors: PaletteColors,
    pub hyprland_border: Option<HyprlandBorder>,
}

impl OmarchyTheme {
    /// Built-in Strata-inspired dark fallback when no Omarchy theme is available on disk.
    #[must_use]
    pub fn fallback_dark() -> Self {
        let background = Rgba8::rgb(0x0b, 0x10, 0x14);
        let surface = Rgba8::rgb(0x0f, 0x16, 0x1c);
        let text = Rgba8::rgb(0xe2, 0xe8, 0xf0);
        let accent = Rgba8::rgb(0x3e, 0xe0, 0xe8);
        Self {
            slug: "omarchy-default".to_owned(),
            name: "Omarchy Default".to_owned(),
            colors: PaletteColors {
                background,
                surface,
                text,
                dim_text: blend(background, text, 0.62),
                accent,
                danger: DEFAULT_DANGER,
                muted: blend(background, text, 0.10),
                highlight: blend(background, accent, 0.25),
                border: blend(background, text, 0.36),
                is_light: false,
            },
            hyprland_border: Some(HyprlandBorder::solid(accent, MIN_HYPRLAND_BORDER_WIDTH)),
        }
    }

    /// Parses an Omarchy Quattro `colors.toml` using Strata's mapping rules.
    #[must_use]
    pub fn parse(slug: &str, colors_toml: &str, variant: OmarchyVariant) -> Option<Self> {
        let doc = DeTable::parse(colors_toml).ok()?;
        let values = doc.get_ref();
        let get = |key: &str| match values.get(key).map(|v| v.get_ref()) {
            Some(DeValue::String(s)) => Rgba8::parse_hex(s),
            _ => None,
        };

        let background = get("background")?;
        let text = get("foreground")?;
        let accent = get("accent")?;
        let surface = get("dark_background").unwrap_or(background);
        let danger = get("color1")
            .or_else(|| get("red"))
            .unwrap_or(DEFAULT_DANGER);
        let muted = get("lighter_background")
            .filter(|&l| l != background)
            .unwrap_or_else(|| blend(background, text, 0.10));
        let highlight = get("selection").unwrap_or_else(|| blend(background, accent, 0.25));
        let border = get("muted").unwrap_or_else(|| blend(background, text, 0.36));
        let dim_text = blend(background, text, 0.62);

        let mode = match values.get("mode").map(|v| v.get_ref()) {
            Some(DeValue::String(s)) => Some(s.as_ref()),
            _ => None,
        };
        let is_light = match mode {
            Some("light") => true,
            Some("dark") => false,
            _ => luminance(background) > 0.45,
        };

        let mut colors = PaletteColors {
            background,
            surface,
            text,
            dim_text,
            accent,
            danger,
            muted,
            highlight,
            border,
            is_light,
        };

        if variant != OmarchyVariant::Lighter {
            colors.background = colors.surface;
        }
        if variant == OmarchyVariant::Contrast {
            raise_contrast(&mut colors);
        }

        let trimmed = slug.trim();
        let get_str = |key: &str| match values.get(key).map(|v| v.get_ref()) {
            Some(DeValue::String(s)) => Some(s.as_ref()),
            _ => None,
        };
        let hyprland_border = get_str("hyprland_active_border")
            .and_then(|raw| HyprlandBorder::parse_gradient(raw, MIN_HYPRLAND_BORDER_WIDTH))
            .or_else(|| {
                get_str("active_border_color")
                    .and_then(|raw| HyprlandBorder::parse_gradient(raw, MIN_HYPRLAND_BORDER_WIDTH))
            })
            .or_else(|| {
                Some(HyprlandBorder::solid(
                    colors.accent,
                    MIN_HYPRLAND_BORDER_WIDTH,
                ))
            });

        Some(Self {
            slug: trimmed.to_owned(),
            name: title_case(trimmed),
            colors,
            hyprland_border,
        })
    }

    /// Reads the active Omarchy theme from `$XDG_STATE_HOME/omarchy/current` (or `~/.local/state/omarchy/current`).
    #[must_use]
    pub fn load_current(variant: OmarchyVariant) -> Option<Self> {
        Self::load_from_dir(&omarchy_current_dir(), variant)
    }

    /// Converts a bundled `strata-kit` theme into an [`OmarchyTheme`] for unified look mapping.
    #[must_use]
    pub fn from_strata_theme(theme: &strata_kit::theme::Theme) -> Self {
        let conv = |c: strata_kit::theme::Rgba8| Rgba8::rgba(c.r, c.g, c.b, c.a);
        let c = &theme.colors;
        let accent = conv(c.accent);
        Self {
            slug: theme.id.clone(),
            name: theme.name.clone(),
            colors: PaletteColors {
                background: conv(c.background),
                surface: conv(c.surface),
                text: conv(c.text),
                dim_text: conv(c.dim_text),
                accent,
                danger: conv(c.danger),
                muted: conv(c.muted),
                highlight: conv(c.highlight),
                border: conv(c.border),
                is_light: theme.is_light(),
            },
            hyprland_border: Some(HyprlandBorder::solid(accent, MIN_HYPRLAND_BORDER_WIDTH)),
        }
    }

    /// Reads an Omarchy theme snapshot from a specific `current/` directory.
    #[must_use]
    pub fn load_from_dir(current_dir: &Path, variant: OmarchyVariant) -> Option<Self> {
        let slug = fs::read_to_string(current_dir.join("theme.name")).ok()?;
        let colors_toml = fs::read_to_string(current_dir.join("theme/colors.toml")).ok()?;
        Self::parse(&slug, &colors_toml, variant)
    }
}

/// Reads the raw active Omarchy `(slug, colors_toml)` pair from disk, if available.
#[must_use]
pub fn read_live_omarchy_raw() -> Option<(String, String)> {
    read_omarchy_raw_from(&omarchy_current_dir())
}

/// Reads raw `(slug, colors_toml)` from a specific Omarchy `current/` directory.
#[must_use]
pub fn read_omarchy_raw_from(current_dir: &Path) -> Option<(String, String)> {
    let slug = fs::read_to_string(current_dir.join("theme.name"))
        .ok()?
        .trim()
        .to_owned();
    if slug.is_empty() {
        return None;
    }
    let colors_toml = fs::read_to_string(current_dir.join("theme/colors.toml")).ok()?;
    Some((slug, colors_toml))
}

/// Resolves the active Omarchy `current/` theme directory (`$XDG_STATE_HOME/omarchy/current`,
/// falling back to `~/.local/state/omarchy/current` and `~/.config/omarchy/current`).
#[must_use]
pub fn omarchy_current_dir() -> PathBuf {
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map_or_else(|| PathBuf::from("/"), PathBuf::from);
    if let Some(state_home) = std::env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
        let candidate = PathBuf::from(state_home).join("omarchy/current");
        if candidate.join("theme/colors.toml").is_file() {
            return candidate;
        }
    }
    let state_default = home.join(".local/state/omarchy/current");
    if state_default.join("theme/colors.toml").is_file() {
        return state_default;
    }
    let config_legacy = home.join(".config/omarchy/current");
    if config_legacy.join("theme/colors.toml").is_file() {
        return config_legacy;
    }
    state_default
}

fn raise_contrast(c: &mut PaletteColors) {
    let (bg_pole, fg_pole) = if c.is_light {
        (Rgba8::WHITE, Rgba8::BLACK)
    } else {
        (Rgba8::BLACK, Rgba8::WHITE)
    };
    for surface in [
        &mut c.background,
        &mut c.surface,
        &mut c.muted,
        &mut c.highlight,
    ] {
        *surface = toward(*surface, bg_pole, |s| contrast(s, fg_pole) >= 7.0);
    }
    let surfaces = [c.background, c.surface, c.muted, c.highlight];
    c.text = readable(c.text, &surfaces, fg_pole, 7.0);
    c.dim_text = readable(c.dim_text, &surfaces, fg_pole, 4.5);
    c.accent = readable(c.accent, &surfaces, fg_pole, 4.5);
    c.danger = readable(c.danger, &surfaces, fg_pole, 4.5);
    c.border = readable(c.border, &surfaces, fg_pole, 3.0);
}

fn title_case(slug: &str) -> String {
    slug.split('-')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            chars
                .next()
                .map(|first| first.to_uppercase().collect::<String>() + chars.as_str())
                .unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_omarchy_quattro_colors_toml() {
        let sample = r##"
mode = "dark"
accent = "#3ee0e8"
selection = "#14404a"
muted = "#46676d"
background = "#071114"
dark_background = "#050c0f"
lighter_background = "#0f2529"
foreground = "#cde3e0"
hyprland_active_border = "#3ee0e8 #27b2b9 #108389 #914208 #c25c11 #f2751a 45deg"
red = "#f2552c"
"##;
        let theme = OmarchyTheme::parse("mirai", sample, OmarchyVariant::Darker).expect("parse");
        assert_eq!(theme.name, "Mirai");
        assert_eq!(theme.colors.background, Rgba8::rgb(0x05, 0x0c, 0x0f));
        assert_eq!(theme.colors.accent, Rgba8::rgb(0x3e, 0xe0, 0xe8));
        assert!(!theme.colors.is_light);
        let border = theme.hyprland_border.expect("hyprland border");
        assert!(border.is_gradient());
        assert_eq!(border.colors.len(), 6);
        assert!((border.angle_deg - 45.0).abs() < 0.001);
        assert_eq!(theme.colors.danger, Rgba8::rgb(0xf2, 0x55, 0x2c));
    }

    #[test]
    fn danger_prefers_color1_matching_strata_with_red_fallback() {
        let with_both = r##"
mode = "dark"
background = "#2d353b"
dark_background = "#21272c"
foreground = "#d3c6aa"
accent = "#a7c080"
color1 = "#e67e80"
red = "#ff0000"
"##;
        let theme =
            OmarchyTheme::parse("everforest", with_both, OmarchyVariant::Lighter).expect("parse");
        assert_eq!(theme.colors.danger, Rgba8::rgb(0xe6, 0x7e, 0x80));
        assert_eq!(theme.colors.background, Rgba8::rgb(0x2d, 0x35, 0x3b));
        assert_eq!(theme.colors.surface, Rgba8::rgb(0x21, 0x27, 0x2c));
    }
}
