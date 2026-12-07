//! Omarchy start menu domain crate: JSONC source loading, translation catalog support,
//! batched guard evaluation, dynamic providers, search scoring, and user pinning.

pub mod actions;
pub mod error;
pub mod guards;
pub mod jsonc;
pub mod model;
pub mod pins;
pub mod providers;
pub mod recent;
pub mod routes;
pub mod search;
pub mod system;
pub mod windows;

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

pub use error::OmarchyError;
pub use model::{AppBadge, DisplayRow, GuardResults, MenuItem, MenuKind, MenuTree, RowSection};
pub use pins::{PinEntry, PinStore, PinTarget, PinnedChild};
pub use recent::RecentFile;
pub use routes::{
    BuiltInMenuRoute, ResolvedMenuRoute, parse_omarchy_menu_route, resolve_omarchy_menu_route,
};
pub use system::{PowerAction, PowerActionKind, SessionInfo};
pub use windows::OpenWindow;

/// Filesystem locations used to pull Omarchy menu definitions, translations, and pins.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OmarchyPaths {
    pub omarchy_root: PathBuf,
    pub default_menu: PathBuf,
    pub user_menu: PathBuf,
    pub language_file: PathBuf,
    pub pins_file: PathBuf,
    pub recent_xbel: PathBuf,
}

impl OmarchyPaths {
    /// Resolves standard Omarchy and XDG paths for the current user environment.
    #[must_use]
    pub fn discover() -> Self {
        let home = std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map_or_else(|| PathBuf::from("/"), PathBuf::from);
        let config_home = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map_or_else(|| home.join(".config"), PathBuf::from);
        let omarchy_root = std::env::var_os("OMARCHY_PATH")
            .filter(|v| !v.is_empty())
            .map_or_else(|| PathBuf::from("/usr/share/omarchy"), PathBuf::from);
        let language_file = std::env::var_os("OMARCHY_LANGUAGE_FILE")
            .filter(|v| !v.is_empty())
            .map_or_else(|| config_home.join("omarchy/language"), PathBuf::from);

        Self {
            default_menu: omarchy_root.join("default/omarchy/omarchy-menu.jsonc"),
            user_menu: config_home.join("omarchy/extensions/omarchy-menu.jsonc"),
            language_file,
            pins_file: config_home.join("omarchy-startmenu/pins.toml"),
            recent_xbel: recent::default_recent_xbel_path(),
            omarchy_root,
        }
    }

    /// Resolves the i18n menu catalog path for `language_code`.
    #[must_use]
    pub fn catalog_path(&self, language_code: &str) -> PathBuf {
        self.omarchy_root
            .join("default/i18n")
            .join(language_code)
            .join("menu.json")
    }
}

/// Loads and merges Omarchy's default menu JSONC, active translation catalog, and user extension.
///
/// # Errors
/// Returns [`OmarchyError`] if the shipped default menu cannot be read or parsed.
pub fn load_menu_tree(paths: &OmarchyPaths) -> Result<MenuTree, OmarchyError> {
    let default_raw =
        fs::read_to_string(&paths.default_menu).map_err(|source| OmarchyError::ReadFile {
            path: paths.default_menu.clone(),
            source,
        })?;
    let default_entries = jsonc::parse_menu_jsonc(&default_raw)?;

    let catalog = load_active_catalog(paths);
    let translated_defaults = jsonc::apply_translations(&default_entries, &catalog);

    let user_entries = read_optional_menu(&paths.user_menu);
    let root_label = catalog.get("root").and_then(|r| r.label.as_deref());

    Ok(jsonc::merge_menu_sources(
        &translated_defaults,
        &user_entries,
        root_label,
    ))
}

fn read_optional_menu(path: &Path) -> Vec<jsonc::RawMenuEntry> {
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    match jsonc::parse_menu_jsonc(&raw) {
        Ok(entries) => entries,
        Err(err) => {
            tracing::warn!(path = %path.display(), error = %err, "ignoring invalid user menu extension");
            Vec::new()
        }
    }
}

fn load_active_catalog(paths: &OmarchyPaths) -> HashMap<String, jsonc::MenuTranslation> {
    let Ok(raw_lang) = fs::read_to_string(&paths.language_file) else {
        return HashMap::new();
    };
    let lang = raw_lang.trim();
    if lang.is_empty() || lang == "en" {
        return HashMap::new();
    }
    let catalog_path = paths.catalog_path(lang);
    let Ok(raw_catalog) = fs::read_to_string(&catalog_path) else {
        return HashMap::new();
    };
    jsonc::parse_translation_catalog(&raw_catalog)
}
