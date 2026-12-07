//! Native Rust Omarchy theme & background catalog service.
//!
//! Discovers stock and user themes, parses `colors.toml` palettes directly in Rust (zero shell
//! startup latency), respects Omarchy's hardware filter and user-override semantics, enumerates
//! wallpapers with fast header-only dimensions, and delegates all mutations to stock Omarchy
//! scripts (`omarchy-theme-set`, `omarchy-theme-bg-set`, `omarchy-theme-bg-next`,
//! `omarchy-theme-remove`, `omarchy-launch-floating-terminal-with-presentation`).

use std::collections::{BTreeMap, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use startmenu_style::color::{Rgba8, luminance};
use tokio::process::Command;
use toml::de::{DeTable, DeValue};

use crate::ServiceError;
use crate::config::omarchy_config_dir;
use crate::theme::omarchy_current_dir;
use crate::thumbnails::{
    TsvIndexCache, default_thumbnail_cache_dir, is_supported_media_path, is_video_path,
    read_image_dimensions,
};

#[cfg(test)]
mod tests;

/// Preview filename extension precedence when looking for `<theme>/preview.<ext>`.
const PREVIEW_EXTENSION_ORDER: &[&str] = &[
    "png", "jpg", "jpeg", "webp", "avif", "gif", "bmp", "jxl", "mp4", "m4v", "mov", "webm", "mkv",
    "avi",
];

/// Injectable hardware matcher deciding whether a stock theme carrying a `hardware` file should be
/// offered on the current machine.
pub type HardwareMatcher = Arc<dyn Fn(&[String]) -> bool + Send + Sync + 'static>;

type CatalogChangeListener = Arc<dyn Fn(u64) + Send + Sync + 'static>;

/// Configurable filesystem paths backing [`ThemeCatalogService`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThemeCatalogPaths {
    pub system_themes_dir: PathBuf,
    pub user_themes_dir: PathBuf,
    pub user_backgrounds_dir: PathBuf,
    pub current_dir: PathBuf,
    pub thumbnail_cache_dir: PathBuf,
}

impl ThemeCatalogPaths {
    /// Resolves live Omarchy and XDG directories for production runtime.
    #[must_use]
    pub fn live() -> Self {
        let system_themes_dir = std::env::var_os("OMARCHY_PATH")
            .filter(|v| !v.is_empty())
            .map(|p| PathBuf::from(p).join("themes"))
            .unwrap_or_else(|| PathBuf::from("/usr/share/omarchy/themes"));
        let config_dir = omarchy_config_dir();
        Self {
            system_themes_dir,
            user_themes_dir: config_dir.join("themes"),
            user_backgrounds_dir: config_dir.join("backgrounds"),
            current_dir: omarchy_current_dir(),
            thumbnail_cache_dir: default_thumbnail_cache_dir(),
        }
    }

    /// Creates an isolated set of paths rooted inside `root` (for offline hubs and unit tests).
    #[must_use]
    pub fn isolated(root: &Path, current_dir: PathBuf) -> Self {
        Self {
            system_themes_dir: root.join("system-themes"),
            user_themes_dir: root.join("user-themes"),
            user_backgrounds_dir: root.join("user-backgrounds"),
            current_dir,
            thumbnail_cache_dir: root.join("thumbnail-cache"),
        }
    }
}

/// Color swatch palette extracted from an Omarchy theme's `colors.toml`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemePalette {
    pub background: String,
    pub dark_background: String,
    pub darker_background: String,
    pub lighter_background: String,
    pub foreground: String,
    pub accent: String,
    pub selection: String,
    pub muted: String,
    pub red: String,
    pub orange: String,
    pub yellow: String,
    pub green: String,
    pub cyan: String,
    pub blue: String,
    pub magenta: String,
}

impl Default for ThemePalette {
    fn default() -> Self {
        Self {
            background: "#1a1b26".to_owned(),
            dark_background: "#13141c".to_owned(),
            darker_background: "#0e0e14".to_owned(),
            lighter_background: "#24283b".to_owned(),
            foreground: "#c0caf5".to_owned(),
            accent: "#7aa2f7".to_owned(),
            selection: "#292e42".to_owned(),
            muted: "#565f89".to_owned(),
            red: "#f7768e".to_owned(),
            orange: "#ff9e64".to_owned(),
            yellow: "#e0af68".to_owned(),
            green: "#9ece6a".to_owned(),
            cyan: "#7dcfff".to_owned(),
            blue: "#7aa2f7".to_owned(),
            magenta: "#bb9af7".to_owned(),
        }
    }
}

/// Discovered Omarchy theme entry returned by [`ThemeCatalogService::list_themes`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeEntry {
    pub slug: String,
    pub name: String,
    pub dir: PathBuf,
    pub is_user: bool,
    pub is_stock: bool,
    pub deletable: bool,
    pub is_active: bool,
    pub is_light: bool,
    pub preview_path: Option<PathBuf>,
    #[serde(default)]
    pub preview_file_size: Option<u64>,
    pub thumbnail_path: Option<PathBuf>,
    pub background_count: usize,
    pub palette: ThemePalette,
}

/// Discovered wallpaper entry returned by [`ThemeCatalogService::list_backgrounds`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackgroundEntry {
    pub path: PathBuf,
    pub filename: String,
    pub label: String,
    pub theme_slug: String,
    pub is_user: bool,
    pub is_video: bool,
    pub is_active: bool,
    pub thumbnail_path: Option<PathBuf>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub file_size: u64,
}

/// Summary of the currently active Omarchy theme and wallpaper.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CurrentThemeInfo {
    pub slug: Option<String>,
    pub name: Option<String>,
    pub is_light: bool,
    pub background: Option<PathBuf>,
}

struct ThemeCatalogInner {
    paths: ThemeCatalogPaths,
    hardware_matcher: HardwareMatcher,
    thumbnail_index: TsvIndexCache,
    revision: AtomicU64,
    listeners: Mutex<Vec<CatalogChangeListener>>,
}

/// Native Rust Omarchy theme & background catalog service.
#[derive(Clone)]
pub struct ThemeCatalogService {
    inner: Arc<ThemeCatalogInner>,
}

impl std::fmt::Debug for ThemeCatalogService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ThemeCatalogService")
            .field("paths", &self.inner.paths)
            .field("revision", &self.inner.revision.load(Ordering::Acquire))
            .finish_non_exhaustive()
    }
}

impl ThemeCatalogService {
    /// Creates a catalog service using explicit paths and the live Linux hardware matcher.
    #[must_use]
    pub fn new(paths: ThemeCatalogPaths) -> Self {
        Self::with_hardware_matcher(paths, Arc::new(live_hardware_matches))
    }

    /// Creates a catalog service targeting live Omarchy & XDG paths.
    #[must_use]
    pub fn live() -> Self {
        Self::new(ThemeCatalogPaths::live())
    }

    /// Creates a catalog service with an explicit hardware matcher (for deterministic unit tests).
    #[must_use]
    pub fn with_hardware_matcher(
        paths: ThemeCatalogPaths,
        hardware_matcher: HardwareMatcher,
    ) -> Self {
        Self {
            inner: Arc::new(ThemeCatalogInner {
                paths,
                hardware_matcher,
                thumbnail_index: TsvIndexCache::new(),
                revision: AtomicU64::new(1),
                listeners: Mutex::new(Vec::new()),
            }),
        }
    }

    /// Returns the configured filesystem paths for this catalog.
    #[must_use]
    pub fn paths(&self) -> &ThemeCatalogPaths {
        &self.inner.paths
    }

    /// Returns the monotonic revision incremented whenever watched catalog directories change.
    #[must_use]
    pub fn catalog_revision(&self) -> u64 {
        self.inner.revision.load(Ordering::Acquire)
    }

    /// Registers a callback invoked whenever [`Self::invalidate_cache`] bumps the catalog revision.
    pub fn subscribe_changes(&self, listener: impl Fn(u64) + Send + Sync + 'static) {
        self.inner
            .listeners
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(Arc::new(listener));
    }

    /// Marks the catalog as refreshed (typically triggered by `fs_watch`) and notifies listeners.
    pub fn invalidate_cache(&self) -> u64 {
        let next = self
            .inner
            .revision
            .fetch_add(1, Ordering::AcqRel)
            .wrapping_add(1);
        let listeners: Vec<CatalogChangeListener> = self
            .inner
            .listeners
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        for listener in listeners {
            listener(next);
        }
        next
    }

    /// Returns the currently active Omarchy theme slug from `current/theme.name`, if present.
    #[must_use]
    pub fn current_theme_slug(&self) -> Option<String> {
        let raw = fs::read_to_string(self.inner.paths.current_dir.join("theme.name")).ok()?;
        let slug = raw.trim();
        (!slug.is_empty()).then(|| slug.to_owned())
    }

    /// Returns the resolved target path of `current/background`, if present.
    #[must_use]
    pub fn current_background(&self) -> Option<PathBuf> {
        let link = self.inner.paths.current_dir.join("background");
        if let Ok(canon) = fs::canonicalize(&link) {
            return Some(canon);
        }
        fs::read_link(&link).ok()
    }

    /// Returns a summary of the active theme and background.
    #[must_use]
    pub fn current_info(&self) -> CurrentThemeInfo {
        let slug = self.current_theme_slug();
        let name = slug.as_deref().map(theme_display_name);
        let is_light = fs::read_to_string(self.inner.paths.current_dir.join("theme/colors.toml"))
            .ok()
            .or_else(|| slug.as_deref().and_then(|s| self.read_theme_colors_toml(s)))
            .is_some_and(|raw| parse_colors_toml(&raw).1);
        CurrentThemeInfo {
            slug,
            name,
            is_light,
            background: self.current_background(),
        }
    }

    /// Reads `colors.toml` for `slug`, preferring user override dir, then system theme dir, then
    /// `current/theme/colors.toml` if `slug` is currently active.
    #[must_use]
    pub fn read_theme_colors_toml(&self, slug: &str) -> Option<String> {
        let valid_slug = validate_theme_slug(slug).ok()?;
        let user_colors = self
            .inner
            .paths
            .user_themes_dir
            .join(valid_slug)
            .join("colors.toml");
        if let Ok(raw) = fs::read_to_string(&user_colors) {
            return Some(raw);
        }
        let stock_colors = self
            .inner
            .paths
            .system_themes_dir
            .join(valid_slug)
            .join("colors.toml");
        if let Ok(raw) = fs::read_to_string(&stock_colors) {
            return Some(raw);
        }
        if self.current_theme_slug().as_deref() == Some(valid_slug) {
            let current_colors = self.inner.paths.current_dir.join("theme/colors.toml");
            if let Ok(raw) = fs::read_to_string(&current_colors) {
                return Some(raw);
            }
        }
        None
    }

    /// Discovers and merges system and user Omarchy themes, sorted deterministically by display
    /// name (case-insensitive).
    #[must_use]
    pub fn list_themes(&self) -> Vec<ThemeEntry> {
        let paths = &self.inner.paths;
        let active_slug = self.current_theme_slug();

        struct Discovered {
            stock_dir: Option<PathBuf>,
            user_dir: Option<PathBuf>,
            user_is_symlink: bool,
        }

        let mut merged: BTreeMap<String, Discovered> = BTreeMap::new();

        // 1. Stock themes in system_themes_dir (filtered by optional `hardware` file).
        if let Ok(entries) = fs::read_dir(&paths.system_themes_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                let Some(slug) = entry.file_name().to_str().map(str::to_owned) else {
                    continue;
                };
                if validate_theme_slug(&slug).is_err() || !path.is_dir() {
                    continue;
                }
                if !self.stock_theme_hardware_allowed(&path) {
                    continue;
                }
                merged.insert(
                    slug,
                    Discovered {
                        stock_dir: Some(path),
                        user_dir: None,
                        user_is_symlink: false,
                    },
                );
            }
        }

        // 2. User themes / overrides in user_themes_dir (user overrides system by slug).
        if let Ok(entries) = fs::read_dir(&paths.user_themes_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                let Some(slug) = entry.file_name().to_str().map(str::to_owned) else {
                    continue;
                };
                if validate_theme_slug(&slug).is_err() || !path.is_dir() {
                    continue;
                }
                let is_symlink =
                    fs::symlink_metadata(&path).is_ok_and(|meta| meta.file_type().is_symlink());
                merged
                    .entry(slug)
                    .and_modify(|item| {
                        item.user_dir = Some(path.clone());
                        item.user_is_symlink = is_symlink;
                    })
                    .or_insert(Discovered {
                        stock_dir: None,
                        user_dir: Some(path),
                        user_is_symlink: is_symlink,
                    });
            }
        }

        let mut themes: Vec<ThemeEntry> = merged
            .into_iter()
            .filter_map(|(slug, item)| {
                let is_stock = item.stock_dir.is_some();
                let is_user = item.user_dir.is_some();
                let dir = item.user_dir.clone().or_else(|| item.stock_dir.clone())?;
                let deletable = is_user && !is_stock && !item.user_is_symlink;
                let is_active = active_slug.as_deref() == Some(slug.as_str());

                let preview_path = item
                    .user_dir
                    .as_deref()
                    .and_then(find_preview_in_dir)
                    .or_else(|| item.stock_dir.as_deref().and_then(find_preview_in_dir));

                let preview_file_size = preview_path
                    .as_deref()
                    .and_then(|p| fs::metadata(p).ok())
                    .filter(fs::Metadata::is_file)
                    .map(|m| m.len());

                let thumbnail_path = preview_path.as_deref().and_then(|p| {
                    self.inner.thumbnail_index.cached_path_for(
                        &paths.thumbnail_cache_dir,
                        p,
                        Some(&slug),
                    )
                });

                let colors_raw = item
                    .user_dir
                    .as_deref()
                    .and_then(|d| fs::read_to_string(d.join("colors.toml")).ok())
                    .or_else(|| {
                        item.stock_dir
                            .as_deref()
                            .and_then(|d| fs::read_to_string(d.join("colors.toml")).ok())
                    })
                    .or_else(|| {
                        is_active
                            .then(|| {
                                fs::read_to_string(paths.current_dir.join("theme/colors.toml")).ok()
                            })
                            .flatten()
                    });

                let (palette, is_light) = match colors_raw.as_deref() {
                    Some(raw) => parse_colors_toml(raw),
                    None => (ThemePalette::default(), false),
                };

                let background_count = self.count_backgrounds_for_theme(
                    &slug,
                    is_active,
                    item.user_dir.as_deref(),
                    item.stock_dir.as_deref(),
                );

                Some(ThemeEntry {
                    name: theme_display_name(&slug),
                    slug,
                    dir,
                    is_user,
                    is_stock,
                    deletable,
                    is_active,
                    is_light,
                    preview_path,
                    preview_file_size,
                    thumbnail_path,
                    background_count,
                    palette,
                })
            })
            .collect();

        themes.sort_by(|a, b| {
            a.name
                .to_ascii_lowercase()
                .cmp(&b.name.to_ascii_lowercase())
                .then_with(|| a.slug.cmp(&b.slug))
        });

        themes
    }

    /// Discovers available wallpapers for a specific theme (defaulting to the active theme) or
    /// across all themes when `all_themes` is `true`.
    #[must_use]
    pub fn list_backgrounds(&self, theme: Option<&str>, all_themes: bool) -> Vec<BackgroundEntry> {
        let active_slug = self.current_theme_slug();
        let active_bg = self.current_background();
        let mut seen_canonical: HashSet<PathBuf> = HashSet::new();
        let mut results = Vec::new();

        if all_themes {
            let themes = self.list_themes();
            for entry in themes {
                self.collect_backgrounds_for_slug(
                    &entry.slug,
                    entry.is_active,
                    active_bg.as_deref(),
                    &mut seen_canonical,
                    &mut results,
                );
            }
            // If current theme isn't in catalog (e.g. only `current/theme` exists), still include it.
            if let Some(ref cur) = active_slug
                && validate_theme_slug(cur).is_ok()
                && !results.iter().any(|bg| bg.theme_slug == *cur)
            {
                self.collect_backgrounds_for_slug(
                    cur,
                    true,
                    active_bg.as_deref(),
                    &mut seen_canonical,
                    &mut results,
                );
            }
        } else {
            let target_slug = theme
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .or_else(|| active_slug.clone());
            let Some(slug) = target_slug else {
                return Vec::new();
            };
            if validate_theme_slug(&slug).is_err() {
                return Vec::new();
            }
            let is_active_theme = active_slug.as_deref() == Some(slug.as_str());
            self.collect_backgrounds_for_slug(
                &slug,
                is_active_theme,
                active_bg.as_deref(),
                &mut seen_canonical,
                &mut results,
            );
        }

        results.sort_by(|a, b| {
            a.theme_slug
                .cmp(&b.theme_slug)
                .then_with(|| a.is_user.cmp(&b.is_user))
                .then_with(|| {
                    a.filename
                        .to_ascii_lowercase()
                        .cmp(&b.filename.to_ascii_lowercase())
                })
                .then_with(|| a.path.cmp(&b.path))
        });

        results
    }

    /// Validates `slug` and spawns `omarchy-theme-set <slug>` non-blockingly.
    ///
    /// # Errors
    /// Returns [`ServiceError::InvalidArgs`] if `slug` is empty or contains path traversal
    /// characters, or [`ServiceError::Io`] if spawning fails.
    pub async fn apply_theme(&self, slug: &str) -> Result<(), ServiceError> {
        let valid = validate_theme_slug(slug)?;
        spawn_detached("omarchy-theme-set", [valid]).await
    }

    /// Validates and canonicalizes `path` as an existing file and spawns
    /// `omarchy-theme-bg-set <canonical_path>` non-blockingly.
    ///
    /// # Errors
    /// Returns [`ServiceError::InvalidArgs`] if `path` does not exist or is not a file, or
    /// [`ServiceError::Io`] if spawning fails.
    pub async fn set_background(&self, path: &Path) -> Result<(), ServiceError> {
        let canon = resolve_background_path(path)?;
        spawn_detached("omarchy-theme-bg-set", [canon.as_os_str()]).await
    }

    /// Spawns `omarchy-theme-bg-next` non-blockingly.
    ///
    /// # Errors
    /// Returns [`ServiceError::Io`] if spawning fails.
    pub async fn next_background(&self) -> Result<(), ServiceError> {
        spawn_detached("omarchy-theme-bg-next", std::iter::empty::<&OsStr>()).await
    }

    /// Verifies `slug` is marked `deletable` in the catalog and spawns `omarchy-theme-remove <slug>`
    /// non-blockingly.
    ///
    /// # Errors
    /// Returns [`ServiceError::InvalidArgs`] if `slug` is invalid, missing, stock, or symlinked,
    /// or [`ServiceError::Io`] if spawning fails.
    pub async fn remove_theme(&self, slug: &str) -> Result<(), ServiceError> {
        let valid = validate_theme_slug(slug)?;
        let allowed = self
            .list_themes()
            .into_iter()
            .find(|entry| entry.slug == valid)
            .is_some_and(|entry| entry.deletable);
        if !allowed {
            return Err(ServiceError::InvalidArgs(format!(
                "theme `{valid}` is not a deletable user theme"
            )));
        }
        spawn_detached("omarchy-theme-remove", [valid]).await
    }

    /// Spawns `omarchy-launch-floating-terminal-with-presentation omarchy-theme-install`
    /// non-blockingly.
    ///
    /// # Errors
    /// Returns [`ServiceError::Io`] if spawning fails.
    pub async fn install_theme_prompt(&self) -> Result<(), ServiceError> {
        spawn_detached(
            "omarchy-launch-floating-terminal-with-presentation",
            ["omarchy-theme-install"],
        )
        .await
    }

    fn stock_theme_hardware_allowed(&self, theme_dir: &Path) -> bool {
        let hw_file = theme_dir.join("hardware");
        if !hw_file.is_file() {
            return true;
        }
        let Ok(raw) = fs::read_to_string(&hw_file) else {
            return false;
        };
        let compatibles: Vec<String> = raw
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect();
        if compatibles.is_empty() {
            return true;
        }
        (self.inner.hardware_matcher)(&compatibles)
    }

    fn theme_background_dirs(&self, slug: &str, is_active: bool) -> Vec<(PathBuf, bool)> {
        let paths = &self.inner.paths;
        let mut dirs = Vec::new();
        let current_bgs = paths.current_dir.join("theme/backgrounds");
        if is_active && current_bgs.is_dir() {
            dirs.push((current_bgs, false));
        } else {
            let user_theme_bgs = paths.user_themes_dir.join(slug).join("backgrounds");
            if user_theme_bgs.is_dir() {
                dirs.push((user_theme_bgs, false));
            }
            let stock_theme_bgs = paths.system_themes_dir.join(slug).join("backgrounds");
            if stock_theme_bgs.is_dir() {
                dirs.push((stock_theme_bgs, false));
            }
        }
        let user_bgs = paths.user_backgrounds_dir.join(slug);
        if user_bgs.is_dir() {
            dirs.push((user_bgs, true));
        }
        dirs
    }

    fn count_backgrounds_for_theme(
        &self,
        slug: &str,
        is_active: bool,
        user_dir: Option<&Path>,
        stock_dir: Option<&Path>,
    ) -> usize {
        let paths = &self.inner.paths;
        let mut dirs = Vec::new();
        let current_bgs = paths.current_dir.join("theme/backgrounds");
        if is_active && current_bgs.is_dir() {
            dirs.push(current_bgs);
        } else {
            if let Some(ud) = user_dir {
                let d = ud.join("backgrounds");
                if d.is_dir() {
                    dirs.push(d);
                }
            }
            if let Some(sd) = stock_dir {
                let d = sd.join("backgrounds");
                if d.is_dir() {
                    dirs.push(d);
                }
            }
        }
        let user_bgs = paths.user_backgrounds_dir.join(slug);
        if user_bgs.is_dir() {
            dirs.push(user_bgs);
        }

        let mut seen = HashSet::new();
        for dir in dirs {
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if !is_supported_media_path(&path) {
                    continue;
                }
                if !fs::metadata(&path).is_ok_and(|m| m.is_file()) {
                    continue;
                }
                let dedup_key = fs::canonicalize(&path).unwrap_or(path);
                seen.insert(dedup_key);
            }
        }
        seen.len()
    }

    fn collect_backgrounds_for_slug(
        &self,
        slug: &str,
        is_active_theme: bool,
        active_bg: Option<&Path>,
        seen_canonical: &mut HashSet<PathBuf>,
        out: &mut Vec<BackgroundEntry>,
    ) {
        let cache_dir = &self.inner.paths.thumbnail_cache_dir;
        for (dir, is_user) in self.theme_background_dirs(slug, is_active_theme) {
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if !is_supported_media_path(&path) {
                    continue;
                }
                let Ok(meta) = fs::metadata(&path) else {
                    continue;
                };
                if !meta.is_file() {
                    continue;
                }
                let canon = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
                if !seen_canonical.insert(canon.clone()) {
                    continue;
                }

                let filename = entry.file_name().to_string_lossy().into_owned();
                let is_video = is_video_path(&path);
                let is_active = active_bg.is_some_and(|active| active == canon || active == path);
                let thumbnail_path = self
                    .inner
                    .thumbnail_index
                    .cached_path_for(cache_dir, &path, None);
                let (width, height) = if is_video {
                    (None, None)
                } else {
                    read_image_dimensions(&path).unzip()
                };

                out.push(BackgroundEntry {
                    label: clean_background_label(&filename),
                    path,
                    filename,
                    theme_slug: slug.to_owned(),
                    is_user,
                    is_video,
                    is_active,
                    thumbnail_path,
                    width,
                    height,
                    file_size: meta.len(),
                });
            }
        }
    }
}

/// Validates a theme slug to prevent empty names, hidden dotfiles, leading-`-` CLI flag
/// injection, control characters, NUL bytes, or path traversal.
///
/// # Errors
/// Returns [`ServiceError::InvalidArgs`] if `slug` is invalid.
pub fn validate_theme_slug(slug: &str) -> Result<&str, ServiceError> {
    let trimmed = slug.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('.')
        || trimmed.starts_with('-')
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains('\0')
        || trimmed.contains("..")
        || trimmed.chars().any(char::is_control)
    {
        return Err(ServiceError::InvalidArgs(format!(
            "invalid theme slug: {slug:?}"
        )));
    }
    Ok(trimmed)
}

/// Validates and canonicalizes a wallpaper file path so downstream CLI tools receive an absolute
/// canonical [`PathBuf`] that cannot be parsed as a leading-`-` option flag.
fn resolve_background_path(path: &Path) -> Result<PathBuf, ServiceError> {
    if path.as_os_str().is_empty() || path.as_os_str().as_encoded_bytes().contains(&0) {
        return Err(ServiceError::InvalidArgs(format!(
            "invalid background path: {}",
            path.display()
        )));
    }
    let canon = fs::canonicalize(path).map_err(|_| {
        ServiceError::InvalidArgs(format!(
            "background file does not exist: {}",
            path.display()
        ))
    })?;
    if !canon.is_file() {
        return Err(ServiceError::InvalidArgs(format!(
            "background path is not a regular file: {}",
            path.display()
        )));
    }
    Ok(canon)
}

/// Converts a theme slug like `"tokyo-night"` into Omarchy's display name `"Tokyo Night"`.
#[must_use]
pub fn theme_display_name(slug: &str) -> String {
    let mut out = String::with_capacity(slug.len());
    let mut capitalize_next = true;
    for ch in slug.chars() {
        if ch == '-' {
            out.push(' ');
            capitalize_next = true;
        } else if capitalize_next {
            for upper in ch.to_uppercase() {
                out.push(upper);
            }
            capitalize_next = false;
        } else {
            out.push(ch);
        }
    }
    out
}

/// Formats a wallpaper filename (e.g. `"01-tokyo-night_sky.png"`) into a clean human label
/// (`"Tokyo Night Sky"`).
#[must_use]
pub fn clean_background_label(filename: &str) -> String {
    let stem = Path::new(filename)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(filename);

    // Strip leading numeric ordering prefix like `01-`, `02_`, `03 - ` when followed by text.
    let stripped = strip_numeric_prefix(stem);
    let base = if stripped.is_empty() { stem } else { stripped };

    let mut words = Vec::new();
    for raw_word in base.split(|c: char| c == '-' || c == '_' || c.is_whitespace()) {
        if raw_word.is_empty() {
            continue;
        }
        let mut chars = raw_word.chars();
        if let Some(first) = chars.next() {
            let mut word = String::with_capacity(raw_word.len());
            for upper in first.to_uppercase() {
                word.push(upper);
            }
            word.push_str(chars.as_str());
            words.push(word);
        }
    }

    if words.is_empty() {
        stem.to_owned()
    } else {
        words.join(" ")
    }
}

fn strip_numeric_prefix(s: &str) -> &str {
    let bytes = s.as_bytes();
    let mut idx = 0;
    while idx < bytes.len() && bytes[idx].is_ascii_digit() {
        idx += 1;
    }
    if idx == 0 || idx >= bytes.len() {
        return s;
    }
    let rest = &s[idx..];
    let after_sep = rest.trim_start_matches(['-', '_', ' ']);
    if after_sep.len() < rest.len() && !after_sep.is_empty() {
        after_sep
    } else {
        s
    }
}

/// Parses an Omarchy `colors.toml` string into `(ThemePalette, is_light)` with graceful defaults
/// for missing or malformed fields.
#[must_use]
pub fn parse_colors_toml(raw: &str) -> (ThemePalette, bool) {
    let defaults = ThemePalette::default();
    let Ok(doc) = DeTable::parse(raw) else {
        return (defaults, false);
    };
    let values = doc.get_ref();
    let get_str = |key: &str| match values.get(key).map(|v| v.get_ref()) {
        Some(DeValue::String(s)) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        }
        _ => None,
    };

    let background = get_str("background").unwrap_or_else(|| defaults.background.clone());
    let dark_background = get_str("dark_background").unwrap_or_else(|| background.clone());
    let darker_background = get_str("darker_background").unwrap_or_else(|| dark_background.clone());
    let lighter_background = get_str("lighter_background").unwrap_or_else(|| background.clone());
    let foreground = get_str("foreground").unwrap_or_else(|| defaults.foreground.clone());
    let accent = get_str("accent").unwrap_or_else(|| defaults.accent.clone());
    let selection = get_str("selection")
        .or_else(|| get_str("selection_background"))
        .unwrap_or_else(|| lighter_background.clone());
    let muted = get_str("muted")
        .or_else(|| get_str("color8"))
        .unwrap_or_else(|| defaults.muted.clone());
    let red = get_str("red")
        .or_else(|| get_str("color1"))
        .unwrap_or_else(|| defaults.red.clone());
    let yellow = get_str("yellow")
        .or_else(|| get_str("color3"))
        .unwrap_or_else(|| defaults.yellow.clone());
    let orange = get_str("orange").unwrap_or_else(|| defaults.orange.clone());
    let green = get_str("green")
        .or_else(|| get_str("color2"))
        .unwrap_or_else(|| defaults.green.clone());
    let cyan = get_str("cyan")
        .or_else(|| get_str("color6"))
        .unwrap_or_else(|| defaults.cyan.clone());
    let blue = get_str("blue")
        .or_else(|| get_str("color4"))
        .unwrap_or_else(|| defaults.blue.clone());
    let magenta = get_str("magenta")
        .or_else(|| get_str("color5"))
        .unwrap_or_else(|| defaults.magenta.clone());

    let is_light = match get_str("mode").as_deref() {
        Some(m) if m.eq_ignore_ascii_case("light") => true,
        Some(m) if m.eq_ignore_ascii_case("dark") => false,
        _ => Rgba8::parse_hex(&background).is_some_and(|rgb| luminance(rgb) > 0.45),
    };

    let palette = ThemePalette {
        background,
        dark_background,
        darker_background,
        lighter_background,
        foreground,
        accent,
        selection,
        muted,
        red,
        orange,
        yellow,
        green,
        cyan,
        blue,
        magenta,
    };
    (palette, is_light)
}

fn find_preview_in_dir(theme_dir: &Path) -> Option<PathBuf> {
    if !theme_dir.is_dir() {
        return None;
    }

    // 1. Prefer `preview.{png,jpg,jpeg,webp,avif,...}` (case-insensitive) in the theme root.
    if let Ok(entries) = fs::read_dir(theme_dir) {
        let mut best: Option<(usize, PathBuf)> = None;
        for entry in entries.flatten() {
            let path = entry.path();
            if !fs::metadata(&path).is_ok_and(|m| m.is_file()) {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if !stem.eq_ignore_ascii_case("preview") {
                continue;
            }
            let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
                continue;
            };
            if let Some(rank) = PREVIEW_EXTENSION_ORDER
                .iter()
                .position(|candidate| ext.eq_ignore_ascii_case(candidate))
                && best.as_ref().is_none_or(|(best_rank, best_path)| {
                    rank < *best_rank || (rank == *best_rank && path < *best_path)
                })
            {
                best = Some((rank, path));
            }
        }
        if let Some((_, found)) = best {
            return Some(found);
        }
    }

    // 2. Fallback: lexicographically first supported image/video in `backgrounds/`.
    let bg_dir = theme_dir.join("backgrounds");
    if let Ok(entries) = fs::read_dir(&bg_dir) {
        let mut candidates: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| is_supported_media_path(p) && fs::metadata(p).is_ok_and(|m| m.is_file()))
            .collect();
        candidates.sort();
        if let Some(first) = candidates.into_iter().next() {
            return Some(first);
        }
    }

    None
}

fn live_hardware_matches(wanted: &[String]) -> bool {
    let mut host_ids: Vec<String> = Vec::new();

    // Device-tree compatible strings (NUL-separated, matching `omarchy-hw-match-device-tree`).
    for dt_path in [
        "/proc/device-tree/compatible",
        "/sys/firmware/devicetree/base/compatible",
    ] {
        if let Ok(bytes) = fs::read(dt_path) {
            for part in bytes.split(|&b| b == 0) {
                if let Ok(text) = std::str::from_utf8(part) {
                    let trimmed = text.trim();
                    if !trimmed.is_empty() {
                        host_ids.push(trimmed.to_owned());
                    }
                }
            }
            if !host_ids.is_empty() {
                break;
            }
        }
    }

    // DMI product name fallback for x86 machines.
    if let Ok(product) = fs::read_to_string("/sys/devices/virtual/dmi/id/product_name") {
        let trimmed = product.trim();
        if !trimmed.is_empty() {
            host_ids.push(trimmed.to_owned());
        }
    }

    wanted
        .iter()
        .any(|w| host_ids.iter().any(|host| host.eq_ignore_ascii_case(w)))
}

async fn spawn_detached<I, S>(program: &str, args: I) -> Result<(), ServiceError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    tokio::spawn(async move {
        let _ = child.wait().await;
    });
    Ok(())
}
