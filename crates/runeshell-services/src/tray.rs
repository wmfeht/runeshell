//! System Tray service hosting `org.kde.StatusNotifierWatcher`, querying
//! `org.kde.StatusNotifierItem` properties/pixmaps, and bridging `com.canonical.dbusmenu`.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex as AsyncMutex;
use zbus::fdo::{DBusProxy, PropertiesProxy};
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};
use zbus::{Connection, MatchRule, MessageStream, Proxy};

use crate::ServiceError;

pub const SNW_BUS_NAME: &str = "org.kde.StatusNotifierWatcher";
pub const SNW_OBJECT_PATH: &str = "/StatusNotifierWatcher";
pub const SNI_INTERFACE: &str = "org.kde.StatusNotifierItem";
pub const SNI_DEFAULT_PATH: &str = "/StatusNotifierItem";
pub const DBUSMENU_INTERFACE: &str = "com.canonical.dbusmenu";

/// Canonical `StatusNotifierItem.Status` visibility state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TrayStatus {
    Passive,
    #[default]
    Active,
    NeedsAttention,
}

impl TrayStatus {
    /// Parses a StatusNotifierItem `Status` string (`"Passive"`, `"Active"`, `"NeedsAttention"`).
    #[must_use]
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "passive" => Self::Passive,
            "needsattention" | "needs-attention" | "needs_attention" => Self::NeedsAttention,
            _ => Self::Active,
        }
    }
}

/// Metadata extracted from a StatusNotifierItem ARGB32 `IconPixmap` entry.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrayPixmapMeta {
    pub width: i32,
    pub height: i32,
    pub byte_len: usize,
    pub has_pixels: bool,
}

/// Recursive menu entry parsed from `com.canonical.dbusmenu.GetLayout`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrayMenuItem {
    pub id: i32,
    pub label: String,
    pub enabled: bool,
    pub visible: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toggle_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toggle_state: Option<i32>,
    pub is_separator: bool,
    #[serde(default)]
    pub children: Vec<TrayMenuItem>,
}

/// Serializable state for a single StatusNotifierItem in the tray.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrayItem {
    /// Unique watcher registration key (`<bus_name><object_path>`).
    pub service_key: String,
    /// D-Bus bus name owning this SNI object.
    pub bus_name: String,
    /// D-Bus object path (typically `/StatusNotifierItem`).
    pub object_path: String,
    /// Application-reported `Id` property (e.g. `"hokum"`, `"steam"`).
    pub id: String,
    /// Human-readable title (`Title` property).
    pub title: String,
    /// Visibility status (`Passive`, `Active`, `NeedsAttention`).
    pub status: TrayStatus,
    /// Optional freedesktop icon name (`IconName` property).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_name: Option<String>,
    /// Optional app-supplied icon theme root (`IconThemePath` property).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_theme_path: Option<String>,
    /// Resolved on-disk icon path when found via XDG icon lookup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_path: Option<String>,
    /// `true` when the icon follows the freedesktop `*-symbolic` naming convention and should be
    /// tinted with the active bar foreground color.
    pub is_symbolic: bool,
    /// Best ARGB32 pixmap metadata when `IconPixmap` is populated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pixmap: Option<TrayPixmapMeta>,
    /// Tooltip title (`ToolTip.2`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tooltip_title: Option<String>,
    /// Tooltip body (`ToolTip.3`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tooltip_description: Option<String>,
    /// Whether primary click should open the menu instead of `Activate` (`ItemIsMenu`).
    pub item_is_menu: bool,
    /// Optional `com.canonical.dbusmenu` object path (`Menu` property).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub menu_path: Option<String>,
}

impl TrayItem {
    /// Best tooltip label for bar hover display (`tooltip_title || title || id`).
    #[must_use]
    pub fn display_tooltip(&self) -> &str {
        if let Some(tip) = self.tooltip_title.as_deref()
            && !tip.trim().is_empty()
        {
            return tip;
        }
        if !self.title.trim().is_empty() {
            return &self.title;
        }
        &self.id
    }
}

/// Snapshot of all registered tray items exposed through [`crate::ShellSnapshot`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraySnapshot {
    pub available: bool,
    pub watcher_hosted: bool,
    pub items: Vec<TrayItem>,
}

impl TraySnapshot {
    /// Serializes this snapshot to a JSON value.
    #[must_use]
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
    }

    /// Serializes just the tray items array to a JSON value.
    #[must_use]
    pub fn items_json(&self) -> serde_json::Value {
        serde_json::to_value(&self.items).unwrap_or(serde_json::Value::Array(Vec::new()))
    }
}

/// Detects whether an icon name or filename follows the freedesktop `*-symbolic` convention.
#[must_use]
pub fn is_symbolic_icon(name_or_path: &str) -> bool {
    let trimmed = name_or_path.trim();
    if trimmed.is_empty() {
        return false;
    }
    let stem = Path::new(trimmed)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(trimmed);
    let without_ext = stem
        .strip_suffix(".svg")
        .or_else(|| stem.strip_suffix(".png"))
        .or_else(|| stem.strip_suffix(".symbolic.png"))
        .unwrap_or(stem);
    stem.ends_with(".symbolic.png")
        || without_ext.ends_with("-symbolic")
        || without_ext.ends_with("-symbolic-rtl")
        || without_ext.ends_with("-symbolic-ltr")
}

/// Returns `true` for tray app IDs owned natively by Omarchy bar widgets (filtered out of the
/// generic tray by default to avoid duplicates).
#[must_use]
pub fn is_omarchy_owned(id: &str) -> bool {
    matches!(
        id.trim().to_ascii_lowercase().as_str(),
        "localsend" | "nm-applet" | "blueman" | "blueman-tray"
    )
}

/// Filters tray items according to SNI visibility (`Passive` hidden) and optional Omarchy-owned
/// duplicate suppression.
#[must_use]
pub fn filter_visible_items(items: &[TrayItem], exclude_omarchy_owned: bool) -> Vec<TrayItem> {
    items
        .iter()
        .filter(|item| item.status != TrayStatus::Passive)
        .filter(|item| !exclude_omarchy_owned || !is_omarchy_owned(&item.id))
        .cloned()
        .collect()
}

/// Splits an SNI registration entry (`"org.foo.Bar/StatusNotifierItem"`, `":1.42/org/..."`, or
/// `"org.foo.Bar"`) into `(bus_name, object_path)`.
#[must_use]
pub fn parse_sni_service_key(service: &str, sender: Option<&str>) -> Option<(String, String)> {
    let trimmed = service.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with('/') {
        let bus = sender?.trim();
        if bus.is_empty() {
            return None;
        }
        return Some((bus.to_owned(), trimmed.to_owned()));
    }
    if let Some((bus, rest)) = trimmed.split_once('/') {
        if bus.is_empty() {
            return None;
        }
        return Some((bus.to_owned(), format!("/{rest}")));
    }
    Some((trimmed.to_owned(), SNI_DEFAULT_PATH.to_owned()))
}

/// Formats a canonical watcher registration key `<bus_name><object_path>`.
#[must_use]
pub fn format_sni_service_key(bus_name: &str, object_path: &str) -> String {
    let path = if object_path.starts_with('/') {
        object_path
    } else {
        SNI_DEFAULT_PATH
    };
    format!("{bus_name}{path}")
}

/// Maximum accepted width/height (in pixels) for an SNI `IconPixmap` entry to guard against
/// malformed D-Bus payloads.
const MAX_PIXMAP_DIMENSION: u32 = 4096;

/// Returns `true` when `(width, height)` are valid positive dimensions within bounds and
/// `byte_len` contains at least `width * height * 4` bytes.
fn has_complete_pixels(width: i32, height: i32, byte_len: usize) -> bool {
    let Ok(w) = u32::try_from(width) else {
        return false;
    };
    let Ok(h) = u32::try_from(height) else {
        return false;
    };
    if w == 0 || h == 0 || w > MAX_PIXMAP_DIMENSION || h > MAX_PIXMAP_DIMENSION {
        return false;
    }
    usize::try_from(w)
        .ok()
        .and_then(|wu| usize::try_from(h).ok().and_then(|hu| wu.checked_mul(hu)))
        .and_then(|px| px.checked_mul(4))
        .is_some_and(|need| byte_len >= need)
}

/// Selects the best ARGB32 pixmap entry from `IconPixmap` / `AttentionIconPixmap`, preferring
/// complete pixel buffers with the smallest dimension `>= 32px` (crisp on 1x-2x displays) or
/// otherwise the largest available positive-dimension pixmap.
#[must_use]
pub fn select_best_pixmap_entry(pixmaps: &[(i32, i32, Vec<u8>)]) -> Option<&(i32, i32, Vec<u8>)> {
    pixmaps
        .iter()
        .filter(|(w, h, data)| *w > 0 && *h > 0 && !data.is_empty())
        .min_by_key(|(w, h, data)| {
            let invalid_rank = u8::from(!has_complete_pixels(*w, *h, data.len()));
            let max_dim = (*w).max(*h);
            let size_rank = if max_dim >= 32 {
                (0u8, max_dim - 32)
            } else {
                (1u8, 32 - max_dim)
            };
            (invalid_rank, size_rank)
        })
}

/// Selects the best ARGB32 pixmap metadata from `IconPixmap`, preferring complete valid icons
/// closest to `>= 32px` or otherwise the largest available positive-dimension pixmap.
#[must_use]
pub fn select_best_pixmap(pixmaps: &[(i32, i32, Vec<u8>)]) -> Option<TrayPixmapMeta> {
    let best = select_best_pixmap_entry(pixmaps)?;
    Some(TrayPixmapMeta {
        width: best.0,
        height: best.1,
        byte_len: best.2.len(),
        has_pixels: has_complete_pixels(best.0, best.1, best.2.len()),
    })
}

/// Converts network-byte-order ARGB32 (as transmitted by SNI `IconPixmap`) to RGBA8888.
#[must_use]
pub fn argb32_to_rgba8888(argb: &[u8]) -> Vec<u8> {
    let mut rgba = Vec::with_capacity(argb.len());
    for &[a, r, g, b] in argb.as_chunks::<4>().0 {
        rgba.push(r);
        rgba.push(g);
        rgba.push(b);
        rgba.push(a);
    }
    rgba
}

const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

fn crc32_ieee(parts: &[&[u8]]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for part in parts {
        for &byte in *part {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    const MOD_ADLER: u32 = 65_521;
    let mut s1: u32 = 1;
    let mut s2: u32 = 0;
    for &byte in data {
        s1 = (s1 + u32::from(byte)) % MOD_ADLER;
        s2 = (s2 + s1) % MOD_ADLER;
    }
    (s2 << 16) | s1
}

fn write_png_chunk(out: &mut Vec<u8>, chunk_type: [u8; 4], data: &[u8]) {
    let len = u32::try_from(data.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(&chunk_type);
    out.extend_from_slice(data);
    let crc = crc32_ieee(&[&chunk_type, data]);
    out.extend_from_slice(&crc.to_be_bytes());
}

/// Encodes straight RGBA8888 pixel data into a standards-compliant 8-bit RGBA PNG using
/// uncompressed DEFLATE stored blocks inside a zlib stream.
#[must_use]
pub fn encode_rgba_png(width: u32, height: u32, rgba: &[u8]) -> Option<Vec<u8>> {
    if width == 0 || height == 0 || width > MAX_PIXMAP_DIMENSION || height > MAX_PIXMAP_DIMENSION {
        return None;
    }
    let w = usize::try_from(width).ok()?;
    let h = usize::try_from(height).ok()?;
    let row_bytes = w.checked_mul(4)?;
    let expected_rgba = row_bytes.checked_mul(h)?;
    if rgba.len() < expected_rgba {
        return None;
    }

    let raw_len = row_bytes.checked_add(1)?.checked_mul(h)?;
    let mut raw = Vec::with_capacity(raw_len);
    for row in 0..h {
        raw.push(0u8); // Filter type 0 (None)
        let start = row * row_bytes;
        raw.extend_from_slice(&rgba[start..start + row_bytes]);
    }

    const MAX_STORED_BLOCK: usize = 65_535;
    let num_blocks = raw.len().div_ceil(MAX_STORED_BLOCK).max(1);
    let mut zlib = Vec::with_capacity(2 + raw.len() + num_blocks * 5 + 4);
    zlib.push(0x78); // CMF: DEFLATE, 32K window
    zlib.push(0x01); // FLG: no dict, fastest, check bits valid ((0x7801 % 31) == 0)

    let mut offset = 0usize;
    while offset < raw.len() {
        let remaining = raw.len() - offset;
        let block_len = remaining.min(MAX_STORED_BLOCK);
        let is_final = offset + block_len >= raw.len();
        zlib.push(u8::from(is_final));
        let len_u16 = u16::try_from(block_len).ok()?;
        let nlen_u16 = !len_u16;
        zlib.extend_from_slice(&len_u16.to_le_bytes());
        zlib.extend_from_slice(&nlen_u16.to_le_bytes());
        zlib.extend_from_slice(&raw[offset..offset + block_len]);
        offset += block_len;
    }
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8; // bit depth: 8
    ihdr[9] = 6; // color type: RGBA
    ihdr[10] = 0; // compression: deflate
    ihdr[11] = 0; // filter: adaptive
    ihdr[12] = 0; // interlace: none

    let mut png = Vec::with_capacity(8 + 25 + 12 + zlib.len() + 12);
    png.extend_from_slice(&PNG_SIGNATURE);
    write_png_chunk(&mut png, *b"IHDR", &ihdr);
    write_png_chunk(&mut png, *b"IDAT", &zlib);
    write_png_chunk(&mut png, *b"IEND", &[]);
    Some(png)
}

/// Maximum number of cached synthesized pixmap PNG files retained in the tray icon cache.
const MAX_CACHED_TRAY_ICONS: usize = 256;

fn per_user_temp_scope() -> String {
    for var in ["UID", "USER"] {
        if let Ok(val) = std::env::var(var) {
            let clean: String = val
                .trim()
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
                .collect();
            if !clean.is_empty() {
                return clean;
            }
        }
    }
    format!("pid-{}", std::process::id())
}

/// Default cache directory for PNG files synthesized from SNI `IconPixmap` / `AttentionIconPixmap`
/// buffers (`$XDG_CACHE_HOME/runeshell/tray-icons`).
#[must_use]
pub fn default_tray_icon_cache_dir() -> PathBuf {
    if let Ok(xdg_cache) = std::env::var("XDG_CACHE_HOME")
        && !xdg_cache.trim().is_empty()
    {
        return PathBuf::from(xdg_cache).join("runeshell/tray-icons");
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.trim().is_empty()
    {
        return PathBuf::from(home).join(".cache/runeshell/tray-icons");
    }
    if let Ok(runtime_dir) = std::env::var("XDG_RUNTIME_DIR")
        && !runtime_dir.trim().is_empty()
    {
        return PathBuf::from(runtime_dir).join("runeshell/tray-icons");
    }
    std::env::temp_dir()
        .join(format!("runeshell-{}", per_user_temp_scope()))
        .join("tray-icons")
}

fn is_nonempty_file(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.len() > 0)
}

fn ensure_private_cache_dir(cache_dir: &Path) -> Result<(), ServiceError> {
    std::fs::create_dir_all(cache_dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(cache_dir, std::fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

fn prune_tray_icon_cache(cache_dir: &Path, max_entries: usize, keep: &Path) {
    let Ok(read_dir) = std::fs::read_dir(cache_dir) else {
        return;
    };
    let mut pngs: Vec<(SystemTime, PathBuf)> = Vec::new();
    for entry in read_dir.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("png") {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
        pngs.push((mtime, path));
    }
    if pngs.len() <= max_entries {
        return;
    }
    pngs.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let to_remove = pngs.len() - max_entries;
    let mut removed = 0usize;
    for (_, path) in pngs {
        if removed >= to_remove {
            break;
        }
        if path == keep {
            continue;
        }
        if std::fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
}

fn fnv1a_128_pixmap_hash(width: u32, height: u32, argb_bytes: &[u8]) -> String {
    const OFFSET_BASIS: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    const PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;
    let mut hash = OFFSET_BASIS;
    for byte in width
        .to_be_bytes()
        .into_iter()
        .chain(height.to_be_bytes())
        .chain(argb_bytes.iter().copied())
    {
        hash ^= u128::from(byte);
        hash = hash.wrapping_mul(PRIME);
    }
    format!("{hash:032x}")
}

/// Converts a big-endian ARGB32 SNI pixmap into an RGBA8 PNG and caches it atomically under
/// `cache_dir/<hash>.png`.
///
/// # Errors
/// Returns [`ServiceError`] if the pixmap dimensions or byte length are invalid, or if disk I/O
/// fails.
pub fn cache_pixmap_png(
    cache_dir: &Path,
    width: i32,
    height: i32,
    argb32: &[u8],
) -> Result<PathBuf, ServiceError> {
    if !has_complete_pixels(width, height, argb32.len()) {
        return Err(ServiceError::InvalidArgs(format!(
            "invalid SNI pixmap dimensions or length: {width}x{height} ({} bytes)",
            argb32.len()
        )));
    }
    let w = u32::try_from(width)
        .map_err(|_| ServiceError::InvalidArgs(format!("invalid pixmap width: {width}")))?;
    let h = u32::try_from(height)
        .map_err(|_| ServiceError::InvalidArgs(format!("invalid pixmap height: {height}")))?;
    let pixel_bytes = usize::try_from(w)
        .ok()
        .and_then(|wu| usize::try_from(h).ok().and_then(|hu| wu.checked_mul(hu)))
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| ServiceError::InvalidArgs("pixmap byte size overflow".to_owned()))?;
    let exact_argb = &argb32[..pixel_bytes];

    let hash = fnv1a_128_pixmap_hash(w, h, exact_argb);
    let dest = cache_dir.join(format!("{hash}.png"));
    if is_nonempty_file(&dest) {
        return Ok(dest);
    }

    ensure_private_cache_dir(cache_dir)?;
    let rgba = argb32_to_rgba8888(exact_argb);
    let png_bytes = encode_rgba_png(w, h, &rgba)
        .ok_or_else(|| ServiceError::InvalidArgs("failed to encode pixmap as PNG".to_owned()))?;

    use std::io::Write;
    let mut tmp = tempfile::NamedTempFile::new_in(cache_dir)?;
    tmp.write_all(&png_bytes)?;
    tmp.flush()?;
    match tmp.persist(&dest) {
        Ok(_) => {
            prune_tray_icon_cache(cache_dir, MAX_CACHED_TRAY_ICONS, &dest);
            Ok(dest)
        }
        Err(err) => {
            if is_nonempty_file(&dest) {
                Ok(dest)
            } else {
                Err(ServiceError::Io(err.error))
            }
        }
    }
}

fn push_unique_path(dirs: &mut Vec<PathBuf>, candidate: PathBuf) {
    if !candidate.as_os_str().is_empty() && !dirs.iter().any(|existing| existing == &candidate) {
        dirs.push(candidate);
    }
}

/// Default XDG icon theme search directories on Linux.
#[must_use]
pub fn default_xdg_icon_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(xdg_data) = std::env::var("XDG_DATA_HOME")
        && !xdg_data.trim().is_empty()
    {
        let data_home = PathBuf::from(xdg_data);
        push_unique_path(&mut dirs, data_home.join("icons"));
        push_unique_path(&mut dirs, data_home.join("pixmaps"));
        push_unique_path(&mut dirs, data_home.join("flatpak/exports/share/icons"));
    } else if let Ok(home) = std::env::var("HOME")
        && !home.trim().is_empty()
    {
        let home_path = PathBuf::from(&home);
        push_unique_path(&mut dirs, home_path.join(".local/share/icons"));
        push_unique_path(&mut dirs, home_path.join(".icons"));
        push_unique_path(&mut dirs, home_path.join(".local/share/pixmaps"));
        push_unique_path(
            &mut dirs,
            home_path.join(".local/share/flatpak/exports/share/icons"),
        );
    }
    if let Ok(xdg_data_dirs) = std::env::var("XDG_DATA_DIRS") {
        for raw_dir in xdg_data_dirs.split(':') {
            let trimmed = raw_dir.trim();
            if trimmed.is_empty() {
                continue;
            }
            let base = PathBuf::from(trimmed);
            push_unique_path(&mut dirs, base.join("icons"));
            push_unique_path(&mut dirs, base.join("pixmaps"));
        }
    }
    push_unique_path(&mut dirs, PathBuf::from("/usr/local/share/icons"));
    push_unique_path(&mut dirs, PathBuf::from("/usr/share/icons"));
    push_unique_path(&mut dirs, PathBuf::from("/usr/share/icons/hicolor"));
    push_unique_path(&mut dirs, PathBuf::from("/usr/share/pixmaps"));
    push_unique_path(
        &mut dirs,
        PathBuf::from("/var/lib/flatpak/exports/share/icons"),
    );
    dirs
}

fn is_safe_theme_name(name: &str) -> bool {
    if name.is_empty() || name.contains(['/', '\\', '\0']) {
        return false;
    }
    let mut components = Path::new(name).components();
    matches!(components.next(), Some(std::path::Component::Normal(_)))
        && components.next().is_none()
}

fn is_safe_relative_icon_name(name: &str) -> bool {
    if name.is_empty() || name.contains(['\\', '\0']) {
        return false;
    }
    let mut saw_normal = false;
    for comp in Path::new(name).components() {
        match comp {
            std::path::Component::Normal(_) => saw_normal = true,
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir
            | std::path::Component::RootDir
            | std::path::Component::Prefix(_) => return false,
        }
    }
    saw_normal
}

fn push_unique_theme(themes: &mut Vec<String>, candidate: &str) {
    let trimmed = candidate.trim().trim_matches(|c| c == '"' || c == '\'');
    if is_safe_theme_name(trimmed) && !themes.iter().any(|existing| existing == trimmed) {
        themes.push(trimmed.to_owned());
    }
}

fn parse_gtk_icon_theme(contents: &str) -> Option<String> {
    for line in contents.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('[') {
            continue;
        }
        if let Some((key, value)) = trimmed.split_once('=')
            && key.trim().eq_ignore_ascii_case("gtk-icon-theme-name")
        {
            let theme = value.trim().trim_matches(|c| c == '"' || c == '\'');
            if !theme.is_empty() {
                return Some(theme.to_owned());
            }
        }
    }
    None
}

/// Detects active icon theme names from explicit Omarchy and XDG config directories.
#[must_use]
pub fn detect_active_icon_themes_from(
    config_home: Option<&Path>,
    omarchy_current: Option<&Path>,
) -> Vec<String> {
    let mut themes = Vec::new();
    if let Some(omarchy_dir) = omarchy_current
        && let Ok(raw) = std::fs::read_to_string(omarchy_dir.join("theme/icons.theme"))
        && let Some(first) = raw.lines().map(str::trim).find(|l| !l.is_empty())
    {
        push_unique_theme(&mut themes, first);
    }
    if let Some(cfg_dir) = config_home {
        for rel in ["gtk-3.0/settings.ini", "gtk-4.0/settings.ini"] {
            if let Ok(raw) = std::fs::read_to_string(cfg_dir.join(rel))
                && let Some(theme) = parse_gtk_icon_theme(&raw)
            {
                push_unique_theme(&mut themes, &theme);
            }
        }
    }
    themes
}

/// Detects active icon themes from the live Omarchy theme and GTK 3/4 `settings.ini`.
#[must_use]
pub fn detect_active_icon_themes() -> Vec<String> {
    let config_home = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|h| PathBuf::from(h).join(".config"))
        });
    let omarchy_current = crate::theme::omarchy_current_dir();
    detect_active_icon_themes_from(config_home.as_deref(), Some(&omarchy_current))
}

fn parse_index_theme_inherits(contents: &str) -> Vec<String> {
    let mut in_icon_theme = false;
    for line in contents.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_icon_theme = trimmed.eq_ignore_ascii_case("[Icon Theme]");
            continue;
        }
        if in_icon_theme
            && let Some((key, value)) = trimmed.split_once('=')
            && key.trim().eq_ignore_ascii_case("Inherits")
        {
            return value
                .split(',')
                .map(|part| part.trim().to_owned())
                .filter(|part| is_safe_theme_name(part))
                .collect();
        }
    }
    Vec::new()
}

fn expand_theme_search_order(active_themes: &[String], roots: &[PathBuf]) -> Vec<String> {
    const FALLBACK_THEMES: &[&str] = &[
        "hicolor",
        "Adwaita",
        "Papirus-Dark",
        "Papirus",
        "Yaru",
        "breeze-dark",
        "breeze",
    ];
    const MAX_THEMES: usize = 24;

    let mut ordered = Vec::new();
    let mut queue = std::collections::VecDeque::new();
    for theme in active_themes {
        let trimmed = theme.trim();
        if is_safe_theme_name(trimmed) && !ordered.iter().any(|t: &String| t == trimmed) {
            ordered.push(trimmed.to_owned());
            queue.push_back(trimmed.to_owned());
        }
    }

    while let Some(theme) = queue.pop_front() {
        if ordered.len() >= MAX_THEMES {
            break;
        }
        for root in roots {
            let index_path = root.join(&theme).join("index.theme");
            if let Ok(contents) = std::fs::read_to_string(&index_path) {
                for parent in parse_index_theme_inherits(&contents) {
                    if ordered.len() >= MAX_THEMES {
                        break;
                    }
                    if is_safe_theme_name(&parent)
                        && !ordered.iter().any(|existing| existing == &parent)
                    {
                        ordered.push(parent.clone());
                        queue.push_back(parent);
                    }
                }
                break;
            }
        }
    }

    for &fallback in FALLBACK_THEMES {
        push_unique_theme(&mut ordered, fallback);
    }
    ordered
}

fn percent_decode_path(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && bytes[i + 1].is_ascii_hexdigit()
            && bytes[i + 2].is_ascii_hexdigit()
            && let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(decoded) = u8::from_str_radix(hex_str, 16)
        {
            out.push(decoded);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| raw.to_owned())
}

fn has_file_uri_prefix(raw: &str) -> bool {
    raw.as_bytes()
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"file://"))
}

fn parse_icon_file_uri(raw: &str) -> Option<PathBuf> {
    if !has_file_uri_prefix(raw) {
        return None;
    }
    let rest = &raw[7..];
    let path_part = if let Some(after_host) = rest.strip_prefix("localhost/") {
        format!("/{after_host}")
    } else if rest.starts_with('/') {
        rest.to_owned()
    } else {
        return None;
    };
    let decoded = percent_decode_path(&path_part);
    if decoded.contains('\0') {
        return None;
    }
    Some(PathBuf::from(decoded))
}

const ICON_EXTENSIONS: &[&str] = &["svg", "png", "xpm"];

const THEME_SUBDIRS: &[&str] = &[
    "scalable/status",
    "scalable/apps",
    "scalable/panel",
    "scalable/actions",
    "scalable/devices",
    "scalable",
    "48x48/status",
    "48x48/apps",
    "48x48/panel",
    "48x48",
    "32x32/status",
    "32x32/apps",
    "32x32/panel",
    "32x32",
    "64x64/status",
    "64x64/apps",
    "64x64",
    "24x24/status",
    "24x24/apps",
    "24x24/panel",
    "24x24",
    "22x22/status",
    "22x22/apps",
    "22x22/panel",
    "22x22",
    "128x128/apps",
    "128x128/status",
    "128x128",
    "256x256/apps",
    "256x256",
    "16x16/status",
    "16x16/apps",
    "16x16/panel",
    "16x16",
    // Category-first layouts used by themes such as Papirus, Breeze, and Colloid.
    "status/scalable",
    "apps/scalable",
    "panel/scalable",
    "status/48",
    "apps/48",
    "status/32",
    "apps/32",
    "status/24",
    "apps/24",
    "panel/24",
    "status/22",
    "apps/22",
    "panel/22",
    "status/16",
    "apps/16",
    "panel/16",
    "symbolic/status",
    "symbolic/apps",
    "status",
    "apps",
    "panel",
];

fn has_known_icon_extension(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".svg")
        || lower.ends_with(".png")
        || lower.ends_with(".xpm")
        || lower.ends_with(".ico")
}

fn find_icon_in_dir(dir: &Path, name: &str) -> Option<PathBuf> {
    if !is_safe_relative_icon_name(name) {
        return None;
    }
    if has_known_icon_extension(name) {
        let exact = dir.join(name);
        if exact.is_file() {
            return Some(exact);
        }
        let rel = Path::new(name);
        for ext in ICON_EXTENSIONS {
            let candidate = dir.join(rel.with_extension(ext));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        return None;
    }

    for ext in ICON_EXTENSIONS {
        let candidate = dir.join(format!("{name}.{ext}"));
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    let exact = dir.join(name);
    if exact.is_file() {
        return Some(exact);
    }
    None
}

fn find_icon_in_theme_root(theme_root: &Path, name: &str) -> Option<PathBuf> {
    if !theme_root.is_dir() {
        return None;
    }
    for sub in THEME_SUBDIRS {
        let sub_dir = theme_root.join(sub);
        if sub_dir.is_dir()
            && let Some(found) = find_icon_in_dir(&sub_dir, name)
        {
            return Some(found);
        }
    }
    find_icon_in_dir(theme_root, name)
}

fn resolve_direct_icon_path(path: &Path) -> Option<PathBuf> {
    if path.is_file() {
        return Some(path.to_path_buf());
    }
    if path.extension().is_none()
        && let Some(raw) = path.to_str()
    {
        for ext in ICON_EXTENSIONS {
            let candidate = PathBuf::from(format!("{raw}.{ext}"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Resolves an SNI `icon_name` against `icon_theme_path`, explicit `active_themes`, and XDG icon
/// search roots.
#[must_use]
pub fn resolve_xdg_icon_with_themes(
    icon_name: &str,
    icon_theme_path: Option<&str>,
    extra_roots: &[PathBuf],
    active_themes: &[String],
) -> Option<PathBuf> {
    let trimmed = icon_name.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return None;
    }

    if has_file_uri_prefix(trimmed) {
        let uri_path = parse_icon_file_uri(trimmed)?;
        return resolve_direct_icon_path(&uri_path);
    }
    let direct = Path::new(trimmed);
    if direct.is_absolute() {
        return resolve_direct_icon_path(direct);
    }
    if !is_safe_relative_icon_name(trimmed) {
        return None;
    }

    let mut all_roots = Vec::new();
    let app_theme_root = icon_theme_path
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    if let Some(ref p) = app_theme_root {
        all_roots.push(p.clone());
    }
    all_roots.extend(extra_roots.iter().cloned());

    let themes = expand_theme_search_order(active_themes, &all_roots);

    // 1. App-supplied IconThemePath always takes highest priority (flat files, direct size
    //    subdirs like `48x48/` or `scalable/`, and nested theme dirs like `hicolor/`).
    if let Some(ref theme_root) = app_theme_root
        && theme_root.is_dir()
    {
        if let Some(found) = find_icon_in_dir(theme_root, trimmed) {
            return Some(found);
        }
        if let Some(found) = find_icon_in_theme_root(theme_root, trimmed) {
            return Some(found);
        }
        for theme in &themes {
            let nested = theme_root.join(theme);
            if let Some(found) = find_icon_in_theme_root(&nested, trimmed) {
                return Some(found);
            }
        }
    }

    // 2. Active Omarchy / GTK icon themes (plus inherited & fallback themes) across XDG roots.
    for theme in &themes {
        for root in extra_roots {
            if !root.is_dir() {
                continue;
            }
            let theme_dir = root.join(theme);
            if let Some(found) = find_icon_in_theme_root(&theme_dir, trimmed) {
                return Some(found);
            }
        }
    }

    // 3. Direct theme roots (e.g. `/usr/share/icons/hicolor`) and flat directories
    //    (e.g. `/usr/share/pixmaps`).
    for root in extra_roots {
        if !root.is_dir() {
            continue;
        }
        if let Some(found) = find_icon_in_theme_root(root, trimmed) {
            return Some(found);
        }
    }

    None
}

/// Resolves an SNI `icon_name` against `icon_theme_path`, active GTK/Omarchy icon themes, and
/// standard XDG icon search roots.
#[must_use]
pub fn resolve_xdg_icon(
    icon_name: &str,
    icon_theme_path: Option<&str>,
    extra_roots: &[PathBuf],
) -> Option<PathBuf> {
    let active_themes = detect_active_icon_themes();
    resolve_xdg_icon_with_themes(icon_name, icon_theme_path, extra_roots, &active_themes)
}

/// Inputs extracted from `org.kde.StatusNotifierItem` properties for icon resolution.
#[derive(Clone, Copy, Debug, Default)]
pub struct SniIconInput<'a> {
    pub status: TrayStatus,
    pub icon_name: Option<&'a str>,
    pub attention_icon_name: Option<&'a str>,
    pub icon_theme_path: Option<&'a str>,
    pub icon_pixmaps: Option<&'a [(i32, i32, Vec<u8>)]>,
    pub attention_icon_pixmaps: Option<&'a [(i32, i32, Vec<u8>)]>,
}

/// Resolved icon metadata produced from SNI icon names and/or ARGB32 pixmap fallbacks.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResolvedTrayIcon {
    pub icon_path: Option<String>,
    pub is_symbolic: bool,
    pub pixmap: Option<TrayPixmapMeta>,
}

/// Resolves the effective on-disk `icon_path` for an SNI item, honoring `NeedsAttention` icons
/// and falling back to caching `AttentionIconPixmap` / `IconPixmap` as an atomic PNG under
/// `cache_dir`.
#[must_use]
pub fn resolve_sni_icon(
    input: &SniIconInput<'_>,
    icon_dirs: &[PathBuf],
    active_themes: &[String],
    cache_dir: &Path,
) -> ResolvedTrayIcon {
    let mut icon_path: Option<String> = None;
    let mut is_symbolic = false;
    let mut best_pixmap_meta: Option<TrayPixmapMeta> = None;

    let try_pixmap =
        |pixmaps: Option<&[(i32, i32, Vec<u8>)]>| -> (Option<String>, Option<TrayPixmapMeta>) {
            let Some(list) = pixmaps else {
                return (None, None);
            };
            let Some(best) = select_best_pixmap_entry(list) else {
                return (None, None);
            };
            let meta = TrayPixmapMeta {
                width: best.0,
                height: best.1,
                byte_len: best.2.len(),
                has_pixels: has_complete_pixels(best.0, best.1, best.2.len()),
            };
            let cached_path = if meta.has_pixels {
                match cache_pixmap_png(cache_dir, best.0, best.1, &best.2) {
                    Ok(path) => Some(path.to_string_lossy().into_owned()),
                    Err(err) => {
                        tracing::debug!(error = %err, "failed to cache SNI pixmap PNG");
                        None
                    }
                }
            } else {
                None
            };
            (cached_path, Some(meta))
        };

    if input.status == TrayStatus::NeedsAttention {
        if let Some(att_name) = input.attention_icon_name.filter(|s| !s.trim().is_empty())
            && let Some(resolved) = resolve_xdg_icon_with_themes(
                att_name,
                input.icon_theme_path,
                icon_dirs,
                active_themes,
            )
        {
            let path_str = resolved.to_string_lossy().into_owned();
            is_symbolic = is_symbolic_icon(att_name) || is_symbolic_icon(&path_str);
            icon_path = Some(path_str);
        }
        if icon_path.is_none() {
            let (cached, meta) = try_pixmap(input.attention_icon_pixmaps);
            if cached.is_some() || best_pixmap_meta.is_none() {
                best_pixmap_meta = meta;
            }
            if let Some(path_str) = cached {
                icon_path = Some(path_str);
                is_symbolic = false;
            }
        }
    }

    if icon_path.is_none()
        && let Some(name) = input.icon_name.filter(|s| !s.trim().is_empty())
        && let Some(resolved) =
            resolve_xdg_icon_with_themes(name, input.icon_theme_path, icon_dirs, active_themes)
    {
        let path_str = resolved.to_string_lossy().into_owned();
        is_symbolic = is_symbolic_icon(name) || is_symbolic_icon(&path_str);
        icon_path = Some(path_str);
    }

    if icon_path.is_none() {
        let (cached, meta) = try_pixmap(input.icon_pixmaps);
        if cached.is_some() || best_pixmap_meta.is_none() {
            best_pixmap_meta = meta;
        }
        if let Some(path_str) = cached {
            icon_path = Some(path_str);
            is_symbolic = false;
        }
    } else if best_pixmap_meta.as_ref().is_none_or(|m| !m.has_pixels)
        && let Some(meta) = input.icon_pixmaps.and_then(select_best_pixmap)
    {
        best_pixmap_meta = Some(meta);
    }

    if icon_path.is_none() {
        let fallback_name = if input.status == TrayStatus::NeedsAttention {
            input
                .attention_icon_name
                .filter(|s| !s.trim().is_empty())
                .or_else(|| input.icon_name.filter(|s| !s.trim().is_empty()))
        } else {
            input.icon_name.filter(|s| !s.trim().is_empty())
        };
        is_symbolic = fallback_name.is_some_and(is_symbolic_icon);
    }

    ResolvedTrayIcon {
        icon_path,
        is_symbolic,
        pixmap: best_pixmap_meta,
    }
}

/// Raw `com.canonical.dbusmenu` layout node `(id, properties, children)`.
pub type RawDbusMenuNode = (i32, HashMap<String, OwnedValue>, Vec<OwnedValue>);

/// Parses a `com.canonical.dbusmenu` recursive layout tuple into [`TrayMenuItem`].
#[must_use]
pub fn parse_dbusmenu_node(raw: &RawDbusMenuNode) -> TrayMenuItem {
    let (id, props, raw_children) = raw;
    let label = prop_string(props, "label").unwrap_or_default();
    let enabled = prop_bool(props, "enabled").unwrap_or(true);
    let visible = prop_bool(props, "visible").unwrap_or(true);
    let icon_name = prop_string(props, "icon-name").filter(|s| !s.is_empty());
    let toggle_type = prop_string(props, "toggle-type").filter(|s| !s.is_empty());
    let toggle_state = prop_i32(props, "toggle-state");
    let is_separator = prop_string(props, "type")
        .as_deref()
        .is_some_and(|t| t.eq_ignore_ascii_case("separator"));

    let mut children = Vec::with_capacity(raw_children.len());
    for child_val in raw_children {
        if let Ok(child_node) = RawDbusMenuNode::try_from(child_val.clone()) {
            children.push(parse_dbusmenu_node(&child_node));
        }
    }

    TrayMenuItem {
        id: *id,
        label,
        enabled,
        visible,
        icon_name,
        toggle_type,
        toggle_state,
        is_separator,
        children,
    }
}

fn prop_string(props: &HashMap<String, OwnedValue>, key: &str) -> Option<String> {
    let val = props.get(key)?;
    String::try_from(val.clone()).ok()
}

fn prop_bool(props: &HashMap<String, OwnedValue>, key: &str) -> Option<bool> {
    let val = props.get(key)?;
    bool::try_from(val).ok()
}

fn prop_i32(props: &HashMap<String, OwnedValue>, key: &str) -> Option<i32> {
    let val = props.get(key)?;
    i32::try_from(val).ok()
}

fn parse_pixmaps_value(val: &OwnedValue) -> Option<Vec<(i32, i32, Vec<u8>)>> {
    if let Ok(list) = Vec::<(i32, i32, Vec<u8>)>::try_from(val.clone()) {
        return Some(list);
    }
    let mut inner: &Value<'_> = val;
    while let Value::Value(v) = inner {
        inner = v;
    }
    let Value::Array(arr) = inner else {
        return None;
    };
    let mut out = Vec::with_capacity(arr.len());
    for elem in arr.iter() {
        let mut elem_inner = elem;
        while let Value::Value(v) = elem_inner {
            elem_inner = v;
        }
        let Value::Structure(s) = elem_inner else {
            continue;
        };
        let fields = s.fields();
        if fields.len() != 3 {
            continue;
        }
        let Ok(w) = i32::try_from(&fields[0]) else {
            continue;
        };
        let Ok(h) = i32::try_from(&fields[1]) else {
            continue;
        };
        let Value::Array(bytes_arr) = &fields[2] else {
            continue;
        };
        let mut bytes = Vec::with_capacity(bytes_arr.len());
        for b in bytes_arr.iter() {
            if let Ok(byte) = u8::try_from(b) {
                bytes.push(byte);
            }
        }
        out.push((w, h, bytes));
    }
    Some(out)
}

fn prop_pixmaps(
    props: &HashMap<String, OwnedValue>,
    key: &str,
) -> Option<Vec<(i32, i32, Vec<u8>)>> {
    let val = props.get(key)?;
    parse_pixmaps_value(val)
}

/// Shared state for our in-process `org.kde.StatusNotifierWatcher` D-Bus object.
#[derive(Default)]
struct WatcherRegistry {
    /// Registered SNI keys (`<bus_name><object_path>`).
    items: BTreeMap<String, (String, String)>,
    /// Registered `StatusNotifierHost` bus names.
    hosts: Vec<String>,
}

struct StatusNotifierWatcherObj {
    registry: Arc<RwLock<WatcherRegistry>>,
    changed_tx: tokio::sync::mpsc::UnboundedSender<()>,
}

#[zbus::interface(name = "org.kde.StatusNotifierWatcher")]
impl StatusNotifierWatcherObj {
    async fn register_status_notifier_item(
        &self,
        service: &str,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        let sender = header.sender().map(|s| s.as_str());
        let Some((bus_name, object_path)) = parse_sni_service_key(service, sender) else {
            return Err(zbus::fdo::Error::InvalidArgs(format!(
                "invalid StatusNotifierItem service identifier: {service}"
            )));
        };
        let key = format_sni_service_key(&bus_name, &object_path);
        let inserted = {
            let mut guard = self
                .registry
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .items
                .insert(key.clone(), (bus_name, object_path))
                .is_none()
        };
        if inserted {
            let _ = Self::status_notifier_item_registered(&emitter, &key).await;
        }
        // Always trigger a refresh even on re-registration so updated icons/properties are picked up.
        let _ = self.changed_tx.send(());
        Ok(())
    }

    async fn register_status_notifier_host(
        &self,
        service: &str,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        let trimmed = service.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        let added = {
            let mut guard = self
                .registry
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !guard.hosts.iter().any(|h| h == trimmed) {
                guard.hosts.push(trimmed.to_owned());
                true
            } else {
                false
            }
        };
        if added {
            let _ = Self::status_notifier_host_registered(&emitter).await;
        }
        Ok(())
    }

    #[zbus(property)]
    async fn registered_status_notifier_items(&self) -> Vec<String> {
        self.registry
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .items
            .keys()
            .cloned()
            .collect()
    }

    #[zbus(property)]
    async fn is_status_notifier_host_registered(&self) -> bool {
        true
    }

    #[zbus(property)]
    async fn protocol_version(&self) -> i32 {
        0
    }

    #[zbus(signal)]
    async fn status_notifier_item_registered(
        emitter: &SignalEmitter<'_>,
        service: &str,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn status_notifier_item_unregistered(
        emitter: &SignalEmitter<'_>,
        service: &str,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn status_notifier_host_registered(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}

struct TrayServiceInner {
    snapshot: RwLock<TraySnapshot>,
    connection: AsyncMutex<Option<Connection>>,
    icon_dirs: Vec<PathBuf>,
    icon_cache_dir: PathBuf,
}

/// Reactive System Tray service managing `StatusNotifierWatcher`, SNI items, and DBusMenu trees.
#[derive(Clone)]
pub struct TrayService {
    inner: Arc<TrayServiceInner>,
}

impl TrayService {
    /// Creates a new offline/initial [`TrayService`] without touching D-Bus.
    #[must_use]
    pub fn offline() -> Self {
        Self {
            inner: Arc::new(TrayServiceInner {
                snapshot: RwLock::new(TraySnapshot::default()),
                connection: AsyncMutex::new(None),
                icon_dirs: default_xdg_icon_dirs(),
                icon_cache_dir: default_tray_icon_cache_dir(),
            }),
        }
    }

    /// Returns a cloned snapshot of the current tray state.
    #[must_use]
    pub fn snapshot(&self) -> TraySnapshot {
        self.inner
            .snapshot
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Replaces the in-memory snapshot (useful for deterministic headless tests or mock injection).
    pub fn set_snapshot(&self, snapshot: TraySnapshot) {
        *self
            .inner
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = snapshot;
    }

    /// Starts the async session D-Bus watcher (`org.kde.StatusNotifierWatcher` host or client
    /// fallback) on `rt`. Never blocks the caller.
    pub fn start(
        &self,
        rt: &tokio::runtime::Handle,
        running: Arc<AtomicBool>,
        on_change: impl Fn(TraySnapshot) + Send + Sync + 'static,
    ) -> tokio::task::JoinHandle<()> {
        let service = self.clone();
        let on_change = Arc::new(on_change);
        rt.spawn(async move {
            let conn = match Connection::session().await {
                Ok(c) => c,
                Err(err) => {
                    tracing::debug!(error = %err, "session D-Bus unavailable; tray service offline");
                    return;
                }
            };
            *service.inner.connection.lock().await = Some(conn.clone());

            let registry = Arc::new(RwLock::new(WatcherRegistry::default()));
            let (changed_tx, mut changed_rx) = tokio::sync::mpsc::unbounded_channel();

            // Attempt to host org.kde.StatusNotifierWatcher; if another watcher already owns the
            // well-known name, fall back to acting as a StatusNotifierHost client.
            let watcher_hosted = match conn
                .object_server()
                .at(
                    SNW_OBJECT_PATH,
                    StatusNotifierWatcherObj {
                        registry: Arc::clone(&registry),
                        changed_tx: changed_tx.clone(),
                    },
                )
                .await
            {
                Ok(_) => match conn.request_name(SNW_BUS_NAME).await {
                    Ok(_) => true,
                    Err(err) => {
                        tracing::debug!(
                            error = %err,
                            "another StatusNotifierWatcher already owns the name; using client mode"
                        );
                        false
                    }
                },
                Err(err) => {
                    tracing::warn!(error = %err, "failed to export StatusNotifierWatcher object");
                    false
                }
            };

            if !watcher_hosted
                && let Ok(snw_proxy) =
                    Proxy::new(&conn, SNW_BUS_NAME, SNW_OBJECT_PATH, SNW_BUS_NAME).await
            {
                let host_name = format!("org.kde.StatusNotifierHost-runeshell-{}", std::process::id());
                let _ = snw_proxy
                    .call_method("RegisterStatusNotifierHost", &(host_name.as_str(),))
                    .await;
                if let Ok(existing) = snw_proxy
                    .get_property::<Vec<String>>("RegisteredStatusNotifierItems")
                    .await
                {
                    let mut guard = registry
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    for raw in existing {
                        if let Some((bus, path)) = parse_sni_service_key(&raw, None) {
                            let key = format_sni_service_key(&bus, &path);
                            guard.items.insert(key, (bus, path));
                        }
                    }
                }
            }

            // Initial refresh so subscribers know tray service is live.
            service
                .refresh_from_registry(&conn, &registry, watcher_hosted, &on_change)
                .await;

            // Subscribe to NameOwnerChanged for automatic cleanup when tray apps exit.
            let dbus_proxy = DBusProxy::new(&conn).await.ok();
            let mut owner_stream = match &dbus_proxy {
                Some(p) => p.receive_name_owner_changed().await.ok(),
                None => None,
            };

            // Subscribe to org.kde.StatusNotifierItem live update signals (NewIcon, NewStatus, etc.).
            let mut sni_signal_stream = match MatchRule::builder()
                .msg_type(zbus::message::Type::Signal)
                .interface(SNI_INTERFACE)
            {
                Ok(builder) => MessageStream::for_match_rule(builder.build(), &conn, Some(64))
                    .await
                    .ok(),
                Err(_) => None,
            };

            // If in client mode, also subscribe to watcher ItemRegistered/Unregistered signals.
            let snw_proxy = if !watcher_hosted {
                Proxy::new(&conn, SNW_BUS_NAME, SNW_OBJECT_PATH, SNW_BUS_NAME)
                    .await
                    .ok()
            } else {
                None
            };
            let mut reg_stream = match &snw_proxy {
                Some(p) => p.receive_signal("StatusNotifierItemRegistered").await.ok(),
                None => None,
            };
            let mut unreg_stream = match &snw_proxy {
                Some(p) => p
                    .receive_signal("StatusNotifierItemUnregistered")
                    .await
                    .ok(),
                None => None,
            };

            let mut changed_rx_open = true;

            while running.load(Ordering::Acquire) {
                let any_bus_stream = owner_stream.is_some()
                    || sni_signal_stream.is_some()
                    || reg_stream.is_some()
                    || unreg_stream.is_some();
                if !any_bus_stream && !changed_rx_open {
                    tracing::debug!("all tray D-Bus streams closed; exiting tray watcher");
                    break;
                }

                tokio::select! {
                    recv_opt = async {
                        if changed_rx_open {
                            changed_rx.recv().await
                        } else {
                            std::future::pending().await
                        }
                    } => {
                        match recv_opt {
                            Some(()) => {
                                service
                                    .refresh_from_registry(&conn, &registry, watcher_hosted, &on_change)
                                    .await;
                            }
                            None => {
                                changed_rx_open = false;
                            }
                        }
                    }
                    sig_opt = async {
                        match owner_stream.as_mut() {
                            Some(s) => s.next().await,
                            None => std::future::pending().await,
                        }
                    } => {
                        match sig_opt {
                            Some(sig) => {
                                if let Ok(args) = sig.args() {
                                    let gone = args.new_owner().as_ref().is_none_or(|o| o.is_empty());
                                    if gone {
                                        let dead_name = args.name().as_str();
                                        let removed_keys = remove_items_for_bus(&registry, dead_name);
                                        if !removed_keys.is_empty() {
                                            if watcher_hosted
                                                && let Ok(iface_ref) = conn
                                                    .object_server()
                                                    .interface::<_, StatusNotifierWatcherObj>(SNW_OBJECT_PATH)
                                                    .await
                                            {
                                                let emitter = iface_ref.signal_emitter();
                                                for key in &removed_keys {
                                                    let _ = StatusNotifierWatcherObj::status_notifier_item_unregistered(
                                                        emitter,
                                                        key,
                                                    )
                                                    .await;
                                                }
                                            }
                                            service
                                                .refresh_from_registry(&conn, &registry, watcher_hosted, &on_change)
                                                .await;
                                        }
                                    }
                                }
                            }
                            None => {
                                tracing::debug!("tray NameOwnerChanged stream closed");
                                owner_stream = None;
                            }
                        }
                    }
                    sni_opt = async {
                        match sni_signal_stream.as_mut() {
                            Some(s) => s.next().await,
                            None => std::future::pending().await,
                        }
                    } => {
                        match sni_opt {
                            Some(Ok(msg)) => {
                                let is_sni_change = msg.header().member().is_some_and(|m| {
                                    matches!(
                                        m.as_str(),
                                        "NewIcon"
                                            | "NewIconThemePath"
                                            | "NewOverlayIcon"
                                            | "NewAttentionIcon"
                                            | "NewStatus"
                                            | "NewTitle"
                                            | "NewToolTip"
                                    )
                                });
                                if is_sni_change {
                                    service
                                        .refresh_from_registry(&conn, &registry, watcher_hosted, &on_change)
                                        .await;
                                }
                            }
                            Some(Err(err)) => {
                                tracing::debug!(error = %err, "tray SNI signal stream error");
                            }
                            None => {
                                tracing::debug!("tray SNI signal stream closed");
                                sni_signal_stream = None;
                            }
                        }
                    }
                    reg_opt = async {
                        match reg_stream.as_mut() {
                            Some(s) => s.next().await,
                            None => std::future::pending().await,
                        }
                    } => {
                        match reg_opt {
                            Some(msg) => {
                                if let Ok(raw) = msg.body().deserialize::<String>()
                                    && let Some((bus, path)) = parse_sni_service_key(&raw, None)
                                {
                                    let key = format_sni_service_key(&bus, &path);
                                    registry
                                        .write()
                                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                                        .items
                                        .insert(key, (bus, path));
                                    service
                                        .refresh_from_registry(&conn, &registry, watcher_hosted, &on_change)
                                        .await;
                                }
                            }
                            None => {
                                tracing::debug!("tray ItemRegistered stream closed");
                                reg_stream = None;
                            }
                        }
                    }
                    unreg_opt = async {
                        match unreg_stream.as_mut() {
                            Some(s) => s.next().await,
                            None => std::future::pending().await,
                        }
                    } => {
                        match unreg_opt {
                            Some(msg) => {
                                if let Ok(raw) = msg.body().deserialize::<String>() {
                                    {
                                        let mut guard = registry
                                            .write()
                                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                                        guard.items.remove(&raw);
                                        if let Some((bus, path)) = parse_sni_service_key(&raw, None) {
                                            guard.items.remove(&format_sni_service_key(&bus, &path));
                                        }
                                    }
                                    service
                                        .refresh_from_registry(&conn, &registry, watcher_hosted, &on_change)
                                        .await;
                                }
                            }
                            None => {
                                tracing::debug!("tray ItemUnregistered stream closed");
                                unreg_stream = None;
                            }
                        }
                    }
                }
            }
            *service.inner.connection.lock().await = None;
        })
    }

    async fn refresh_from_registry(
        &self,
        conn: &Connection,
        registry: &Arc<RwLock<WatcherRegistry>>,
        watcher_hosted: bool,
        on_change: &Arc<impl Fn(TraySnapshot) + Send + Sync + 'static>,
    ) {
        let entries: Vec<(String, String, String)> = registry
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .items
            .iter()
            .map(|(k, (b, p))| (k.clone(), b.clone(), p.clone()))
            .collect();

        let mut items = Vec::with_capacity(entries.len());
        for (service_key, bus_name, object_path) in entries {
            if let Some(item) = self
                .fetch_sni_item(conn, &service_key, &bus_name, &object_path)
                .await
            {
                items.push(item);
            }
        }
        items.sort_by(|a, b| {
            a.id.cmp(&b.id)
                .then_with(|| a.service_key.cmp(&b.service_key))
        });

        let next = TraySnapshot {
            available: true,
            watcher_hosted,
            items,
        };
        let changed = {
            let mut guard = self
                .inner
                .snapshot
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if *guard != next {
                *guard = next.clone();
                true
            } else {
                false
            }
        };
        if changed {
            on_change(next);
        }
    }

    async fn fetch_sni_item(
        &self,
        conn: &Connection,
        service_key: &str,
        bus_name: &str,
        object_path: &str,
    ) -> Option<TrayItem> {
        let props_proxy = PropertiesProxy::builder(conn)
            .destination(bus_name.to_owned())
            .ok()?
            .path(object_path.to_owned())
            .ok()?
            .build()
            .await
            .ok()?;

        let iface = zbus::names::InterfaceName::try_from(SNI_INTERFACE).ok()?;
        let all = match props_proxy.get_all(iface.clone()).await {
            Ok(map) => map,
            Err(err) => {
                tracing::debug!(
                    service_key,
                    error = %err,
                    "Properties.GetAll failed for SNI item; falling back to individual Get calls"
                );
                let mut map = HashMap::new();
                for prop in [
                    "Id",
                    "Title",
                    "Status",
                    "IconName",
                    "AttentionIconName",
                    "IconThemePath",
                    "IconPixmap",
                    "AttentionIconPixmap",
                    "ToolTip",
                    "ItemIsMenu",
                    "Menu",
                ] {
                    if let Ok(val) = props_proxy.get(iface.clone(), prop).await {
                        map.insert(prop.to_owned(), val);
                    }
                }
                if map.is_empty() {
                    return None;
                }
                map
            }
        };

        let id = prop_string(&all, "Id").unwrap_or_else(|| service_key.to_owned());
        let title = prop_string(&all, "Title").unwrap_or_else(|| id.clone());
        let status = prop_string(&all, "Status")
            .map(|s| TrayStatus::parse(&s))
            .unwrap_or(TrayStatus::Active);
        let icon_name = prop_string(&all, "IconName").filter(|s| !s.is_empty());
        let attention_icon_name = prop_string(&all, "AttentionIconName").filter(|s| !s.is_empty());
        let icon_theme_path = prop_string(&all, "IconThemePath").filter(|s| !s.is_empty());

        let mut icon_pixmaps = prop_pixmaps(&all, "IconPixmap");
        let mut attention_icon_pixmaps = if status == TrayStatus::NeedsAttention {
            prop_pixmaps(&all, "AttentionIconPixmap")
        } else {
            None
        };

        let active_themes = detect_active_icon_themes();
        let mut resolved = resolve_sni_icon(
            &SniIconInput {
                status,
                icon_name: icon_name.as_deref(),
                attention_icon_name: attention_icon_name.as_deref(),
                icon_theme_path: icon_theme_path.as_deref(),
                icon_pixmaps: icon_pixmaps.as_deref(),
                attention_icon_pixmaps: attention_icon_pixmaps.as_deref(),
            },
            &self.inner.icon_dirs,
            &active_themes,
            &self.inner.icon_cache_dir,
        );

        // Some Electron/Qt/AppIndicator items omit pixmap byte arrays from `GetAll`; fetch them
        // explicitly on demand when no on-disk icon could be resolved yet.
        if resolved.icon_path.is_none() {
            let mut fetched_new_pixmap = false;
            if status == TrayStatus::NeedsAttention
                && attention_icon_pixmaps.as_ref().is_none_or(Vec::is_empty)
                && let Ok(val) = props_proxy.get(iface.clone(), "AttentionIconPixmap").await
                && let Some(list) = parse_pixmaps_value(&val)
                && !list.is_empty()
            {
                attention_icon_pixmaps = Some(list);
                fetched_new_pixmap = true;
            }
            if icon_pixmaps.as_ref().is_none_or(Vec::is_empty)
                && let Ok(val) = props_proxy.get(iface.clone(), "IconPixmap").await
                && let Some(list) = parse_pixmaps_value(&val)
                && !list.is_empty()
            {
                icon_pixmaps = Some(list);
                fetched_new_pixmap = true;
            }
            if fetched_new_pixmap {
                resolved = resolve_sni_icon(
                    &SniIconInput {
                        status,
                        icon_name: icon_name.as_deref(),
                        attention_icon_name: attention_icon_name.as_deref(),
                        icon_theme_path: icon_theme_path.as_deref(),
                        icon_pixmaps: icon_pixmaps.as_deref(),
                        attention_icon_pixmaps: attention_icon_pixmaps.as_deref(),
                    },
                    &self.inner.icon_dirs,
                    &active_themes,
                    &self.inner.icon_cache_dir,
                );
            }
        }

        let ResolvedTrayIcon {
            icon_path,
            is_symbolic,
            pixmap,
        } = resolved;

        let (tooltip_title, tooltip_description) = all
            .get("ToolTip")
            .and_then(|v| {
                <(String, Vec<(i32, i32, Vec<u8>)>, String, String)>::try_from(v.clone()).ok()
            })
            .map_or((None, None), |(_, _, t, d)| {
                (
                    (!t.trim().is_empty()).then_some(t),
                    (!d.trim().is_empty()).then_some(d),
                )
            });

        let item_is_menu = prop_bool(&all, "ItemIsMenu").unwrap_or(false);
        let menu_path = all
            .get("Menu")
            .and_then(|v| OwnedObjectPath::try_from(v.clone()).ok())
            .map(|p| p.to_string())
            .filter(|p| !p.is_empty() && p != "/");

        Some(TrayItem {
            service_key: service_key.to_owned(),
            bus_name: bus_name.to_owned(),
            object_path: object_path.to_owned(),
            id,
            title,
            status,
            icon_name,
            icon_theme_path,
            icon_path,
            is_symbolic,
            pixmap,
            tooltip_title,
            tooltip_description,
            item_is_menu,
            menu_path,
        })
    }

    fn find_item(&self, id_or_key: &str) -> Result<TrayItem, ServiceError> {
        let snap = self.snapshot();
        snap.items
            .into_iter()
            .find(|item| item.service_key == id_or_key || item.id == id_or_key)
            .ok_or_else(|| ServiceError::Dbus(format!("tray item not found: {id_or_key}")))
    }

    async fn connection(&self) -> Result<Connection, ServiceError> {
        self.inner
            .connection
            .lock()
            .await
            .clone()
            .ok_or_else(|| ServiceError::Dbus("tray D-Bus session is not connected".to_owned()))
    }

    /// Invokes `org.kde.StatusNotifierItem.Activate(x, y)`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if the item or D-Bus session is unavailable.
    pub async fn activate(&self, id: &str, x: i32, y: i32) -> Result<(), ServiceError> {
        let item = self.find_item(id)?;
        let conn = self.connection().await?;
        let proxy = Proxy::new(&conn, item.bus_name, item.object_path, SNI_INTERFACE)
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        proxy
            .call_method("Activate", &(x, y))
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        Ok(())
    }

    /// Invokes `org.kde.StatusNotifierItem.SecondaryActivate(x, y)`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if the item or D-Bus session is unavailable.
    pub async fn secondary_activate(&self, id: &str, x: i32, y: i32) -> Result<(), ServiceError> {
        let item = self.find_item(id)?;
        let conn = self.connection().await?;
        let proxy = Proxy::new(&conn, item.bus_name, item.object_path, SNI_INTERFACE)
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        proxy
            .call_method("SecondaryActivate", &(x, y))
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        Ok(())
    }

    /// Invokes `org.kde.StatusNotifierItem.Scroll(delta, orientation)`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if the item or D-Bus session is unavailable.
    pub async fn scroll(
        &self,
        id: &str,
        delta: i32,
        orientation: &str,
    ) -> Result<(), ServiceError> {
        let item = self.find_item(id)?;
        let conn = self.connection().await?;
        let proxy = Proxy::new(&conn, item.bus_name, item.object_path, SNI_INTERFACE)
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        let orient = if orientation.eq_ignore_ascii_case("horizontal") {
            "horizontal"
        } else {
            "vertical"
        };
        proxy
            .call_method("Scroll", &(delta, orient))
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        Ok(())
    }

    /// Invokes `org.kde.StatusNotifierItem.ContextMenu(x, y)` (fallback for non-DBusMenu items).
    ///
    /// # Errors
    /// Returns [`ServiceError`] if the item or D-Bus session is unavailable.
    pub async fn context_menu_fallback(
        &self,
        id: &str,
        x: i32,
        y: i32,
    ) -> Result<(), ServiceError> {
        let item = self.find_item(id)?;
        let conn = self.connection().await?;
        let proxy = Proxy::new(&conn, item.bus_name, item.object_path, SNI_INTERFACE)
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        proxy
            .call_method("ContextMenu", &(x, y))
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        Ok(())
    }

    /// Fetches the recursive `com.canonical.dbusmenu` layout tree for `id`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if the item has no menu path or the D-Bus call fails.
    pub async fn open_dbusmenu(&self, id: &str) -> Result<TrayMenuItem, ServiceError> {
        let item = self.find_item(id)?;
        let menu_path = item
            .menu_path
            .ok_or_else(|| ServiceError::Dbus(format!("tray item '{id}' has no DBusMenu path")))?;
        let conn = self.connection().await?;
        let proxy = Proxy::new(&conn, item.bus_name, menu_path, DBUSMENU_INTERFACE)
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        let _ = proxy.call_method("AboutToShow", &(0i32,)).await;
        let reply = proxy
            .call_method("GetLayout", &(0i32, -1i32, Vec::<String>::new()))
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        let (_revision, root): (u32, RawDbusMenuNode) = reply
            .body()
            .deserialize()
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        Ok(parse_dbusmenu_node(&root))
    }

    /// Fires `com.canonical.dbusmenu.Event(menu_id, "clicked", 0, timestamp)` on `id`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if the item has no menu path or the D-Bus call fails.
    pub async fn click_menu_item(&self, id: &str, menu_id: i32) -> Result<(), ServiceError> {
        let item = self.find_item(id)?;
        let menu_path = item
            .menu_path
            .ok_or_else(|| ServiceError::Dbus(format!("tray item '{id}' has no DBusMenu path")))?;
        let conn = self.connection().await?;
        let proxy = Proxy::new(&conn, item.bus_name, menu_path, DBUSMENU_INTERFACE)
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0u32, |d| u32::try_from(d.as_secs()).unwrap_or(u32::MAX));
        proxy
            .call_method("Event", &(menu_id, "clicked", Value::I32(0), timestamp))
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        Ok(())
    }
}

fn remove_items_for_bus(registry: &Arc<RwLock<WatcherRegistry>>, dead_bus: &str) -> Vec<String> {
    let mut guard = registry
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let keys: Vec<String> = guard
        .items
        .iter()
        .filter(|(_, (bus, _))| bus == dead_bus)
        .map(|(k, _)| k.clone())
        .collect();
    for key in &keys {
        guard.items.remove(key);
    }
    keys
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn symbolic_icon_detection_handles_freedesktop_variants() {
        assert!(is_symbolic_icon("network-wireless-symbolic"));
        assert!(is_symbolic_icon("audio-volume-high-symbolic.svg"));
        assert!(is_symbolic_icon(
            "/usr/share/icons/Adwaita/weather-clear-symbolic-rtl.svg"
        ));
        assert!(is_symbolic_icon("foo.symbolic.png"));
        assert!(!is_symbolic_icon("firefox"));
        assert!(!is_symbolic_icon("hokum"));
        assert!(!is_symbolic_icon(""));
    }

    #[test]
    fn sni_key_parsing_and_filtering() {
        assert_eq!(
            parse_sni_service_key("org.kde.StatusNotifierItem-123-1", None),
            Some((
                "org.kde.StatusNotifierItem-123-1".to_owned(),
                "/StatusNotifierItem".to_owned()
            ))
        );
        assert_eq!(
            parse_sni_service_key("/org/ayatana/NotificationItem/hokum", Some(":1.88")),
            Some((
                ":1.88".to_owned(),
                "/org/ayatana/NotificationItem/hokum".to_owned()
            ))
        );
        assert_eq!(
            parse_sni_service_key(":1.42/Menu/Item", None),
            Some((":1.42".to_owned(), "/Menu/Item".to_owned()))
        );

        let items = vec![
            TrayItem {
                service_key: ":1.1/StatusNotifierItem".to_owned(),
                bus_name: ":1.1".to_owned(),
                object_path: "/StatusNotifierItem".to_owned(),
                id: "hokum".to_owned(),
                title: "Hokum".to_owned(),
                status: TrayStatus::Active,
                icon_name: Some("hokum-symbolic".to_owned()),
                icon_theme_path: None,
                icon_path: None,
                is_symbolic: true,
                pixmap: None,
                tooltip_title: Some("Notifications".to_owned()),
                tooltip_description: None,
                item_is_menu: false,
                menu_path: Some("/MenuBar".to_owned()),
            },
            TrayItem {
                service_key: ":1.2/StatusNotifierItem".to_owned(),
                bus_name: ":1.2".to_owned(),
                object_path: "/StatusNotifierItem".to_owned(),
                id: "passive-app".to_owned(),
                title: "Hidden".to_owned(),
                status: TrayStatus::Passive,
                icon_name: None,
                icon_theme_path: None,
                icon_path: None,
                is_symbolic: false,
                pixmap: None,
                tooltip_title: None,
                tooltip_description: None,
                item_is_menu: false,
                menu_path: None,
            },
            TrayItem {
                service_key: ":1.3/StatusNotifierItem".to_owned(),
                bus_name: ":1.3".to_owned(),
                object_path: "/StatusNotifierItem".to_owned(),
                id: "localsend".to_owned(),
                title: "LocalSend".to_owned(),
                status: TrayStatus::Active,
                icon_name: None,
                icon_theme_path: None,
                icon_path: None,
                is_symbolic: false,
                pixmap: None,
                tooltip_title: None,
                tooltip_description: None,
                item_is_menu: false,
                menu_path: None,
            },
        ];

        let filtered = filter_visible_items(&items, true);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].id, "hokum");
        assert_eq!(filtered[0].display_tooltip(), "Notifications");

        let keep_all_active = filter_visible_items(&items, false);
        assert_eq!(keep_all_active.len(), 2);
    }

    #[test]
    fn resolves_xdg_icons_and_argb_pixmap_metadata() {
        let dir = tempfile::tempdir().expect("tempdir");
        let icon_dir = dir.path().join("hicolor/scalable/status");
        fs::create_dir_all(&icon_dir).expect("mkdir");
        let svg_path = icon_dir.join("demo-symbolic.svg");
        fs::write(&svg_path, "<svg/>").expect("write svg");

        let resolved = resolve_xdg_icon("demo-symbolic", None, &[dir.path().to_path_buf()]);
        assert_eq!(resolved.as_deref(), Some(svg_path.as_path()));

        let pix = vec![
            (16, 16, vec![0u8; 16 * 16 * 4]),
            (32, 32, vec![0u8; 32 * 32 * 4]),
            (64, 64, vec![0u8; 64 * 64 * 4]),
        ];
        let best = select_best_pixmap(&pix).expect("best pixmap");
        assert_eq!(best.width, 32);
        assert_eq!(best.height, 32);
        assert!(best.has_pixels);

        // ARGB32 [A=0xFF, R=0x11, G=0x22, B=0x33] -> RGBA [0x11, 0x22, 0x33, 0xFF]
        assert_eq!(
            argb32_to_rgba8888(&[0xFF, 0x11, 0x22, 0x33]),
            vec![0x11, 0x22, 0x33, 0xFF]
        );
    }

    /// Minimal structural PNG parser for test verification (signature, chunk CRCs, IHDR, IDAT, IEND).
    fn parse_and_verify_png(bytes: &[u8]) -> (u32, u32, u8, u8, Vec<u8>) {
        assert!(bytes.len() > 8, "PNG too short");
        assert_eq!(&bytes[..8], &PNG_SIGNATURE, "invalid PNG signature");
        let mut pos = 8usize;
        let mut width = 0u32;
        let mut height = 0u32;
        let mut bit_depth = 0u8;
        let mut color_type = 0u8;
        let mut idat = Vec::new();
        let mut saw_iend = false;

        while pos < bytes.len() {
            assert!(pos + 12 <= bytes.len(), "truncated PNG chunk");
            let len =
                u32::from_be_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
                    as usize;
            let chunk_type = &bytes[pos + 4..pos + 8];
            let data_start = pos + 8;
            let data_end = data_start + len;
            assert!(data_end + 4 <= bytes.len(), "chunk exceeds PNG length");
            let data = &bytes[data_start..data_end];
            let stored_crc = u32::from_be_bytes([
                bytes[data_end],
                bytes[data_end + 1],
                bytes[data_end + 2],
                bytes[data_end + 3],
            ]);
            let calc_crc = crc32_ieee(&[chunk_type, data]);
            assert_eq!(stored_crc, calc_crc, "CRC mismatch on chunk {chunk_type:?}");

            match chunk_type {
                b"IHDR" => {
                    assert_eq!(data.len(), 13);
                    width = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
                    height = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
                    bit_depth = data[8];
                    color_type = data[9];
                }
                b"IDAT" => idat.extend_from_slice(data),
                b"IEND" => {
                    assert_eq!(len, 0);
                    assert_eq!(stored_crc, 0xAE42_6082);
                    saw_iend = true;
                }
                _ => {}
            }
            pos = data_end + 4;
        }
        assert!(saw_iend, "missing IEND chunk");
        assert!(idat.len() >= 6, "IDAT zlib stream too short");
        assert_eq!((u16::from(idat[0]) * 256 + u16::from(idat[1])) % 31, 0);

        // Decode uncompressed stored DEFLATE blocks and verify Adler-32.
        let mut zpos = 2usize;
        let mut raw = Vec::new();
        loop {
            assert!(zpos + 5 <= idat.len() - 4, "truncated DEFLATE block header");
            let bfinal = idat[zpos];
            assert!(bfinal == 0 || bfinal == 1, "expected stored DEFLATE block");
            let blen = u16::from_le_bytes([idat[zpos + 1], idat[zpos + 2]]);
            let bnlen = u16::from_le_bytes([idat[zpos + 3], idat[zpos + 4]]);
            assert_eq!(blen, !bnlen, "DEFLATE NLEN mismatch");
            zpos += 5;
            let end = zpos + usize::from(blen);
            assert!(end <= idat.len() - 4, "DEFLATE block overflows IDAT");
            raw.extend_from_slice(&idat[zpos..end]);
            zpos = end;
            if bfinal == 1 {
                break;
            }
        }
        assert_eq!(zpos + 4, idat.len(), "trailing bytes after DEFLATE stream");
        let stored_adler =
            u32::from_be_bytes([idat[zpos], idat[zpos + 1], idat[zpos + 2], idat[zpos + 3]]);
        assert_eq!(stored_adler, adler32(&raw), "zlib Adler-32 mismatch");
        (width, height, bit_depth, color_type, raw)
    }

    #[test]
    fn argb32_pixmap_decodes_to_valid_cached_png_and_picks_best_resolution() {
        let cache = tempfile::tempdir().expect("tempdir");

        // Build ARGB32 big-endian pixmaps:
        // - 16x16 valid (too small)
        // - 48x48 valid (best >= 32px)
        // - 64x64 truncated (invalid, must be skipped in favor of complete pixmap)
        let small = vec![0xFFu8; 16 * 16 * 4];
        let mut best_48 = vec![0u8; 48 * 48 * 4];
        // First pixel: ARGB = [0x80, 0x12, 0x34, 0x56] -> RGBA = [0x12, 0x34, 0x56, 0x80]
        best_48[0..4].copy_from_slice(&[0x80, 0x12, 0x34, 0x56]);
        let truncated_64 = vec![0xFFu8; 100];

        let pixmaps = vec![
            (16, 16, small),
            (64, 64, truncated_64),
            (48, 48, best_48.clone()),
        ];

        let resolved = resolve_sni_icon(
            &SniIconInput {
                status: TrayStatus::Active,
                icon_name: Some("nonexistent-steam-icon"),
                attention_icon_name: None,
                icon_theme_path: None,
                icon_pixmaps: Some(&pixmaps),
                attention_icon_pixmaps: None,
            },
            &[],
            &[],
            cache.path(),
        );

        let icon_path = resolved
            .icon_path
            .as_deref()
            .expect("pixmap fallback must populate icon_path");
        assert!(
            !resolved.is_symbolic,
            "pixmap icons must not be symbolic-tinted"
        );
        assert!(icon_path.ends_with(".png"));
        let meta = resolved.pixmap.expect("pixmap meta");
        assert_eq!((meta.width, meta.height, meta.has_pixels), (48, 48, true));

        let png_bytes = fs::read(icon_path).expect("read cached PNG");
        let (w, h, depth, color_type, raw) = parse_and_verify_png(&png_bytes);
        assert_eq!((w, h, depth, color_type), (48, 48, 8, 6));
        assert_eq!(raw.len(), 48 * (1 + 48 * 4));
        // Scanline 0: filter=0 followed by RGBA [0x12, 0x34, 0x56, 0x80].
        assert_eq!(&raw[0..5], &[0x00, 0x12, 0x34, 0x56, 0x80]);

        // Re-caching identical bytes hits cache and returns the same path.
        let cached_again = cache_pixmap_png(cache.path(), 48, 48, &best_48).expect("cache hit");
        assert_eq!(cached_again.to_string_lossy(), icon_path);

        // Mutating pixel bytes produces a distinct content-addressed PNG path (for NewIcon updates).
        let mut updated_48 = best_48;
        updated_48[0..4].copy_from_slice(&[0xFF, 0xAA, 0xBB, 0xCC]);
        let updated_path =
            cache_pixmap_png(cache.path(), 48, 48, &updated_48).expect("cache updated");
        assert_ne!(updated_path.to_string_lossy(), icon_path);
        assert!(updated_path.is_file());

        // Multi-block DEFLATE stored stream (> 65535 raw bytes: 140x140 = 78,540 bytes).
        let big_argb = vec![0xFFu8; 140 * 140 * 4];
        let big_path = cache_pixmap_png(cache.path(), 140, 140, &big_argb).expect("big png");
        let (bw, bh, _, _, braw) = parse_and_verify_png(&fs::read(&big_path).expect("read big"));
        assert_eq!((bw, bh, braw.len()), (140, 140, 140 * (1 + 140 * 4)));
    }

    #[test]
    fn resolve_sni_icon_prefers_attention_pixmap_when_needs_attention_and_parses_dbus_value() {
        let dir = tempfile::tempdir().expect("tempdir");
        let icons = dir.path().join("icons");
        let cache = dir.path().join("cache");
        let apps_dir = icons.join("hicolor/48x48/apps");
        fs::create_dir_all(&apps_dir).expect("mkdir");
        let normal_png = apps_dir.join("chat-app.png");
        fs::write(&normal_png, b"normal").expect("write normal");

        let att_pix = vec![(32, 32, vec![0xFFu8; 32 * 32 * 4])];
        // Verify D-Bus OwnedValue round-trip for a(iiay).
        let dbus_val = OwnedValue::try_from(Value::from(att_pix.clone())).expect("OwnedValue");
        let parsed = parse_pixmaps_value(&dbus_val).expect("parse a(iiay)");
        assert_eq!(parsed.len(), 1);
        assert_eq!(
            (parsed[0].0, parsed[0].1, parsed[0].2.len()),
            (32, 32, 32 * 32 * 4)
        );

        // When NeedsAttention, AttentionIconPixmap overrides normal IconName.
        let resolved = resolve_sni_icon(
            &SniIconInput {
                status: TrayStatus::NeedsAttention,
                icon_name: Some("chat-app"),
                attention_icon_name: None,
                icon_theme_path: None,
                icon_pixmaps: None,
                attention_icon_pixmaps: Some(&parsed),
            },
            std::slice::from_ref(&icons),
            &[],
            &cache,
        );
        let path = resolved.icon_path.expect("attention icon path");
        assert!(path.starts_with(cache.to_string_lossy().as_ref()));
        assert!(Path::new(&path).is_file());

        // When Active, normal IconName resolves to hicolor icon.
        let active = resolve_sni_icon(
            &SniIconInput {
                status: TrayStatus::Active,
                icon_name: Some("chat-app"),
                attention_icon_name: None,
                icon_theme_path: None,
                icon_pixmaps: None,
                attention_icon_pixmaps: Some(&parsed),
            },
            &[icons],
            &[],
            &cache,
        );
        assert_eq!(
            active.icon_path.as_deref(),
            Some(normal_png.to_string_lossy().as_ref())
        );
    }

    #[test]
    fn resolve_xdg_icon_handles_flat_theme_path_absolute_file_uri_pixmaps_and_active_theme() {
        let dir = tempfile::tempdir().expect("tempdir");

        // 1. Flat file directly inside IconThemePath (Steam / sni-qt pattern).
        let steam_theme = dir.path().join("steam_tmp_icons");
        fs::create_dir_all(&steam_theme).expect("mkdir steam");
        let steam_flat = steam_theme.join("steam_tray_mono.png");
        fs::write(&steam_flat, b"png").expect("write steam");
        assert_eq!(
            resolve_xdg_icon_with_themes(
                "steam_tray_mono",
                Some(steam_theme.to_str().expect("utf8")),
                &[],
                &[]
            ),
            Some(steam_flat.clone())
        );

        // 2. Size subdir directly inside IconThemePath (e.g. `48x48/app.png`) & icon with extension.
        let steam_48 = steam_theme.join("48x48");
        fs::create_dir_all(&steam_48).expect("mkdir 48");
        let steam_48_icon = steam_48.join("steam_alt.png");
        fs::write(&steam_48_icon, b"png").expect("write 48");
        assert_eq!(
            resolve_xdg_icon_with_themes(
                "steam_alt.png",
                Some(steam_theme.to_str().expect("utf8")),
                &[],
                &[]
            ),
            Some(steam_48_icon)
        );

        // 3. Direct absolute path and `file://` URI (including percent-encoded spaces).
        let spaced_dir = dir.path().join("my icons");
        fs::create_dir_all(&spaced_dir).expect("mkdir spaced");
        let abs_icon = spaced_dir.join("tray icon.png");
        fs::write(&abs_icon, b"png").expect("write abs");
        assert_eq!(
            resolve_xdg_icon_with_themes(abs_icon.to_str().expect("utf8"), None, &[], &[]),
            Some(abs_icon.clone())
        );
        let uri = format!(
            "file://{}/my%20icons/tray%20icon.png",
            dir.path().to_str().expect("utf8")
        );
        assert_eq!(
            resolve_xdg_icon_with_themes(&uri, None, &[], &[]),
            Some(abs_icon)
        );

        // 4. Pixmaps flat directory fallback.
        let pixmaps = dir.path().join("pixmaps");
        fs::create_dir_all(&pixmaps).expect("mkdir pixmaps");
        let discord_pix = pixmaps.join("discord.png");
        fs::write(&discord_pix, b"png").expect("write discord");
        assert_eq!(
            resolve_xdg_icon_with_themes("discord", None, std::slice::from_ref(&pixmaps), &[]),
            Some(discord_pix)
        );

        // 5. Active Omarchy / GTK icon theme detection + `Inherits=` priority over hicolor.
        let cfg_home = dir.path().join("config");
        let gtk3 = cfg_home.join("gtk-3.0");
        fs::create_dir_all(&gtk3).expect("mkdir gtk3");
        fs::write(
            gtk3.join("settings.ini"),
            "[Settings]\ngtk-icon-theme-name=CustomGTK\n",
        )
        .expect("write gtk3");
        let omarchy_cur = dir.path().join("omarchy/current");
        fs::create_dir_all(omarchy_cur.join("theme")).expect("mkdir omarchy");
        fs::write(omarchy_cur.join("theme/icons.theme"), "OmarchyIcons\n").expect("write omarchy");

        let detected = detect_active_icon_themes_from(Some(&cfg_home), Some(&omarchy_cur));
        assert_eq!(
            detected,
            vec!["OmarchyIcons".to_owned(), "CustomGTK".to_owned()]
        );

        let icons_root = dir.path().join("icons");
        fs::create_dir_all(icons_root.join("OmarchyIcons")).expect("mkdir theme");
        fs::write(
            icons_root.join("OmarchyIcons/index.theme"),
            "[Icon Theme]\nName=OmarchyIcons\nInherits=InheritedBase,hicolor\n",
        )
        .expect("write index.theme");
        let inherited_dir = icons_root.join("InheritedBase/48x48/apps");
        fs::create_dir_all(&inherited_dir).expect("mkdir inherited");
        let inherited_icon = inherited_dir.join("spotify.svg");
        fs::write(&inherited_icon, "<svg/>").expect("write inherited");
        let hicolor_dir = icons_root.join("hicolor/16x16/apps");
        fs::create_dir_all(&hicolor_dir).expect("mkdir hicolor");
        fs::write(hicolor_dir.join("spotify.png"), b"small").expect("write hicolor");

        assert_eq!(
            resolve_xdg_icon_with_themes("spotify", None, &[icons_root, pixmaps], &detected),
            Some(inherited_icon)
        );
    }

    #[test]
    fn golden_checksum_vectors_and_invalid_pixmap_rejection() {
        // Independent RFC 1950 Adler-32 & IEEE 802.3 CRC-32 golden vectors.
        assert_eq!(adler32(b"Wikipedia"), 0x11E6_0398);
        assert_eq!(crc32_ieee(&[b"123456789"]), 0xCBF4_3926);
        assert_eq!(crc32_ieee(&[b"1234", b"56789"]), 0xCBF4_3926);

        // Percent-decoding must reject leading `+` (u8::from_str_radix("+a", 16) footgun).
        assert_eq!(
            percent_decode_path("/tmp/%+a/icon.png"),
            "/tmp/%+a/icon.png"
        );
        assert_eq!(percent_decode_path("/tmp/a%20b.png"), "/tmp/a b.png");

        let cache = tempfile::tempdir().expect("tempdir");

        // Zero, negative, oversized (> 4096), and truncated pixmap buffers are all rejected.
        assert!(encode_rgba_png(0, 0, &[]).is_none());
        assert!(encode_rgba_png(4097, 1, &vec![0u8; 4097 * 4]).is_none());
        assert!(encode_rgba_png(16, 16, &[0u8; 16]).is_none());

        assert!(cache_pixmap_png(cache.path(), 0, 0, &[]).is_err());
        assert!(cache_pixmap_png(cache.path(), -16, 16, &vec![0u8; 16 * 16 * 4]).is_err());
        assert!(cache_pixmap_png(cache.path(), 16, -16, &vec![0u8; 16 * 16 * 4]).is_err());
        assert!(cache_pixmap_png(cache.path(), 4097, 1, &vec![0u8; 4097 * 4]).is_err());
        assert!(cache_pixmap_png(cache.path(), 32, 32, &[0xFFu8; 100]).is_err());

        assert!(select_best_pixmap(&[(0, 0, vec![1, 2, 3, 4]), (-1, 16, vec![0; 64])]).is_none());
        let bad_meta = select_best_pixmap(&[(32, 32, vec![0xFFu8; 100])]).expect("truncated meta");
        assert!(!bad_meta.has_pixels);
    }

    #[test]
    fn cyclic_theme_inherits_and_path_traversal_hardening() {
        let dir = tempfile::tempdir().expect("tempdir");
        let icons_root = dir.path().join("icons");
        fs::create_dir_all(icons_root.join("ThemeA")).expect("mkdir ThemeA");
        fs::create_dir_all(icons_root.join("ThemeB")).expect("mkdir ThemeB");
        fs::create_dir_all(icons_root.join("hicolor/48x48/apps")).expect("mkdir hicolor");

        // Secret file outside icons_root to confirm traversal never escapes root.
        let secret_outside = dir.path().join("secret.png");
        fs::write(&secret_outside, b"secret").expect("write secret");

        // Cyclic Inherits (ThemeA <-> ThemeB) plus malicious Inherits entries (`../...`, `/etc`).
        fs::write(
            icons_root.join("ThemeA/index.theme"),
            "[Icon Theme]\nName=ThemeA\nInherits=ThemeB,../escape,/etc,foo/bar\n",
        )
        .expect("write ThemeA");
        fs::write(
            icons_root.join("ThemeB/index.theme"),
            "[Icon Theme]\nName=ThemeB\nInherits=ThemeA\n",
        )
        .expect("write ThemeB");

        let hicolor_icon = icons_root.join("hicolor/48x48/apps/cyclic-app.png");
        fs::write(&hicolor_icon, b"png").expect("write hicolor icon");

        // Cycle terminates cleanly and falls back to hicolor.
        assert_eq!(
            resolve_xdg_icon_with_themes(
                "cyclic-app",
                None,
                std::slice::from_ref(&icons_root),
                &[
                    "../escape".to_owned(),
                    "/etc".to_owned(),
                    "ThemeA".to_owned()
                ]
            ),
            Some(hicolor_icon)
        );

        // Relative icon_name traversal attempts are rejected.
        for malicious in [
            "../secret",
            "../secret.png",
            "../../secret.png",
            "hicolor/../../secret.png",
            "foo\\bar.png",
            "bad\0name.png",
            ".",
        ] {
            assert_eq!(
                resolve_xdg_icon_with_themes(
                    malicious,
                    Some(icons_root.to_str().expect("utf8")),
                    std::slice::from_ref(&icons_root),
                    &[]
                ),
                None,
                "malicious relative icon_name `{malicious}` must be rejected"
            );
        }

        // Non-local file:// URI returns None immediately instead of falling through to XDG lookup.
        let fake_uri_dir = icons_root.join("file:/remote.example/tmp");
        fs::create_dir_all(&fake_uri_dir).expect("mkdir fake uri");
        fs::write(fake_uri_dir.join("icon.png"), b"png").expect("write fake uri");
        assert_eq!(
            resolve_xdg_icon_with_themes(
                "file://remote.example/tmp/icon.png",
                Some(icons_root.to_str().expect("utf8")),
                std::slice::from_ref(&icons_root),
                &[]
            ),
            None
        );

        // Multi-byte UTF-8 icon names (where byte index 7 is mid-codepoint) must never panic
        // and resolve normally when present on disk.
        let utf8_icon = icons_root.join("hicolor/48x48/apps/日本語アイコン.png");
        fs::write(&utf8_icon, b"png").expect("write utf8 icon");
        assert_eq!(
            resolve_xdg_icon_with_themes(
                "日本語アイコン",
                None,
                std::slice::from_ref(&icons_root),
                &[]
            ),
            Some(utf8_icon)
        );
        assert_eq!(parse_icon_file_uri("日本語アイコン"), None);
    }

    #[test]
    fn cache_rejects_empty_file_enforces_private_perms_and_prunes_oldest() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cache_dir = dir.path().join("tray-icons");
        fs::create_dir_all(&cache_dir).expect("mkdir cache");

        let argb = vec![0xFFu8; 32 * 32 * 4];
        let hash = fnv1a_128_pixmap_hash(32, 32, &argb);
        let dest = cache_dir.join(format!("{hash}.png"));

        // Seed a corrupt 0-byte file at the expected hash path; cache_pixmap_png must overwrite it.
        fs::write(&dest, b"").expect("write 0-byte stub");
        let written = cache_pixmap_png(&cache_dir, 32, 32, &argb).expect("overwrite 0-byte");
        assert_eq!(written, dest);
        let written_bytes = fs::read(&written).expect("read overwritten png");
        assert!(!written_bytes.is_empty());
        let (w, h, _, _, _) = parse_and_verify_png(&written_bytes);
        assert_eq!((w, h), (32, 32));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&cache_dir)
                .expect("cache dir meta")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o700);
        }

        // Pruning bounds cached `.png` files while keeping the newly written `keep` entry.
        let mut paths = Vec::new();
        for idx in 0..5u8 {
            let p = cache_dir.join(format!("old_{idx:02}.png"));
            fs::write(&p, [idx; 16]).expect("write dummy png");
            paths.push(p);
        }
        let keep = paths.last().expect("keep path").clone();
        prune_tray_icon_cache(&cache_dir, 3, &keep);

        let remaining_pngs: Vec<PathBuf> = fs::read_dir(&cache_dir)
            .expect("read cache dir")
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("png"))
            .collect();
        assert_eq!(remaining_pngs.len(), 3);
        assert!(remaining_pngs.contains(&keep));
    }

    #[test]
    fn needs_attention_overwrites_invalid_attention_pixmap_meta_and_ignores_blank_attention_name() {
        let cache = tempfile::tempdir().expect("tempdir");
        let invalid_att = vec![(48, 48, vec![0xFFu8; 12])];
        let valid_icon = vec![(32, 32, vec![0xFFu8; 32 * 32 * 4])];

        // Invalid AttentionIconPixmap falls back to valid IconPixmap and updates pixmap metadata.
        let resolved = resolve_sni_icon(
            &SniIconInput {
                status: TrayStatus::NeedsAttention,
                icon_name: None,
                attention_icon_name: Some("   "),
                icon_theme_path: None,
                icon_pixmaps: Some(&valid_icon),
                attention_icon_pixmaps: Some(&invalid_att),
            },
            &[],
            &[],
            cache.path(),
        );
        assert!(resolved.icon_path.is_some());
        let meta = resolved.pixmap.expect("valid fallback pixmap meta");
        assert_eq!((meta.width, meta.height, meta.has_pixels), (32, 32, true));

        // Whitespace-only attention_icon_name falls back to icon_name for symbolic hint when unresolved.
        let unresolved = resolve_sni_icon(
            &SniIconInput {
                status: TrayStatus::NeedsAttention,
                icon_name: Some("mail-unread-symbolic"),
                attention_icon_name: Some("   \t  "),
                icon_theme_path: None,
                icon_pixmaps: None,
                attention_icon_pixmaps: None,
            },
            &[],
            &[],
            cache.path(),
        );
        assert!(unresolved.icon_path.is_none());
        assert!(unresolved.is_symbolic);
    }

    #[test]
    fn parses_recursive_dbusmenu_tree() {
        let mut child_props = HashMap::new();
        child_props.insert(
            "label".to_owned(),
            OwnedValue::from(zbus::zvariant::Str::from("Quit")),
        );
        child_props.insert("enabled".to_owned(), OwnedValue::from(true));
        child_props.insert(
            "toggle-type".to_owned(),
            OwnedValue::from(zbus::zvariant::Str::from("checkmark")),
        );
        child_props.insert("toggle-state".to_owned(), OwnedValue::from(1i32));
        let child_tuple: RawDbusMenuNode = (2, child_props, Vec::new());

        let mut sep_props = HashMap::new();
        sep_props.insert(
            "type".to_owned(),
            OwnedValue::from(zbus::zvariant::Str::from("separator")),
        );
        let sep_tuple: RawDbusMenuNode = (3, sep_props, Vec::new());

        let root_children = vec![
            OwnedValue::try_from(Value::from(child_tuple)).expect("child value"),
            OwnedValue::try_from(Value::from(sep_tuple)).expect("sep value"),
        ];
        let root: RawDbusMenuNode = (0, HashMap::new(), root_children);

        let parsed = parse_dbusmenu_node(&root);
        assert_eq!(parsed.id, 0);
        assert_eq!(parsed.children.len(), 2);
        assert_eq!(parsed.children[0].id, 2);
        assert_eq!(parsed.children[0].label, "Quit");
        assert_eq!(parsed.children[0].toggle_type.as_deref(), Some("checkmark"));
        assert_eq!(parsed.children[0].toggle_state, Some(1));
        assert!(!parsed.children[0].is_separator);
        assert!(parsed.children[1].is_separator);
    }
}
