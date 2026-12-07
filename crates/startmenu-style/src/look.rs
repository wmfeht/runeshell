use std::fs;
use std::path::Path;

use rune::{Color, El, Icon, TextStyle};
use rune_kit::{Kit, PaletteFocus, PaletteSeed, Radius, StateColors};
use serde::{Deserialize, Serialize};
use strata_kit::look::Families;
use strata_kit::transparency::Transparency;

use crate::color::{Rgba8, contrast, readable};
use crate::hyprland::{
    HyprlandBorder, LiveHyprlandBorder, MIN_HYPRLAND_BORDER_WIDTH, read_live_hyprland_border_raw,
};
use crate::icons::{self, IconName, IconSet};
use crate::omarchy::{
    OmarchyTheme, OmarchyVariant, PaletteColors, omarchy_current_dir, read_omarchy_raw_from,
};
use crate::presets::{
    PresetNamespace, ThemeAtmospherePreset, resolve_effective_atmosphere, resolve_theme_preset,
};
use crate::settings::{
    DEFAULT_GLOW_BLUR, DEFAULT_GLOW_OFFSET_X, DEFAULT_GLOW_OFFSET_Y, DEFAULT_GLOW_SPREAD,
    DEFAULT_SHADOW_BLUR, DEFAULT_SHADOW_OFFSET_X, DEFAULT_SHADOW_OFFSET_Y, DEFAULT_SHADOW_SPREAD,
    LauncherLayout, LauncherSettings, PinnedLayout, ThemeMode, normalized_effect_blur,
    normalized_effect_offset, normalized_effect_spread,
};

/// Strata's base corner radii at 100% roundness.
pub const BASE_RADIUS: Radius = Radius {
    xs: 3.0,
    sm: 5.0,
    md: 6.0,
    lg: 9.0,
    xl: 14.0,
};

/// Default roundness factor (`0.0` matches the crisp geometric Start Menu concept and Strata `0%`).
pub const DEFAULT_ROUNDNESS: f32 = 0.0;

/// Strata's file icon coloring preference (`brand` = Catppuccin, `theme` = Lucide accent).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileIconColors {
    #[default]
    Brand,
    Theme,
}

/// Raw on-disk snapshot of Omarchy's active theme + launcher settings for live change detection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveThemeSnapshot {
    pub omarchy_slug: Option<String>,
    pub omarchy_colors_toml: Option<String>,
    pub settings_toml: Option<String>,
    pub strata_seed_toml: Option<String>,
    pub hyprland_border: Option<LiveHyprlandBorder>,
}

impl LiveThemeSnapshot {
    /// Reads the current Omarchy theme and launcher settings from disk.
    ///
    /// Returns `None` only when Omarchy's `theme.name` exists while `theme/colors.toml` is
    /// momentarily missing mid-switch.
    #[must_use]
    pub fn read_live() -> Option<Self> {
        let mut snap = Self::read_from(
            &omarchy_current_dir(),
            LauncherSettings::default_path().as_deref(),
            LauncherSettings::strata_seed_path().as_deref(),
        )?;
        snap.hyprland_border = read_live_hyprland_border_raw();
        Some(snap)
    }

    /// Reads a snapshot from explicit paths (for deterministic unit tests).
    #[must_use]
    pub fn read_from(
        current_dir: &Path,
        launcher_settings: Option<&Path>,
        strata_seed: Option<&Path>,
    ) -> Option<Self> {
        let name_path = current_dir.join("theme.name");
        let colors_path = current_dir.join("theme/colors.toml");
        let omarchy = if name_path.is_file() {
            // If `theme.name` exists, wait for a complete `colors.toml` rather than flashing fallback.
            Some(read_omarchy_raw_from(current_dir)?)
        } else if colors_path.is_file() {
            read_omarchy_raw_from(current_dir)
        } else {
            None
        };

        let settings_toml = launcher_settings.and_then(|p| fs::read_to_string(p).ok());
        let strata_seed_toml = if settings_toml.is_none() {
            strata_seed.and_then(|p| fs::read_to_string(p).ok())
        } else {
            None
        };

        let (omarchy_slug, omarchy_colors_toml) = match omarchy {
            Some((slug, colors)) => (Some(slug), Some(colors)),
            None => (None, None),
        };

        Some(Self {
            omarchy_slug,
            omarchy_colors_toml,
            settings_toml,
            strata_seed_toml,
            hyprland_border: None,
        })
    }

    /// Returns the raw Omarchy `(slug, colors_toml)` pair when present.
    #[must_use]
    pub fn omarchy_raw(&self) -> Option<(&str, &str)> {
        Some((
            self.omarchy_slug.as_deref()?,
            self.omarchy_colors_toml.as_deref()?,
        ))
    }

    /// Parses the effective [`LauncherSettings`] from this snapshot.
    #[must_use]
    pub fn parse_settings(&self) -> LauncherSettings {
        if let Some(raw) = self.settings_toml.as_deref() {
            LauncherSettings::parse_tolerant(raw)
        } else if let Some(seed) = self.strata_seed_toml.as_deref() {
            LauncherSettings::parse_tolerant(seed)
        } else {
            LauncherSettings::fresh_user_defaults()
        }
    }
}

/// Strata's spacing ramp in logical points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Space {
    pub xxs: f32,
    pub xs: f32,
    pub sm: f32,
    pub md: f32,
    pub lg: f32,
    pub xl: f32,
    pub xxl: f32,
}

/// Type styles Strata adds on top of `rune_kit::Kit::ty`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ramp {
    pub title: TextStyle,
    pub heading: TextStyle,
}

/// Strata's signature panel accent glow.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Glow {
    pub on: bool,
    pub color: Color,
    pub radius: f32,
    pub opacity: f32,
    pub spread: f32,
    pub offset_x: f32,
    pub offset_y: f32,
}

/// Resolved accent glow and drop-shadow effects applied to floating launcher and shell surfaces.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SurfaceEffects {
    pub glow_on: bool,
    pub glow_color: Color,
    pub glow_opacity: f32,
    pub glow_blur: f32,
    pub glow_spread: f32,
    pub glow_offset_x: f32,
    pub glow_offset_y: f32,
    pub bar_glow: bool,
    pub shadow_on: bool,
    pub shadow_color: Color,
    pub shadow_opacity: f32,
    pub shadow_blur: f32,
    pub shadow_spread: f32,
    pub shadow_offset_x: f32,
    pub shadow_offset_y: f32,
    pub bar_shadow: bool,
    pub bar_border: bool,
    pub panel_border: bool,
    pub panel_border_color: Option<Color>,
    pub panel_border_width: Option<f32>,
}

impl SurfaceEffects {
    /// Default accent glow opacity used on launcher surfaces.
    pub const DEFAULT_GLOW_OPACITY: f32 = 0.20;

    /// Builds resolved [`SurfaceEffects`] from persisted [`LauncherSettings`] and theme palette info.
    #[must_use]
    pub fn from_settings(
        settings: &LauncherSettings,
        glow_color: Color,
        glow_opacity: f32,
        is_light: bool,
    ) -> Self {
        Self {
            glow_on: settings.element_glow,
            glow_color,
            glow_opacity: glow_opacity.clamp(0.0, 1.0),
            glow_blur: normalized_effect_blur(settings.glow_blur, DEFAULT_GLOW_BLUR),
            glow_spread: normalized_effect_spread(settings.glow_spread, DEFAULT_GLOW_SPREAD),
            glow_offset_x: normalized_effect_offset(settings.glow_offset_x, DEFAULT_GLOW_OFFSET_X),
            glow_offset_y: normalized_effect_offset(settings.glow_offset_y, DEFAULT_GLOW_OFFSET_Y),
            bar_glow: settings.bar_glow,
            shadow_on: settings.element_shadow,
            shadow_color: Color::BLACK,
            shadow_opacity: if is_light { 0.24 } else { 0.45 },
            shadow_blur: normalized_effect_blur(settings.shadow_blur, DEFAULT_SHADOW_BLUR),
            shadow_spread: normalized_effect_spread(settings.shadow_spread, DEFAULT_SHADOW_SPREAD),
            shadow_offset_x: normalized_effect_offset(
                settings.shadow_offset_x,
                DEFAULT_SHADOW_OFFSET_X,
            ),
            shadow_offset_y: normalized_effect_offset(
                settings.shadow_offset_y,
                DEFAULT_SHADOW_OFFSET_Y,
            ),
            bar_shadow: settings.bar_shadow,
            bar_border: settings.bar_border,
            panel_border: settings.panel_border,
            panel_border_color: None,
            panel_border_width: None,
        }
    }

    /// Attaches an explicit active border color and width (e.g. Hyprland active border) when
    /// `panel_border` is enabled.
    #[must_use]
    pub const fn with_panel_border(mut self, color: Option<Color>, width: Option<f32>) -> Self {
        if self.panel_border {
            self.panel_border_color = color;
            self.panel_border_width = width;
        } else {
            self.panel_border_color = None;
            self.panel_border_width = None;
        }
        self
    }

    /// Returns a copy of these effects gated for the status bar (`bar_glow` / `bar_shadow`),
    /// preserving all configured blur, spread, offset, color, and opacity fields.
    #[must_use]
    pub const fn for_bar(&self) -> Self {
        Self {
            glow_on: self.glow_on && self.bar_glow,
            shadow_on: self.shadow_on && self.bar_shadow,
            ..*self
        }
    }

    /// Computes the maximum outward bleed distance (in logical pixels, clamped to `0.0..=64.0`)
    /// needed so active glow and drop-shadow effects render unclipped inside a layer surface.
    #[must_use]
    pub fn max_bleed_px(&self) -> f32 {
        if !self.glow_on && !self.shadow_on {
            return 0.0;
        }
        let extent = |blur: f32, spread: f32, offset_x: f32, offset_y: f32| -> f32 {
            let b = if blur.is_finite() { blur.max(0.0) } else { 0.0 };
            let s = if spread.is_finite() {
                spread.max(0.0)
            } else {
                0.0
            };
            let ox = if offset_x.is_finite() {
                offset_x.abs()
            } else {
                0.0
            };
            let oy = if offset_y.is_finite() {
                offset_y.abs()
            } else {
                0.0
            };
            b * 1.5 + s + ox.max(oy)
        };

        let mut max_ext = 0.0_f32;
        if self.glow_on {
            max_ext = max_ext.max(extent(
                self.glow_blur,
                self.glow_spread,
                self.glow_offset_x,
                self.glow_offset_y,
            ));
        }
        if self.shadow_on {
            max_ext = max_ext.max(extent(
                self.shadow_blur,
                self.shadow_spread,
                self.shadow_offset_x,
                self.shadow_offset_y,
            ));
        }
        max_ext.ceil().clamp(0.0, 64.0)
    }

    /// Applies configured drop shadow and accent glow box-shadows to `el`.
    #[must_use]
    pub fn apply_to(&self, mut el: El) -> El {
        if self.shadow_on {
            el = el.box_shadow(rune::Shadow {
                x: self.shadow_offset_x,
                y: self.shadow_offset_y,
                blur: self.shadow_blur,
                spread: self.shadow_spread,
                color: self.shadow_color.alpha(self.shadow_opacity),
                inset: false,
            });
        }
        if self.glow_on {
            el = el.box_shadow(rune::Shadow {
                x: self.glow_offset_x,
                y: self.glow_offset_y,
                blur: self.glow_blur,
                spread: self.glow_spread,
                color: self.glow_color.alpha(self.glow_opacity),
                inset: false,
            });
        }
        el
    }
}

/// Extra surface fills used by selected rows, tiles, and badges.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fills {
    pub muted: Color,
    pub highlight: Color,
    pub panel_scrim: Color,
    pub tile: Color,
    pub folder_header: Color,
}

/// Complete Strata-styled visual token bundle derived from the active theme and launcher settings.
#[derive(Clone, Debug)]
pub struct Look {
    pub theme_id: String,
    pub theme_name: String,
    pub is_light: bool,
    pub palette: PaletteColors,
    pub kit: Kit,
    pub icons: IconSet,
    pub font: Option<Families>,
    pub file_icon_colors: FileIconColors,
    pub pinned_layout: PinnedLayout,
    pub launcher_layout: LauncherLayout,
    pub panel_border: bool,
    pub hyprland_border_enabled: bool,
    pub hyprland_border: Option<HyprlandBorder>,
    pub menu_backdrop_dim: u8,
    pub active_preset: ThemeAtmospherePreset,
    pub preset_is_curated: bool,
    pub scrollbar_hover_width: Option<f32>,
    pub ty: Ramp,
    pub space: Space,
    pub row_height: f32,
    pub detail_row_height: f32,
    pub roundness: f32,
    pub glow: Glow,
    pub effects: SurfaceEffects,
    pub transparency: Transparency,
    pub fill: Fills,
}

impl Look {
    /// Loads the active theme and launcher settings from disk, falling back cleanly when
    /// Omarchy is unavailable.
    #[must_use]
    pub fn from_live_omarchy(variant: OmarchyVariant) -> Self {
        if let Some(snapshot) = LiveThemeSnapshot::read_live()
            && let Some(look) = Self::from_live_snapshot(&snapshot, variant)
        {
            return look;
        }
        let settings = LauncherSettings::load_live();
        Self::resolve(&settings, None, true)
    }

    /// Parses a [`LiveThemeSnapshot`] into a [`Look`], returning `None` if Omarchy is active
    /// and `colors.toml` is momentarily invalid mid-write during a staged theme switch.
    #[must_use]
    pub fn from_live_snapshot(
        snapshot: &LiveThemeSnapshot,
        default_variant: OmarchyVariant,
    ) -> Option<Self> {
        let settings = snapshot.parse_settings();
        Self::resolve_from_snapshot_with_hyprland(
            &settings,
            snapshot.omarchy_raw(),
            snapshot.hyprland_border.as_ref(),
            default_variant,
            true,
        )
    }

    /// Resolves a [`Look`] for explicit `settings`, optional raw Omarchy `(slug, colors_toml)`,
    /// and window focus state (`window_active`).
    ///
    /// Returns `None` if `settings.mode == ThemeMode::Omarchy` and `omarchy_raw` is present
    /// but transiently unparsable.
    #[must_use]
    pub fn resolve_from_snapshot(
        settings: &LauncherSettings,
        omarchy_raw: Option<(&str, &str)>,
        default_variant: OmarchyVariant,
        window_active: bool,
    ) -> Option<Self> {
        Self::resolve_from_snapshot_with_hyprland(
            settings,
            omarchy_raw,
            None,
            default_variant,
            window_active,
        )
    }

    /// Resolves a [`Look`] with an optional live Hyprland IPC border override.
    #[must_use]
    pub fn resolve_from_snapshot_with_hyprland(
        settings: &LauncherSettings,
        omarchy_raw: Option<(&str, &str)>,
        live_hyprland_border: Option<&LiveHyprlandBorder>,
        default_variant: OmarchyVariant,
        window_active: bool,
    ) -> Option<Self> {
        let (theme, namespace) = match settings.mode {
            ThemeMode::Omarchy => {
                if let Some((slug, colors_toml)) = omarchy_raw {
                    let variant = settings
                        .omarchy_variants
                        .get(slug)
                        .copied()
                        .unwrap_or(default_variant);
                    (
                        OmarchyTheme::parse(slug, colors_toml, variant)?,
                        PresetNamespace::Omarchy,
                    )
                } else {
                    (
                        resolve_bundled_theme(&settings.theme),
                        PresetNamespace::Strata,
                    )
                }
            }
            ThemeMode::Theme => (
                resolve_bundled_theme(&settings.theme),
                PresetNamespace::Strata,
            ),
        };
        Some(Self::from_theme_and_settings_with_hyprland_and_namespace(
            &theme,
            namespace,
            settings,
            live_hyprland_border,
            window_active,
        ))
    }

    /// Resolves a [`Look`] for explicit `settings`, falling back cleanly to bundled/default themes
    /// if Omarchy data is absent or unparsable.
    #[must_use]
    pub fn resolve(
        settings: &LauncherSettings,
        omarchy_raw: Option<(&str, &str)>,
        window_active: bool,
    ) -> Self {
        Self::resolve_with_hyprland(settings, omarchy_raw, None, window_active)
    }

    /// Resolves a [`Look`] for explicit `settings` and an optional live Hyprland IPC border.
    #[must_use]
    pub fn resolve_with_hyprland(
        settings: &LauncherSettings,
        omarchy_raw: Option<(&str, &str)>,
        live_hyprland_border: Option<&LiveHyprlandBorder>,
        window_active: bool,
    ) -> Self {
        Self::resolve_from_snapshot_with_hyprland(
            settings,
            omarchy_raw,
            live_hyprland_border,
            OmarchyVariant::Darker,
            window_active,
        )
        .unwrap_or_else(|| {
            Self::from_theme_and_settings_with_hyprland_and_namespace(
                &resolve_bundled_theme(&settings.theme),
                PresetNamespace::Strata,
                settings,
                live_hyprland_border,
                window_active,
            )
        })
    }

    /// Maps an [`OmarchyTheme`] into a Strata-style [`Look`] using default launcher settings.
    #[must_use]
    pub fn from_theme(theme: &OmarchyTheme) -> Self {
        Self::from_theme_and_settings(theme, &LauncherSettings::default(), true)
    }

    /// Maps an [`OmarchyTheme`] and [`LauncherSettings`] into a complete [`Look`].
    #[must_use]
    pub fn from_theme_and_settings(
        theme: &OmarchyTheme,
        settings: &LauncherSettings,
        window_active: bool,
    ) -> Self {
        Self::from_theme_and_settings_with_hyprland(theme, settings, None, window_active)
    }

    /// Maps an [`OmarchyTheme`], [`LauncherSettings`], and optional live Hyprland border into a [`Look`].
    #[must_use]
    pub fn from_theme_and_settings_with_hyprland(
        theme: &OmarchyTheme,
        settings: &LauncherSettings,
        live_hyprland_border: Option<&LiveHyprlandBorder>,
        window_active: bool,
    ) -> Self {
        Self::from_theme_and_settings_with_hyprland_and_namespace(
            theme,
            PresetNamespace::Omarchy,
            settings,
            live_hyprland_border,
            window_active,
        )
    }

    /// Maps an [`OmarchyTheme`] belonging to `namespace`, [`LauncherSettings`], and optional live
    /// Hyprland border into a complete [`Look`] with curated surface atmosphere preset resolution.
    #[must_use]
    pub fn from_theme_and_settings_with_hyprland_and_namespace(
        theme: &OmarchyTheme,
        namespace: PresetNamespace,
        settings: &LauncherSettings,
        live_hyprland_border: Option<&LiveHyprlandBorder>,
        window_active: bool,
    ) -> Self {
        let colors = &theme.colors;
        let mut kit = map_kit(colors);
        let roundness = settings.corner_roundness.factor();
        kit.radius = scale_radii(BASE_RADIUS, roundness);

        let transparency = Transparency::resolve(
            settings.transparency.to_params(window_active),
            !colors.is_light,
        );
        if transparency.enabled {
            apply_transparency(&mut kit, transparency);
        }

        let icons = match settings.file_icon_colors {
            FileIconColors::Brand => icons::catppuccin::for_background(!colors.is_light),
            FileIconColors::Theme => icons::lucide::SET,
        };
        let font = strata_kit::typography::families(
            settings.interface_font.as_deref(),
            &crate::default_families(),
        );

        let ty = Ramp {
            title: TextStyle {
                size: 14.0,
                weight: 600.0,
                ..kit.ty.ui
            }
            .lh(20.0),
            heading: TextStyle {
                size: 11.0,
                weight: 600.0,
                tracking: 1.2,
                ..kit.ty.small_medium
            }
            .lh(16.0),
        };

        let (active_preset, preset_is_curated) = resolve_theme_preset(
            namespace,
            &theme.slug,
            colors.is_light,
            colors.background,
            colors.accent,
        );
        let atmosphere = resolve_effective_atmosphere(
            settings,
            active_preset,
            colors.accent.color(),
            colors.is_light,
        );

        let panel_scrim = Color {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: f32::from(atmosphere.menu_backdrop_dim) / 100.0,
        };

        let tile_alpha = if transparency.enabled {
            (0.72 * transparency.raised_alpha).clamp(0.0, 1.0)
        } else {
            0.72
        };
        let tile = kit.alpha(colors.muted.color(), tile_alpha);
        let folder_header = kit.alpha(colors.accent.color(), 0.11);
        let hyprland_border = if atmosphere.panel_border && atmosphere.hyprland_border {
            live_hyprland_border
                .and_then(|live| live.resolve(theme.hyprland_border.as_ref()))
                .or_else(|| theme.hyprland_border.clone())
                .or_else(|| {
                    Some(HyprlandBorder::solid(
                        colors.accent,
                        MIN_HYPRLAND_BORDER_WIDTH,
                    ))
                })
        } else {
            None
        };

        let effects = atmosphere.effects.with_panel_border(
            hyprland_border.as_ref().map(HyprlandBorder::solid_color),
            hyprland_border.as_ref().map(|b| b.width),
        );

        let scrollbar_hover_width = settings
            .scrollbar_expand_on_hover
            .then_some(settings.scrollbar_hover_width.get() as f32);

        Self {
            theme_id: theme.slug.clone(),
            theme_name: theme.name.clone(),
            is_light: colors.is_light,
            palette: *colors,
            icons,
            font,
            file_icon_colors: settings.file_icon_colors,
            pinned_layout: settings.pinned_layout,
            launcher_layout: settings.launcher_layout,
            panel_border: atmosphere.panel_border,
            hyprland_border_enabled: atmosphere.hyprland_border,
            hyprland_border,
            menu_backdrop_dim: atmosphere.menu_backdrop_dim,
            active_preset,
            preset_is_curated,
            scrollbar_hover_width,
            ty,
            space: Space {
                xxs: 2.0,
                xs: 4.0,
                sm: 6.0,
                md: 8.0,
                lg: 12.0,
                xl: 16.0,
                xxl: 24.0,
            },
            row_height: 36.0,
            detail_row_height: 48.0,
            roundness,
            glow: Glow {
                on: effects.glow_on,
                color: effects.glow_color,
                radius: effects.glow_blur,
                opacity: effects.glow_opacity,
                spread: effects.glow_spread,
                offset_x: effects.glow_offset_x,
                offset_y: effects.glow_offset_y,
            },
            effects,
            transparency,
            fill: Fills {
                muted: colors.muted.color(),
                highlight: colors.highlight.color(),
                panel_scrim,
                tile,
                folder_header,
            },
            kit,
        }
    }

    /// Scales a base corner radius by the active roundness factor.
    #[must_use]
    pub fn round(&self, base: f32) -> f32 {
        scale_radius(base, self.roundness)
    }

    /// Returns the effective `(sans, mono)` CSS font family lists for Rune's `Tx::set_font_families`.
    #[must_use]
    pub fn font_families(&self) -> (&str, &str) {
        match &self.font {
            Some(families) => (families.ui.as_str(), families.mono.as_str()),
            None => crate::FAMILIES,
        }
    }

    /// Returns the catalog's vector [`Icon`] for a semantic [`IconName`].
    #[must_use]
    pub fn icon(&self, name: IconName) -> &'static Icon {
        (self.icons.icon)(name)
    }

    /// Looks up a catalog icon by its `strata-*` or `strata-ctp-*` name.
    #[must_use]
    pub fn icon_named(&self, key: &str) -> Option<&'static Icon> {
        (self.icons.named)(key)
    }

    /// Renders a semantic Strata [`IconName`] with Strata's optical stroke-weight scaling.
    #[must_use]
    pub fn icon_el(&self, name: IconName, points: f32, color: Color) -> El {
        icons::render_icon(self.icon(name), points, color)
    }

    /// Renders a file or folder icon matching `../strata-next`'s exact file-type icon pipeline.
    #[must_use]
    pub fn file_icon_el(&self, filename: &str, is_dir: bool, points: f32) -> El {
        icons::render_file_icon(self.icons, filename, is_dir, points, self.kit.c.icon_accent)
    }
}

fn resolve_bundled_theme(id: &str) -> OmarchyTheme {
    let bundled = strata_kit::theme::bundled_theme(id)
        .or_else(|| strata_kit::theme::bundled_theme(strata_kit::theme::UNKNOWN_ID_FALLBACK))
        .or_else(|| strata_kit::theme::bundled_theme(strata_kit::theme::DEFAULT_ID));
    bundled
        .map(OmarchyTheme::from_strata_theme)
        .unwrap_or_else(OmarchyTheme::fallback_dark)
}

fn scale_alpha(color: Color, factor: f32) -> Color {
    Color {
        a: (color.a * factor).clamp(0.0, 1.0),
        ..color
    }
}

fn apply_transparency(kit: &mut Kit, transparency: Transparency) {
    let p = &mut kit.c;
    p.page = scale_alpha(p.page, transparency.background_alpha);
    p.bg_base = scale_alpha(p.bg_base, transparency.background_alpha);

    p.bg_deep = scale_alpha(p.bg_deep, transparency.raised_alpha);
    p.surface_raised = scale_alpha(p.surface_raised, transparency.raised_alpha);
    p.surface_raised_base = scale_alpha(p.surface_raised_base, transparency.raised_alpha);
    p.surface_weak = scale_alpha(p.surface_weak, transparency.raised_alpha);
    p.layer_01 = scale_alpha(p.layer_01, transparency.raised_alpha);
    p.layer_02 = scale_alpha(p.layer_02, transparency.raised_alpha);
    p.layer_03 = scale_alpha(p.layer_03, transparency.raised_alpha);
    p.layer_04 = scale_alpha(p.layer_04, transparency.raised_alpha);
}

fn scale_radius(base: f32, factor: f32) -> f32 {
    (base * factor * 100.0).round() / 100.0
}

fn scale_radii(base: Radius, factor: f32) -> Radius {
    Radius {
        xs: scale_radius(base.xs, factor),
        sm: scale_radius(base.sm, factor),
        md: scale_radius(base.md, factor),
        lg: scale_radius(base.lg, factor),
        xl: scale_radius(base.xl, factor),
    }
}

/// Maps Strata's Quattro [`PaletteColors`] onto `rune_kit::Kit` (mirroring `strata-kit/src/theme/map.rs`).
fn map_kit(colors: &PaletteColors) -> Kit {
    let bg = colors.background.color();
    let surface = colors.surface.color();
    let text = colors.text.color();
    let accent = colors.accent.color();
    let danger = colors.danger.color();
    let muted = colors.muted.color();
    let border = colors.border.color();
    let dim = colors.dim_text.color();

    let mut kit = Kit::from_palette_focus(
        PaletteSeed {
            bg,
            fg: text,
            accent,
        },
        PaletteFocus::Accent,
    );
    let raised = Kit::from_palette(PaletteSeed {
        bg: surface,
        fg: text,
        accent,
    })
    .c;
    let a = |c: Color, x: f32| kit.alpha(c, c.a * x);
    let mut p = kit.c;

    p.page = bg;
    p.bg_base = bg;
    p.bg_deep = surface;
    p.layer_01 = surface;
    p.layer_02 = raised.layer_01;
    p.layer_03 = raised.layer_02;
    p.layer_04 = raised.layer_03;
    p.surface_raised = surface;
    p.surface_raised_base = surface;
    p.surface_weak = surface;

    p.bg_button_neutral = muted;
    p.surface_base = muted;
    p.surface_disabled = a(muted, 0.30);

    p.bg_accent = accent;
    p.text_accent = accent;
    p.icon_accent = accent;
    p.border_active = accent;
    p.border_focus = accent;
    p.hover = a(accent, 0.14);
    p.surface_hover = p.hover;
    p.surface_raised_hover = p.hover;
    p.pressed = a(accent, 0.22);

    p.border_muted = a(border, 0.26);
    p.border_base = a(border, 0.60);
    p.border_strong = a(border, 0.80);
    p.border_weak = control_border(colors).color();
    p.border_disabled = a(border, 0.38);
    p.border_hover = a(accent, 0.68);
    p.std_border = border;

    for c in [
        &mut p.text_base,
        &mut p.text_strong,
        &mut p.std_text,
        &mut p.icon_base,
        &mut p.std_icon_strong,
    ] {
        *c = text;
    }
    for c in [
        &mut p.text_muted,
        &mut p.text_weak,
        &mut p.text_faint,
        &mut p.icon_muted,
        &mut p.icon_faint,
        &mut p.icon_weaker,
        &mut p.std_icon,
    ] {
        *c = dim;
    }
    for c in [
        &mut p.text_inverse,
        &mut p.text_contrast,
        &mut p.text_invert_strong,
        &mut p.icon_inverse,
        &mut p.icon_contrast,
        &mut p.std_icon_invert,
        &mut p.submit_fg,
        &mut p.submit_icon,
    ] {
        *c = bg;
    }

    p.danger = StateColors {
        bg: a(danger, 0.14),
        fg: danger,
        border: a(danger, 0.32),
        icon: danger,
    };
    p.info = StateColors {
        bg: a(accent, 0.10),
        fg: accent,
        border: a(accent, 0.42),
        icon: accent,
    };

    kit.c = p;
    kit
}

fn control_border(colors: &PaletteColors) -> Rgba8 {
    let surface = colors.surface.opaque();
    let bg = colors.background.opaque();
    let text = colors.text.opaque();
    let pole = if contrast(text, surface) >= 3.0 {
        text
    } else if contrast(Rgba8::WHITE, surface) >= contrast(Rgba8::BLACK, surface) {
        Rgba8::WHITE
    } else {
        Rgba8::BLACK
    };
    let on_surface = readable(colors.border.opaque(), &[surface], pole, 3.0);
    if contrast(pole, bg) >= 3.0 {
        readable(on_surface, &[surface, bg], pole, 3.0)
    } else {
        on_surface
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{CornerRoundness, TransparencySettings};

    #[test]
    fn dark_theme_uses_catppuccin_mocha_and_resolves_strata_file_icons() {
        let look = Look::from_theme(&OmarchyTheme::fallback_dark());
        assert_eq!(look.icons.name, "catppuccin-mocha");

        for filename in [
            "Q4-capacity-review.pdf",
            "rack-B7-cabling.jpg",
            "values-prod.yaml",
            "incident-2291-timeline.md",
            "Cargo.toml",
            "lib.rs",
        ] {
            let key = crate::entry_icon::icon_for_name(filename);
            assert!(
                look.icon_named(key).is_some(),
                "expected Strata catalog icon `{key}` for `{filename}`"
            );
        }
    }

    #[test]
    fn live_snapshot_switches_dark_to_light_and_ignores_transient_invalid() {
        let dir = tempfile::tempdir().expect("tempdir");
        let current = dir.path().join("current");
        let theme_dir = current.join("theme");
        fs::create_dir_all(&theme_dir).expect("mkdir");

        fs::write(current.join("theme.name"), "mirai\n").expect("write slug");
        fs::write(
            theme_dir.join("colors.toml"),
            "mode = \"dark\"\nbackground = \"#071114\"\nforeground = \"#cde3e0\"\naccent = \"#3ee0e8\"\n",
        )
        .expect("write dark colors");
        let dark_snap = LiveThemeSnapshot::read_from(&current, None, None).expect("dark snap");
        let dark_look =
            Look::from_live_snapshot(&dark_snap, OmarchyVariant::Darker).expect("dark look");
        assert!(!dark_look.is_light);
        assert_eq!(dark_look.icons.name, "catppuccin-mocha");

        // Switch to light theme
        fs::write(current.join("theme.name"), "flexoki-light\n").expect("write light slug");
        fs::write(
            theme_dir.join("colors.toml"),
            "mode = \"light\"\nbackground = \"#fffcf0\"\nforeground = \"#100f0f\"\naccent = \"#205ea6\"\n",
        )
        .expect("write light colors");
        let light_snap = LiveThemeSnapshot::read_from(&current, None, None).expect("light snap");
        assert_ne!(dark_snap, light_snap);
        let light_look =
            Look::from_live_snapshot(&light_snap, OmarchyVariant::Darker).expect("light look");
        assert!(light_look.is_light);
        assert_eq!(light_look.theme_name, "Flexoki Light");
        assert_eq!(light_look.icons.name, "catppuccin-latte");

        // Transient corrupt/partial colors.toml mid-switch returns None instead of flashing fallback
        fs::write(theme_dir.join("colors.toml"), "mode = \"light").expect("write partial");
        let partial_snap =
            LiveThemeSnapshot::read_from(&current, None, None).expect("partial snap");
        assert!(Look::from_live_snapshot(&partial_snap, OmarchyVariant::Darker).is_none());
    }

    #[test]
    fn resolves_bundled_theme_roundness_and_transparency() {
        let settings = LauncherSettings {
            mode: ThemeMode::Theme,
            theme: strata_kit::theme::DEFAULT_ID.to_owned(),
            corner_roundness: CornerRoundness::new(150),
            transparency: TransparencySettings {
                enabled: true,
                background_transparency: 25,
                raised_surface_transparency: 15,
                frosted_glass: true,
                unfocused_multiplier: 1.5,
            },
            ..LauncherSettings::default()
        };

        let active = Look::resolve(&settings, None, true);
        assert_eq!(active.theme_id, strata_kit::theme::DEFAULT_ID);
        assert!((active.roundness - 1.5).abs() < 0.001);
        assert!((active.round(10.0) - 15.0).abs() < 0.01);
        assert!(active.transparency.enabled);
        assert!(active.transparency.frosted_glass);
        assert!((active.kit.c.bg_base.a - 0.75).abs() < 0.01);
        assert!((active.kit.c.layer_01.a - 0.85).abs() < 0.01);

        let unfocused = Look::resolve(&settings, None, false);
        // 25% * 1.5 = 37.5% transparent -> 0.625 alpha
        assert!((unfocused.kit.c.bg_base.a - 0.625).abs() < 0.01);
    }

    #[test]
    fn resolves_custom_interface_font_with_default_fallback() {
        let default_look = Look::resolve(&LauncherSettings::default(), None, true);
        assert!(default_look.font.is_none());
        assert_eq!(default_look.font_families(), crate::FAMILIES);

        let custom = LauncherSettings {
            interface_font: Some("IBM Plex Sans".to_owned()),
            ..LauncherSettings::default()
        };
        let custom_look = Look::resolve(&custom, None, true);
        assert_eq!(
            custom_look.font_families(),
            (
                "\"IBM Plex Sans\", JetBrainsMono Nerd Font",
                "JetBrainsMono Nerd Font"
            )
        );

        let invalid = LauncherSettings {
            interface_font: Some("Both \"and' Font".to_owned()),
            ..LauncherSettings::default()
        };
        let fallback_look = Look::resolve(&invalid, None, true);
        assert!(fallback_look.font.is_none());
        assert_eq!(fallback_look.font_families(), crate::FAMILIES);
    }

    #[test]
    fn resolves_surface_effects_for_glow_and_drop_shadow() {
        let settings = LauncherSettings {
            element_glow: true,
            glow_blur: 24.0,
            glow_spread: 3.0,
            glow_offset_x: -2.0,
            glow_offset_y: 4.0,
            element_shadow: true,
            shadow_blur: 30.0,
            shadow_spread: -3.0,
            shadow_offset_x: 1.0,
            shadow_offset_y: 10.0,
            ..LauncherSettings::default()
        };
        let look = Look::resolve(&settings, None, true);
        assert!(look.glow.on);
        assert!((look.glow.radius - 24.0).abs() < f32::EPSILON);
        assert!((look.glow.spread - 3.0).abs() < f32::EPSILON);
        assert!((look.glow.offset_x - (-2.0)).abs() < f32::EPSILON);
        assert!((look.glow.offset_y - 4.0).abs() < f32::EPSILON);

        assert!(look.effects.glow_on);
        assert!((look.effects.glow_blur - 24.0).abs() < f32::EPSILON);
        assert!((look.effects.glow_spread - 3.0).abs() < f32::EPSILON);
        assert!((look.effects.glow_offset_x - (-2.0)).abs() < f32::EPSILON);
        assert!((look.effects.glow_offset_y - 4.0).abs() < f32::EPSILON);
        assert!(look.effects.shadow_on);
        assert!((look.effects.shadow_blur - 30.0).abs() < f32::EPSILON);
        assert!((look.effects.shadow_spread - (-3.0)).abs() < f32::EPSILON);
        assert!((look.effects.shadow_offset_x - 1.0).abs() < f32::EPSILON);
        assert!((look.effects.shadow_offset_y - 10.0).abs() < f32::EPSILON);

        // Smoke-test applying both shadow and glow onto an element.
        let _panel = look.effects.apply_to(rune::el().size(200.0, 100.0));
    }

    #[test]
    fn surface_effects_for_bar_gates_effects_and_computes_bleed() {
        // Default: element_glow=true, bar_glow=false, element_shadow=false, bar_shadow=false -> no bar effects.
        let default_look = Look::resolve(&LauncherSettings::default(), None, true);
        assert!(!default_look.effects.bar_border);
        let default_bar = default_look.effects.for_bar();
        assert!(!default_bar.glow_on);
        assert!(!default_bar.shadow_on);
        assert!(!default_bar.bar_border);
        assert_eq!(default_bar.max_bleed_px(), 0.0);

        // Parent disabled while bar_* is true must stay inactive.
        let gated_off = LauncherSettings {
            element_glow: false,
            bar_glow: true,
            element_shadow: false,
            bar_shadow: true,
            ..LauncherSettings::default()
        };
        let gated_bar = Look::resolve(&gated_off, None, true).effects.for_bar();
        assert!(!gated_bar.glow_on);
        assert!(!gated_bar.shadow_on);
        assert_eq!(gated_bar.max_bleed_px(), 0.0);

        // Small blur=5 + offset_y=6 + spread=0 -> ceil(5 * 1.5 + 0 + 6) = 14px.
        let small_shadow = LauncherSettings {
            element_glow: false,
            element_shadow: true,
            bar_shadow: true,
            shadow_blur: 5.0,
            shadow_spread: 0.0,
            shadow_offset_x: 0.0,
            shadow_offset_y: 6.0,
            ..LauncherSettings::default()
        };
        let small_bar = Look::resolve(&small_shadow, None, true).effects.for_bar();
        assert!(!small_bar.glow_on);
        assert!(small_bar.shadow_on);
        assert_eq!(small_bar.max_bleed_px(), 14.0);

        // Medium blur=20 + offset_y=12 + negative spread=-4 (clamped to 0) -> 42px.
        let med_shadow = LauncherSettings {
            element_glow: true,
            bar_glow: false,
            element_shadow: true,
            bar_shadow: true,
            shadow_blur: 20.0,
            shadow_spread: -4.0,
            shadow_offset_x: -2.0,
            shadow_offset_y: 12.0,
            ..LauncherSettings::default()
        };
        let med_bar = Look::resolve(&med_shadow, None, true).effects.for_bar();
        assert!(!med_bar.glow_on);
        assert!(med_bar.shadow_on);
        assert_eq!(med_bar.max_bleed_px(), 42.0);
        assert!((med_bar.shadow_blur - 20.0).abs() < f32::EPSILON);
        assert!((med_bar.shadow_spread - (-4.0)).abs() < f32::EPSILON);
        assert!((med_bar.shadow_offset_x - (-2.0)).abs() < f32::EPSILON);
        assert!((med_bar.shadow_offset_y - 12.0).abs() < f32::EPSILON);

        // Large glow + shadow clamps max_bleed_px cleanly at 64px.
        let huge = LauncherSettings {
            element_glow: true,
            bar_glow: true,
            glow_blur: 48.0,
            glow_spread: 24.0,
            glow_offset_x: 24.0,
            glow_offset_y: -24.0,
            element_shadow: true,
            bar_shadow: true,
            shadow_blur: 40.0,
            shadow_spread: 12.0,
            shadow_offset_x: 10.0,
            shadow_offset_y: 10.0,
            ..LauncherSettings::default()
        };
        let huge_bar = Look::resolve(&huge, None, true).effects.for_bar();
        assert!(huge_bar.glow_on);
        assert!(huge_bar.shadow_on);
        assert_eq!(huge_bar.max_bleed_px(), 64.0);
    }

    #[test]
    fn look_resolves_panel_border_backdrop_dim_and_scrollbar_hover_width() {
        use crate::settings::ScrollbarHoverWidth;

        // Default: panel_border=true, hyprland_border=true, menu_backdrop_dim=36, scrollbar hover=8px.
        let default_look = Look::resolve(&LauncherSettings::default(), None, true);
        assert!(default_look.panel_border);
        assert!(default_look.hyprland_border.is_some());
        assert!(default_look.effects.panel_border);
        assert!(default_look.effects.panel_border_color.is_some());
        assert!(default_look.effects.panel_border_width.is_some());
        assert!((default_look.fill.panel_scrim.a - 0.36).abs() < 0.001);
        assert_eq!(default_look.scrollbar_hover_width, Some(8.0));

        // panel_border=false gates off hyprland_border and clears effects border color/width.
        let no_border = LauncherSettings {
            panel_border: false,
            hyprland_border: true,
            menu_backdrop_dim: 0,
            scrollbar_expand_on_hover: false,
            scrollbar_hover_width: ScrollbarHoverWidth::new(16),
            ..LauncherSettings::default()
        };
        let look_off = Look::resolve(&no_border, None, true);
        assert!(!look_off.panel_border);
        assert!(look_off.hyprland_border.is_none());
        assert!(!look_off.effects.panel_border);
        assert!(look_off.effects.panel_border_color.is_none());
        assert!(look_off.effects.panel_border_width.is_none());
        assert_eq!(look_off.fill.panel_scrim.a, 0.0);
        assert_eq!(look_off.scrollbar_hover_width, None);

        // panel_border=true && hyprland_border=false -> panel_border active with subtle fallback (no hyprland override).
        let subtle_border = LauncherSettings {
            panel_border: true,
            hyprland_border: false,
            menu_backdrop_dim: 100,
            scrollbar_expand_on_hover: true,
            scrollbar_hover_width: ScrollbarHoverWidth::new(16),
            ..LauncherSettings::default()
        };
        let look_subtle = Look::resolve(&subtle_border, None, true);
        assert!(look_subtle.panel_border);
        assert!(look_subtle.hyprland_border.is_none());
        assert!(look_subtle.effects.panel_border);
        assert!(look_subtle.effects.panel_border_color.is_none());
        assert!(look_subtle.effects.panel_border_width.is_none());
        assert_eq!(look_subtle.fill.panel_scrim.a, 1.0);
        assert_eq!(look_subtle.scrollbar_hover_width, Some(16.0));
    }

    #[test]
    fn look_resolves_curated_atmosphere_presets_by_namespace_and_overrides() {
        use crate::presets::{AtmosphereArchetype, AtmosphereOverrides};

        let presets_on = LauncherSettings::fresh_user_defaults();

        // 1. Omarchy Mirai: Signature Rain Glow (cyan glow + deep shadow + 42% dim + bar glow)
        let mirai_toml = "mode = \"dark\"\nbackground = \"#071114\"\ndark_background = \"#050c0f\"\nforeground = \"#cde3e0\"\naccent = \"#3ee0e8\"\n";
        let mirai_look = Look::resolve(&presets_on, Some(("mirai", mirai_toml)), true);
        assert!(mirai_look.preset_is_curated);
        assert_eq!(
            mirai_look.active_preset.archetype,
            AtmosphereArchetype::SignatureMirai
        );
        assert!(mirai_look.effects.glow_on);
        assert!(mirai_look.effects.bar_glow);
        assert!(mirai_look.effects.shadow_on);
        assert!(mirai_look.effects.bar_border);
        assert_eq!(mirai_look.menu_backdrop_dim, 42);
        assert!((mirai_look.fill.panel_scrim.a - 0.42).abs() < 0.001);

        // 2. Omarchy Lumon uses fixed phosphor glow color #6fb8e3 rather than accent #8bc9eb
        let lumon_toml = "mode = \"dark\"\nbackground = \"#16242d\"\nforeground = \"#d6e2ee\"\naccent = \"#8bc9eb\"\n";
        let lumon_look = Look::resolve(&presets_on, Some(("lumon", lumon_toml)), true);
        assert!(lumon_look.preset_is_curated);
        assert_eq!(
            lumon_look.effects.glow_color,
            Rgba8::rgb(0x6f, 0xb8, 0xe3).color()
        );
        assert_eq!(lumon_look.glow.color, Rgba8::rgb(0x6f, 0xb8, 0xe3).color());

        // 3. Namespace separation: Omarchy `rose-pine` (light) vs Strata `rose-pine` (dark)
        let omarchy_rp_toml = "mode = \"light\"\nbackground = \"#faf4ed\"\nforeground = \"#575279\"\naccent = \"#56949f\"\n";
        let omarchy_rp = Look::resolve(&presets_on, Some(("rose-pine", omarchy_rp_toml)), true);
        assert!(omarchy_rp.preset_is_curated);
        assert!(omarchy_rp.is_light);
        assert!(!omarchy_rp.effects.glow_on);
        assert!(omarchy_rp.effects.shadow_on);
        assert!(!omarchy_rp.hyprland_border_enabled);
        assert!(omarchy_rp.hyprland_border.is_none());
        assert_eq!(omarchy_rp.menu_backdrop_dim, 16);

        let strata_rp_settings = LauncherSettings {
            mode: ThemeMode::Theme,
            theme: "rose-pine".to_owned(),
            ..LauncherSettings::fresh_user_defaults()
        };
        let strata_rp = Look::resolve(&strata_rp_settings, None, true);
        assert!(strata_rp.preset_is_curated);
        assert!(!strata_rp.is_light);
        assert!(strata_rp.effects.glow_on);
        assert!(strata_rp.hyprland_border_enabled);
        assert_eq!(strata_rp.menu_backdrop_dim, 36);

        // 4. Sparse override on top of Mirai disables panel_border while keeping Mirai's glow/dim
        let overridden = LauncherSettings {
            theme_effect_presets: true,
            atmosphere_overrides: AtmosphereOverrides {
                panel_border: Some(false),
                glow_blur: Some(30.0),
                ..AtmosphereOverrides::default()
            },
            ..LauncherSettings::default()
        };
        let mirai_ov = Look::resolve(&overridden, Some(("mirai", mirai_toml)), true);
        assert!(!mirai_ov.panel_border);
        assert!(mirai_ov.hyprland_border.is_none());
        assert!((mirai_ov.effects.glow_blur - 30.0).abs() < f32::EPSILON);
        assert_eq!(mirai_ov.menu_backdrop_dim, 42);
    }
}
