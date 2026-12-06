//! Live Omarchy Quattro and bundled `strata-kit` theme resolution for `runeshell`.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use strata_kit::look::Look;
use strata_kit::theme::{self, Theme, omarchy};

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

/// Resolved theme metadata + Strata [`Look`] token bundle for shell surfaces.
#[derive(Clone, Debug)]
pub struct ShellTheme {
    pub id: String,
    pub name: String,
    pub is_light: bool,
    pub from_omarchy: bool,
    pub look: Look,
}

impl ShellTheme {
    /// Resolves a [`ShellTheme`] from `source`, using `strata-kit` theme mapping.
    #[must_use]
    pub fn load(source: &ThemeSource) -> Self {
        Self::load_from_dir(source, &omarchy_current_dir())
    }

    /// Resolves a [`ShellTheme`] using an explicit Omarchy directory (for tests).
    #[must_use]
    pub fn load_from_dir(source: &ThemeSource, omarchy_dir: &Path) -> Self {
        match source {
            ThemeSource::OmarchyLive => {
                if let Some(disk) = LiveOmarchyDisk::read_from(omarchy_dir)
                    && let (Some(slug), Some(raw)) =
                        (disk.slug.as_deref(), disk.colors_toml.as_deref())
                    && let Some(parsed) = omarchy::theme(slug, raw, omarchy::Variant::Darker)
                {
                    return Self::from_strata_theme(&parsed, true);
                }
                Self::from_bundled_id(theme::DEFAULT_ID)
            }
            ThemeSource::Bundled { id } => Self::from_bundled_id(id),
        }
    }

    fn from_bundled_id(id: &str) -> Self {
        let resolved = theme::bundled_theme(id)
            .or_else(|| theme::bundled_theme(theme::UNKNOWN_ID_FALLBACK))
            .or_else(|| theme::bundled_theme(theme::DEFAULT_ID));
        if let Some(t) = resolved {
            Self::from_strata_theme(t, false)
        } else {
            let look = Look::fallback(true);
            Self {
                id: "fallback-dark".to_owned(),
                name: "Fallback Dark".to_owned(),
                is_light: false,
                from_omarchy: false,
                look,
            }
        }
    }

    fn from_strata_theme(theme: &Theme, from_omarchy: bool) -> Self {
        let mut look = theme.look();
        // Match Strata's crisp shell aesthetic with subtle rounded corners on chips & pills.
        look.roundness = 0.85;
        Self {
            id: theme.id.clone(),
            name: theme.name.clone(),
            is_light: theme.is_light(),
            from_omarchy,
            look,
        }
    }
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
