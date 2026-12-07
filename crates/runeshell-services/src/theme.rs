//! Live Omarchy Quattro and bundled `strata-kit` theme resolution for `runeshell`.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use startmenu_style::{
    CornerRoundness, LauncherSettings, OmarchyVariant, SurfaceEffects, ThemeMode,
};
use strata_kit::look::Look;
use strata_kit::theme::{self, Theme, omarchy};
use strata_kit::transparency::Transparency;

#[cfg(test)]
mod tests;

/// Selects where the shell draws its active color palette from.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "kebab-case")]
pub enum ThemeSource {
    /// Follow Omarchy's live theme (`$XDG_STATE_HOME/omarchy/current/theme/colors.toml`),
    /// falling back to `strata-kit`'s default theme if Omarchy is absent.
    #[default]
    OmarchyLive,
    /// Use a specific bundled `strata-kit` theme by id.
    Bundled { id: String },
}

/// Raw on-disk Omarchy theme snapshot used for flicker-free change detection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveOmarchyDisk {
    pub slug: Option<String>,
    pub colors_toml: Option<String>,
}

impl LiveOmarchyDisk {
    /// Reads the live Omarchy theme files from the active XDG state directory.
    #[must_use]
    pub fn read_live() -> Option<Self> {
        Self::read_from(&omarchy_current_dir())
    }

    /// Reads the Omarchy theme files from an explicit directory (for deterministic tests).
    #[must_use]
    pub fn read_from(current_dir: &Path) -> Option<Self> {
        let name_path = current_dir.join("theme.name");
        let colors_path = current_dir.join("theme/colors.toml");
        if name_path.is_file() {
            // If `theme.name` exists, wait for a readable `colors.toml` rather than flashing fallback.
            let slug = fs::read_to_string(&name_path).ok()?.trim().to_owned();
            if slug.is_empty() {
                return None;
            }
            let colors_toml = fs::read_to_string(&colors_path).ok()?;
            Some(Self {
                slug: Some(slug),
                colors_toml: Some(colors_toml),
            })
        } else if colors_path.is_file() {
            let colors_toml = fs::read_to_string(&colors_path).ok()?;
            Some(Self {
                slug: Some("omarchy".to_owned()),
                colors_toml: Some(colors_toml),
            })
        } else {
            Some(Self {
                slug: None,
                colors_toml: None,
            })
        }
    }
}

/// Resolved theme metadata + Strata [`Look`] token bundle + [`SurfaceEffects`] for shell surfaces.
#[derive(Clone, Debug)]
pub struct ShellTheme {
    pub id: String,
    pub name: String,
    pub is_light: bool,
    pub from_omarchy: bool,
    pub look: Look,
    pub effects: SurfaceEffects,
}

/// Default shell corner roundness percentage (`85%`) used when no `settings.toml` exists yet,
/// preserving Strata's subtle chip/pill rounding while letting explicit `settings.toml` values
/// (including `0%` square corners) take full effect.
const DEFAULT_SHELL_CORNER_ROUNDNESS_PERCENT: u16 = 85;

/// Default [`LauncherSettings`] used by shell surfaces when no persisted `settings.toml` exists.
#[must_use]
pub(crate) fn default_shell_settings() -> LauncherSettings {
    LauncherSettings {
        corner_roundness: CornerRoundness::new(DEFAULT_SHELL_CORNER_ROUNDNESS_PERCENT),
        ..LauncherSettings::default()
    }
}

/// Loads live [`LauncherSettings`] from disk if a user settings file (or Strata seed) exists,
/// falling back to [`default_shell_settings`] when no config file is present.
#[must_use]
pub(crate) fn load_live_shell_settings() -> LauncherSettings {
    if let Some(path) = LauncherSettings::default_path()
        && let Ok(raw) = fs::read_to_string(&path)
    {
        return LauncherSettings::parse_tolerant(&raw);
    }
    if let Some(strata_path) = LauncherSettings::strata_seed_path()
        && let Ok(raw) = fs::read_to_string(&strata_path)
    {
        return LauncherSettings::parse_tolerant(&raw);
    }
    default_shell_settings()
}

impl ShellTheme {
    /// Resolves a [`ShellTheme`] from `source`, honoring live [`LauncherSettings`] from disk.
    #[must_use]
    pub fn load(source: &ThemeSource) -> Self {
        let settings = load_live_shell_settings();
        Self::load_from_dir_with_settings(source, &omarchy_current_dir(), &settings)
    }

    /// Resolves a [`ShellTheme`] using an explicit Omarchy directory and default shell settings
    /// (deterministic for unit tests, never reading `~/.config/omarchy-startmenu/settings.toml`).
    #[must_use]
    pub fn load_from_dir(source: &ThemeSource, omarchy_dir: &Path) -> Self {
        Self::load_from_dir_with_settings(source, omarchy_dir, &default_shell_settings())
    }

    /// Resolves a [`ShellTheme`] using an explicit Omarchy directory and explicit
    /// [`LauncherSettings`].
    #[must_use]
    pub fn load_from_dir_with_settings(
        source: &ThemeSource,
        omarchy_dir: &Path,
        settings: &LauncherSettings,
    ) -> Self {
        let settings = settings.clone().normalized();
        match source {
            ThemeSource::OmarchyLive => {
                if settings.mode == ThemeMode::Theme {
                    return Self::from_bundled_id_with_settings(&settings.theme, &settings);
                }
                if let Some(disk) = LiveOmarchyDisk::read_from(omarchy_dir)
                    && let (Some(slug), Some(raw)) =
                        (disk.slug.as_deref(), disk.colors_toml.as_deref())
                    && let Some(parsed) =
                        omarchy::theme(slug, raw, map_variant(settings.omarchy_variant(Some(slug))))
                {
                    return Self::from_strata_theme_with_settings(&parsed, true, &settings);
                }
                Self::from_bundled_id_with_settings(&settings.theme, &settings)
            }
            ThemeSource::Bundled { id } => Self::from_bundled_id_with_settings(id, &settings),
        }
    }

    fn from_bundled_id_with_settings(id: &str, settings: &LauncherSettings) -> Self {
        let resolved = theme::bundled_theme(id)
            .or_else(|| theme::bundled_theme(theme::UNKNOWN_ID_FALLBACK))
            .or_else(|| theme::bundled_theme(theme::DEFAULT_ID));
        if let Some(t) = resolved {
            Self::from_strata_theme_with_settings(t, false, settings)
        } else {
            let mut look = Look::fallback(true);
            let effects = apply_settings_to_look(&mut look, false, settings);
            Self {
                id: "fallback-dark".to_owned(),
                name: "Fallback Dark".to_owned(),
                is_light: false,
                from_omarchy: false,
                look,
                effects,
            }
        }
    }

    fn from_strata_theme_with_settings(
        theme: &Theme,
        from_omarchy: bool,
        settings: &LauncherSettings,
    ) -> Self {
        let mut look = theme.look();
        let is_light = theme.is_light();
        let effects = apply_settings_to_look(&mut look, is_light, settings);
        Self {
            id: theme.id.clone(),
            name: theme.name.clone(),
            is_light,
            from_omarchy,
            look,
            effects,
        }
    }
}

fn map_variant(variant: OmarchyVariant) -> omarchy::Variant {
    match variant {
        OmarchyVariant::Lighter => omarchy::Variant::Lighter,
        OmarchyVariant::Darker => omarchy::Variant::Darker,
        OmarchyVariant::Contrast => omarchy::Variant::Contrast,
    }
}

fn apply_settings_to_look(
    look: &mut Look,
    is_light: bool,
    settings: &LauncherSettings,
) -> SurfaceEffects {
    let roundness = settings.corner_roundness.factor();
    look.roundness = roundness;
    look.kit.radius.xs =
        strata_kit::shape::scale_radius(strata_kit::shape::BASE_RADIUS.xs, roundness);
    look.kit.radius.sm =
        strata_kit::shape::scale_radius(strata_kit::shape::BASE_RADIUS.sm, roundness);
    look.kit.radius.md =
        strata_kit::shape::scale_radius(strata_kit::shape::BASE_RADIUS.md, roundness);
    look.kit.radius.lg =
        strata_kit::shape::scale_radius(strata_kit::shape::BASE_RADIUS.lg, roundness);
    look.kit.radius.xl =
        strata_kit::shape::scale_radius(strata_kit::shape::BASE_RADIUS.xl, roundness);

    let resolved = Transparency::resolve(settings.transparency.to_params(true), !is_light);
    look.transparency = resolved;
    if resolved.enabled {
        let p = &mut look.kit.c;
        p.page.a = (p.page.a * resolved.background_alpha).clamp(0.0, 1.0);
        p.bg_base.a = (p.bg_base.a * resolved.background_alpha).clamp(0.0, 1.0);
        for color in [
            &mut p.bg_deep,
            &mut p.surface_raised,
            &mut p.surface_raised_base,
            &mut p.surface_weak,
            &mut p.layer_02,
            &mut p.layer_03,
            &mut p.layer_04,
        ] {
            color.a = (color.a * resolved.raised_alpha).clamp(0.0, 1.0);
        }
        p.layer_01.a = (p.layer_01.a * resolved.overlay_alpha).clamp(0.0, 1.0);
    }

    let effects =
        SurfaceEffects::from_settings(settings, look.glow.color, look.glow.opacity, is_light);
    look.glow.on = effects.glow_on;
    look.glow.radius = effects.glow_blur;
    effects
}

/// Cycles `OmarchyLive` -> each bundled `strata-kit` theme -> back to `OmarchyLive`.
#[must_use]
pub fn next_theme_source(current: &ThemeSource) -> ThemeSource {
    let bundled = theme::bundled();
    if bundled.is_empty() {
        return ThemeSource::OmarchyLive;
    }
    match current {
        ThemeSource::OmarchyLive => ThemeSource::Bundled {
            id: bundled[0].id.clone(),
        },
        ThemeSource::Bundled { id } => {
            let pos = bundled.iter().position(|t| t.id == *id);
            match pos.and_then(|idx| bundled.get(idx + 1)) {
                Some(next) => ThemeSource::Bundled {
                    id: next.id.clone(),
                },
                None => ThemeSource::OmarchyLive,
            }
        }
    }
}

/// Resolves the Omarchy active theme directory (`$XDG_STATE_HOME/omarchy/current`, falling back to
/// `~/.local/state/omarchy/current` and `~/.config/omarchy/current`).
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
