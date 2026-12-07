//! Live Omarchy Quattro and bundled `strata-kit` theme resolution for `runeshell`.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use startmenu_style::{
    CornerRoundness, HyprlandBorder, LauncherSettings, LiveHyprlandBorder, OmarchyTheme,
    OmarchyVariant, PresetNamespace, SurfaceEffects, ThemeMode, color::Rgba8,
    read_live_hyprland_border_raw, resolve_effective_atmosphere, resolve_theme_preset,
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
    /// Full resolved Hyprland active border (preserving multi-stop angled gradients) when
    /// `panel_border && hyprland_border` is enabled; `None` when disabled.
    pub hyprland_border: Option<HyprlandBorder>,
    /// Modal / menu fullscreen backdrop dim percentage (`0..=100`) from [`LauncherSettings`].
    pub menu_backdrop_dim: u8,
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
    LauncherSettings {
        theme_effect_presets: true,
        ..default_shell_settings()
    }
}

/// Returns `true` when `settings` allow Hyprland's active border to be used for panels/popouts,
/// accounting for both manual settings and curated theme atmosphere presets + overrides.
#[must_use]
pub(crate) fn may_use_hyprland_border(settings: &LauncherSettings) -> bool {
    if settings.theme_effect_presets {
        settings.atmosphere_overrides.panel_border != Some(false)
            && settings.atmosphere_overrides.hyprland_border != Some(false)
    } else {
        settings.panel_border && settings.hyprland_border
    }
}

impl ShellTheme {
    /// Resolves a [`ShellTheme`] from `source`, honoring live [`LauncherSettings`] from disk.
    #[must_use]
    pub fn load(source: &ThemeSource) -> Self {
        let settings = load_live_shell_settings();
        let live_hyprland_border = may_use_hyprland_border(&settings)
            .then(read_live_hyprland_border_raw)
            .flatten();
        Self::load_from_dir_with_settings_and_hyprland(
            source,
            &omarchy_current_dir(),
            &settings,
            live_hyprland_border.as_ref(),
        )
    }

    /// Resolves a [`ShellTheme`] using an explicit Omarchy directory and default shell settings
    /// (deterministic for unit tests, never reading `~/.config/omarchy-startmenu/settings.toml`).
    #[must_use]
    pub fn load_from_dir(source: &ThemeSource, omarchy_dir: &Path) -> Self {
        Self::load_from_dir_with_settings(source, omarchy_dir, &default_shell_settings())
    }

    /// Resolves a [`ShellTheme`] using an explicit Omarchy directory and explicit
    /// [`LauncherSettings`] without querying live Hyprland IPC (deterministic for unit tests).
    #[must_use]
    pub fn load_from_dir_with_settings(
        source: &ThemeSource,
        omarchy_dir: &Path,
        settings: &LauncherSettings,
    ) -> Self {
        Self::load_from_dir_with_settings_and_hyprland(source, omarchy_dir, settings, None)
    }

    /// Resolves a [`ShellTheme`] using an explicit Omarchy directory, explicit
    /// [`LauncherSettings`], and an optional live Hyprland active border snapshot.
    #[must_use]
    pub fn load_from_dir_with_settings_and_hyprland(
        source: &ThemeSource,
        omarchy_dir: &Path,
        settings: &LauncherSettings,
        live_hyprland_border: Option<&LiveHyprlandBorder>,
    ) -> Self {
        let settings = settings.clone().normalized();
        match source {
            ThemeSource::OmarchyLive => {
                if settings.mode == ThemeMode::Theme {
                    return Self::from_bundled_id_with_settings(
                        &settings.theme,
                        &settings,
                        live_hyprland_border,
                    );
                }
                if let Some(disk) = LiveOmarchyDisk::read_from(omarchy_dir)
                    && let (Some(slug), Some(raw)) =
                        (disk.slug.as_deref(), disk.colors_toml.as_deref())
                    && let Some(parsed) =
                        omarchy::theme(slug, raw, map_variant(settings.omarchy_variant(Some(slug))))
                {
                    let omarchy_border =
                        OmarchyTheme::parse(slug, raw, settings.omarchy_variant(Some(slug)))
                            .and_then(|t| t.hyprland_border);
                    return Self::from_strata_theme_with_settings(
                        &parsed,
                        true,
                        &settings,
                        live_hyprland_border,
                        omarchy_border.as_ref(),
                    );
                }
                Self::from_bundled_id_with_settings(
                    &settings.theme,
                    &settings,
                    live_hyprland_border,
                )
            }
            ThemeSource::Bundled { id } => {
                Self::from_bundled_id_with_settings(id, &settings, live_hyprland_border)
            }
        }
    }

    /// Resolves a [`ShellTheme`] directly from an in-memory Omarchy `(slug, colors_toml)` pair
    /// with explicit [`LauncherSettings`] and optional live Hyprland border snapshot (used for
    /// transient live theme preview without mutating disk).
    #[must_use]
    pub fn from_omarchy_colors_toml(
        slug: &str,
        colors_toml: &str,
        settings: &LauncherSettings,
        live_hyprland_border: Option<&LiveHyprlandBorder>,
    ) -> Option<Self> {
        let settings = settings.clone().normalized();
        let parsed = omarchy::theme(
            slug,
            colors_toml,
            map_variant(settings.omarchy_variant(Some(slug))),
        )?;
        let omarchy_border =
            OmarchyTheme::parse(slug, colors_toml, settings.omarchy_variant(Some(slug)))
                .and_then(|t| t.hyprland_border);
        Some(Self::from_strata_theme_with_settings(
            &parsed,
            true,
            &settings,
            live_hyprland_border,
            omarchy_border.as_ref(),
        ))
    }

    fn from_bundled_id_with_settings(
        id: &str,
        settings: &LauncherSettings,
        live_hyprland_border: Option<&LiveHyprlandBorder>,
    ) -> Self {
        let resolved = theme::bundled_theme(id)
            .or_else(|| theme::bundled_theme(theme::UNKNOWN_ID_FALLBACK))
            .or_else(|| theme::bundled_theme(theme::DEFAULT_ID));
        if let Some(t) = resolved {
            Self::from_strata_theme_with_settings(t, false, settings, live_hyprland_border, None)
        } else {
            let mut look = Look::fallback(true);
            let bg = rgba8_from_linear_color(
                look.kit.c.bg_base.r,
                look.kit.c.bg_base.g,
                look.kit.c.bg_base.b,
                look.kit.c.bg_base.a,
            );
            let acc = rgba8_from_linear_color(
                look.glow.color.r,
                look.glow.color.g,
                look.glow.color.b,
                look.glow.color.a,
            );
            let (effects, hyprland_border, menu_backdrop_dim) = apply_settings_to_look(
                &mut look,
                PresetNamespace::Strata,
                "fallback-dark",
                false,
                bg,
                acc,
                settings,
                live_hyprland_border,
                None,
            );
            Self {
                id: "fallback-dark".to_owned(),
                name: "Fallback Dark".to_owned(),
                is_light: false,
                from_omarchy: false,
                look,
                effects,
                hyprland_border,
                menu_backdrop_dim,
            }
        }
    }

    fn from_strata_theme_with_settings(
        theme: &Theme,
        from_omarchy: bool,
        settings: &LauncherSettings,
        live_hyprland_border: Option<&LiveHyprlandBorder>,
        omarchy_hyprland_border: Option<&HyprlandBorder>,
    ) -> Self {
        let mut look = theme.look();
        let is_light = theme.is_light();
        let namespace = if from_omarchy {
            PresetNamespace::Omarchy
        } else {
            PresetNamespace::Strata
        };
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
        let (effects, hyprland_border, menu_backdrop_dim) = apply_settings_to_look(
            &mut look,
            namespace,
            &theme.id,
            is_light,
            bg,
            acc,
            settings,
            live_hyprland_border,
            omarchy_hyprland_border,
        );
        Self {
            id: theme.id.clone(),
            name: theme.name.clone(),
            is_light,
            from_omarchy,
            look,
            effects,
            hyprland_border,
            menu_backdrop_dim,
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

#[expect(
    clippy::too_many_arguments,
    reason = "explicit theme palette & border inputs avoid intermediate wrapper structs"
)]
fn apply_settings_to_look(
    look: &mut Look,
    namespace: PresetNamespace,
    slug: &str,
    is_light: bool,
    background: Rgba8,
    accent: Rgba8,
    settings: &LauncherSettings,
    live_hyprland_border: Option<&LiveHyprlandBorder>,
    omarchy_hyprland_border: Option<&HyprlandBorder>,
) -> (SurfaceEffects, Option<HyprlandBorder>, u8) {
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

    look.slots.scroll.hover_width = settings
        .scrollbar_expand_on_hover
        .then_some(settings.scrollbar_hover_width.get() as f32);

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

    let (preset, _is_curated) = resolve_theme_preset(namespace, slug, is_light, background, accent);
    let atmosphere = resolve_effective_atmosphere(settings, preset, look.glow.color, is_light);
    let mut effects = atmosphere.effects;
    let hyprland_border = if atmosphere.panel_border && atmosphere.hyprland_border {
        let resolved_border = live_hyprland_border
            .and_then(|live| live.resolve(omarchy_hyprland_border))
            .or_else(|| omarchy_hyprland_border.cloned());
        if let Some(border) = resolved_border {
            effects = effects.with_panel_border(Some(border.solid_color()), Some(border.width));
            Some(border)
        } else {
            let fallback = look.kit.c.border_active;
            effects = effects.with_panel_border(Some(fallback), Some(2.0));
            Some(HyprlandBorder::solid(
                rgba8_from_linear_color(fallback.r, fallback.g, fallback.b, fallback.a),
                2.0,
            ))
        }
    } else {
        None
    };
    look.glow.on = effects.glow_on;
    look.glow.color = effects.glow_color;
    look.glow.opacity = effects.glow_opacity;
    look.glow.radius = effects.glow_blur;
    (effects, hyprland_border, atmosphere.menu_backdrop_dim)
}

fn linear_to_srgb_u8(v: f32) -> u8 {
    if !v.is_finite() {
        return 0;
    }
    let c = v.clamp(0.0, 1.0);
    let srgb = if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    };
    (srgb.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn rgba8_from_linear_color(r: f32, g: f32, b: f32, a: f32) -> Rgba8 {
    let alpha = if a.is_finite() {
        (a.clamp(0.0, 1.0) * 255.0).round() as u8
    } else {
        255
    };
    Rgba8::rgba(
        linear_to_srgb_u8(r),
        linear_to_srgb_u8(g),
        linear_to_srgb_u8(b),
        alpha,
    )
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
