//! 3-tier thumbnail pipeline compatible with Omarchy's shared image-selector disk cache.
//!
//! - **Tier 1**: Reuses `$XDG_CACHE_HOME/omarchy/image-selector/<md5(path\tsize:mtime)>.jpg`
//!   populated by `omarchy-menu-images` / `omarchy-theme-bg-cache`.
//! - **Tier 2**: Bounded 2-thread background worker pool generating missing video thumbnails via
//!   `ffmpegthumbnailer` and missing image thumbnails via `vipsthumbnail` (when present on `PATH`)
//!   using atomic temp-file renames.
//! - **Header-only dimensions**: Fast zero-dependency PNG / JPEG / WebP / GIF / BMP dimension
//!   parsing without full pixel decoding.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
#[cfg(not(unix))]
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

#[cfg(test)]
mod tests;

/// Default maximum thumbnail edge length in pixels (matches Omarchy's `1536x864` cache).
pub const DEFAULT_THUMBNAIL_MAX_PX: u32 = 1536;
/// Maximum long-edge size for newly generated image thumbnails via `vipsthumbnail`
/// (`960x540` 16:9 JPEG at Q=82 uses ~2.6× less decoded RGBA RAM than `1536x864`).
pub const MAX_IMAGE_THUMBNAIL_PX: u32 = 960;
const MIN_THUMBNAIL_MAX_PX: u32 = 128;
const MAX_THUMBNAIL_MAX_PX: u32 = 1536;
const MAX_STATIC_INDEX_CACHES: usize = 16;
const WORKER_THREADS: usize = 2;
const MAX_QUEUE_LEN: usize = 256;
const HEADER_READ_BYTES: usize = 64 * 1024;
const MAX_JPEG_SEGMENTS: usize = 256;

/// Supported image file extensions (lowercase, without leading dot).
pub const SUPPORTED_IMAGE_EXTENSIONS: &[&str] =
    &["png", "jpg", "jpeg", "webp", "gif", "bmp", "avif", "jxl"];

/// Supported video file extensions (lowercase, without leading dot).
pub const SUPPORTED_VIDEO_EXTENSIONS: &[&str] = &["mp4", "webm", "mkv", "mov", "m4v", "avi"];

/// Returns `true` if `path` has a supported raster/animated image extension.
#[must_use]
pub fn is_supported_image_path(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    SUPPORTED_IMAGE_EXTENSIONS
        .iter()
        .any(|candidate| ext.eq_ignore_ascii_case(candidate))
}

/// Returns `true` if `path` has a supported video wallpaper extension.
#[must_use]
pub fn is_video_path(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    SUPPORTED_VIDEO_EXTENSIONS
        .iter()
        .any(|candidate| ext.eq_ignore_ascii_case(candidate))
}

/// Returns `true` if `path` is either a supported image or video file.
#[must_use]
pub fn is_supported_media_path(path: &Path) -> bool {
    is_supported_image_path(path) || is_video_path(path)
}

/// Resolves Omarchy's shared thumbnail cache directory (`$XDG_CACHE_HOME/omarchy/image-selector`
/// or `~/.cache/omarchy/image-selector`).
#[must_use]
pub fn default_thumbnail_cache_dir() -> PathBuf {
    let cache_home = std::env::var_os("XDG_CACHE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let home = std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map_or_else(|| PathBuf::from("/"), PathBuf::from);
            home.join(".cache")
        });
    cache_home.join("omarchy/image-selector")
}

/// Computes the RFC 1321 MD5 digest of `input` as a 32-character lowercase hexadecimal string.
#[must_use]
pub fn md5_hex(input: &[u8]) -> String {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76a_a478,
        0xe8c7_b756,
        0x2420_70db,
        0xc1bd_ceee,
        0xf57c_0faf,
        0x4787_c62a,
        0xa830_4613,
        0xfd46_9501,
        0x6980_98d8,
        0x8b44_f7af,
        0xffff_5bb1,
        0x895c_d7be,
        0x6b90_1122,
        0xfd98_7193,
        0xa679_438e,
        0x49b4_0821,
        0xf61e_2562,
        0xc040_b340,
        0x265e_5a51,
        0xe9b6_c7aa,
        0xd62f_105d,
        0x0244_1453,
        0xd8a1_e681,
        0xe7d3_fbc8,
        0x21e1_cde6,
        0xc337_07d6,
        0xf4d5_0d87,
        0x455a_14ed,
        0xa9e3_e905,
        0xfcef_a3f8,
        0x676f_02d9,
        0x8d2a_4c8a,
        0xfffa_3942,
        0x8771_f681,
        0x6d9d_6122,
        0xfde5_380c,
        0xa4be_ea44,
        0x4bde_cfa9,
        0xf6bb_4b60,
        0xbebf_bc70,
        0x289b_7ec6,
        0xeaa1_27fa,
        0xd4ef_3085,
        0x0488_1d05,
        0xd9d4_d039,
        0xe6db_99e5,
        0x1fa2_7cf8,
        0xc4ac_5665,
        0xf429_2244,
        0x432a_ff97,
        0xab94_23a7,
        0xfc93_a039,
        0x655b_59c3,
        0x8f0c_cc92,
        0xffef_f47d,
        0x8584_5dd1,
        0x6fa8_7e4f,
        0xfe2c_e6e0,
        0xa301_4314,
        0x4e08_11a1,
        0xf753_7e82,
        0xbd3a_f235,
        0x2ad7_d2bb,
        0xeb86_d391,
    ];

    let bit_len = (input.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(input.len() + 72);
    padded.extend_from_slice(input);
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_le_bytes());

    let mut a0: u32 = 0x6745_2301;
    let mut b0: u32 = 0xefcd_ab89;
    let mut c0: u32 = 0x98ba_dcfe;
    let mut d0: u32 = 0x1032_5476;

    for chunk in padded.as_chunks::<64>().0 {
        let mut m = [0u32; 16];
        for (idx, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            m[idx] = u32::from_le_bytes(*word);
        }

        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let next_f = f.wrapping_add(a).wrapping_add(K[i]).wrapping_add(m[g]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(next_f.rotate_left(S[i]));
        }

        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }

    let mut digest = [0u8; 16];
    digest[0..4].copy_from_slice(&a0.to_le_bytes());
    digest[4..8].copy_from_slice(&b0.to_le_bytes());
    digest[8..12].copy_from_slice(&c0.to_le_bytes());
    digest[12..16].copy_from_slice(&d0.to_le_bytes());

    let mut hex = String::with_capacity(32);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct FileSignature {
    path: PathBuf,
    size: u64,
    mtime_secs: i64,
}

impl FileSignature {
    fn from_path(path: &Path) -> Option<Self> {
        let meta = fs::metadata(path).ok()?;
        if !meta.is_file() {
            return None;
        }
        let size = meta.len();
        let mtime_secs = metadata_mtime_secs(&meta)?;
        Some(Self {
            path: path.to_path_buf(),
            size,
            mtime_secs,
        })
    }

    /// Computes Omarchy's exact cache hash: `md5(format!("{path}\t{size}:{mtime_secs}"))`.
    fn cache_hash(&self) -> String {
        let key = format!(
            "{}\t{}:{}",
            self.path.to_string_lossy(),
            self.size,
            self.mtime_secs
        );
        md5_hex(key.as_bytes())
    }
}

#[cfg(unix)]
fn metadata_mtime_secs(meta: &fs::Metadata) -> Option<i64> {
    use std::os::unix::fs::MetadataExt;
    Some(meta.mtime())
}

#[cfg(not(unix))]
fn metadata_mtime_secs(meta: &fs::Metadata) -> Option<i64> {
    let modified = meta.modified().ok()?;
    match modified.duration_since(UNIX_EPOCH) {
        Ok(dur) => i64::try_from(dur.as_secs()).ok(),
        Err(err) => i64::try_from(err.duration().as_secs()).ok().map(|s| -s),
    }
}

/// Computes Omarchy's exact thumbnail cache hash (`md5("<path>\t<size>:<mtime_secs>")`) for
/// `source_path`, matching `/usr/share/omarchy/bin/omarchy-menu-images`.
#[must_use]
pub fn omarchy_thumbnail_hash(source_path: &Path) -> Option<String> {
    FileSignature::from_path(source_path).map(|sig| sig.cache_hash())
}

/// Fast header-only parser returning `(width, height)` for PNG, JPEG, WebP (VP8/VP8L/VP8X),
/// GIF (87a/89a), and BMP buffers without full pixel decoding.
#[must_use]
pub fn parse_image_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    parse_png_dimensions(bytes)
        .or_else(|| parse_jpeg_dimensions(bytes))
        .or_else(|| parse_webp_dimensions(bytes))
        .or_else(|| parse_gif_dimensions(bytes))
        .or_else(|| parse_bmp_dimensions(bytes))
}

/// Reads fast header-only `(width, height)` from an image file on disk without full decoding.
#[must_use]
pub fn read_image_dimensions(path: &Path) -> Option<(u32, u32)> {
    let mut file = File::open(path).ok()?;
    let mut buf = vec![0u8; HEADER_READ_BYTES];
    let n = read_up_to(&mut file, &mut buf).ok()?;
    let slice = &buf[..n];
    if let Some(dims) = parse_image_dimensions(slice) {
        return Some(dims);
    }
    // JPEGs with large EXIF/ICC APP segments can place their SOF marker past the initial 64 KiB.
    if slice.len() >= 2 && slice[0] == 0xff && slice[1] == 0xd8 && n == HEADER_READ_BYTES {
        return read_jpeg_dimensions_seek(&mut file);
    }
    None
}

fn read_up_to(file: &mut File, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut total = 0;
    while total < buf.len() {
        match file.read(&mut buf[total..]) {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
    Ok(total)
}

fn parse_png_dimensions(b: &[u8]) -> Option<(u32, u32)> {
    if b.len() < 24 || &b[0..8] != b"\x89PNG\r\n\x1a\n" || &b[12..16] != b"IHDR" {
        return None;
    }
    let chunk_len = u32::from_be_bytes([b[8], b[9], b[10], b[11]]);
    if chunk_len < 13 {
        return None;
    }
    let w = u32::from_be_bytes([b[16], b[17], b[18], b[19]]);
    let h = u32::from_be_bytes([b[20], b[21], b[22], b[23]]);
    (w > 0 && h > 0).then_some((w, h))
}

fn parse_gif_dimensions(b: &[u8]) -> Option<(u32, u32)> {
    if b.len() < 10 || (&b[0..6] != b"GIF87a" && &b[0..6] != b"GIF89a") {
        return None;
    }
    let w = u32::from(u16::from_le_bytes([b[6], b[7]]));
    let h = u32::from(u16::from_le_bytes([b[8], b[9]]));
    (w > 0 && h > 0).then_some((w, h))
}

fn parse_bmp_dimensions(b: &[u8]) -> Option<(u32, u32)> {
    if b.len() < 22 || &b[0..2] != b"BM" {
        return None;
    }
    let dib_size = u32::from_le_bytes([b[14], b[15], b[16], b[17]]);
    if dib_size == 12 {
        let w = u32::from(u16::from_le_bytes([b[18], b[19]]));
        let h = u32::from(u16::from_le_bytes([b[20], b[21]]));
        return (w > 0 && h > 0).then_some((w, h));
    }
    if dib_size >= 40 && b.len() >= 26 {
        let w = i32::from_le_bytes([b[18], b[19], b[20], b[21]]);
        let h = i32::from_le_bytes([b[22], b[23], b[24], b[25]]).unsigned_abs();
        if w > 0 && h > 0 {
            return Some((w as u32, h));
        }
    }
    None
}

fn parse_webp_dimensions(b: &[u8]) -> Option<(u32, u32)> {
    if b.len() < 16 || &b[0..4] != b"RIFF" || &b[8..12] != b"WEBP" {
        return None;
    }
    match &b[12..16] {
        b"VP8 " => {
            if b.len() < 30 || b[23] != 0x9d || b[24] != 0x01 || b[25] != 0x2a {
                return None;
            }
            let w = u32::from(u16::from_le_bytes([b[26], b[27]]) & 0x3fff);
            let h = u32::from(u16::from_le_bytes([b[28], b[29]]) & 0x3fff);
            (w > 0 && h > 0).then_some((w, h))
        }
        b"VP8L" => {
            if b.len() < 25 || b[20] != 0x2f {
                return None;
            }
            let bits = u32::from_le_bytes([b[21], b[22], b[23], b[24]]);
            let w = (bits & 0x3fff) + 1;
            let h = ((bits >> 14) & 0x3fff) + 1;
            Some((w, h))
        }
        b"VP8X" => {
            if b.len() < 30 {
                return None;
            }
            let w = u32::from_le_bytes([b[24], b[25], b[26], 0]) + 1;
            let h = u32::from_le_bytes([b[27], b[28], b[29], 0]) + 1;
            Some((w, h))
        }
        _ => None,
    }
}

const fn is_jpeg_sof_marker(marker: u8) -> bool {
    matches!(
        marker,
        0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf
    )
}

fn parse_jpeg_dimensions(b: &[u8]) -> Option<(u32, u32)> {
    if b.len() < 4 || b[0] != 0xff || b[1] != 0xd8 {
        return None;
    }
    let mut pos = 2usize;
    for _ in 0..MAX_JPEG_SEGMENTS {
        while pos < b.len() && b[pos] != 0xff {
            pos += 1;
        }
        while pos < b.len() && b[pos] == 0xff {
            pos += 1;
        }
        if pos >= b.len() {
            return None;
        }
        let marker = b[pos];
        pos += 1;

        if marker == 0xd9 || marker == 0xda {
            return None;
        }
        if marker == 0x00 || marker == 0x01 || (0xd0..=0xd8).contains(&marker) {
            continue;
        }
        if pos.checked_add(2)? > b.len() {
            return None;
        }
        let seg_len = usize::from(u16::from_be_bytes([b[pos], b[pos + 1]]));
        if seg_len < 2 {
            return None;
        }
        if is_jpeg_sof_marker(marker) {
            if seg_len < 7 || pos.checked_add(7)? > b.len() {
                return None;
            }
            let h = u32::from(u16::from_be_bytes([b[pos + 3], b[pos + 4]]));
            let w = u32::from(u16::from_be_bytes([b[pos + 5], b[pos + 6]]));
            return (w > 0 && h > 0).then_some((w, h));
        }
        pos = pos.checked_add(seg_len)?;
        if pos > b.len() {
            return None;
        }
    }
    None
}

fn read_jpeg_dimensions_seek(file: &mut File) -> Option<(u32, u32)> {
    file.seek(SeekFrom::Start(2)).ok()?;
    let mut byte = [0u8; 1];
    for _ in 0..MAX_JPEG_SEGMENTS {
        loop {
            file.read_exact(&mut byte).ok()?;
            if byte[0] == 0xff {
                break;
            }
        }
        let marker = loop {
            file.read_exact(&mut byte).ok()?;
            if byte[0] != 0xff {
                break byte[0];
            }
        };
        if marker == 0xd9 || marker == 0xda {
            return None;
        }
        if marker == 0x00 || marker == 0x01 || (0xd0..=0xd8).contains(&marker) {
            continue;
        }
        let mut len_bytes = [0u8; 2];
        file.read_exact(&mut len_bytes).ok()?;
        let seg_len = u64::from(u16::from_be_bytes(len_bytes));
        if seg_len < 2 {
            return None;
        }
        if is_jpeg_sof_marker(marker) {
            if seg_len < 7 {
                return None;
            }
            let mut sof = [0u8; 5];
            file.read_exact(&mut sof).ok()?;
            let h = u32::from(u16::from_be_bytes([sof[1], sof[2]]));
            let w = u32::from(u16::from_be_bytes([sof[3], sof[4]]));
            return (w > 0 && h > 0).then_some((w, h));
        }
        let skip = i64::try_from(seg_len - 2).ok()?;
        file.seek(SeekFrom::Current(skip)).ok()?;
    }
    None
}

/// Event payload emitted when a queued thumbnail finishes generating on disk.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThumbnailReady {
    pub source_path: PathBuf,
    pub thumbnail_path: PathBuf,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

/// Outcome returned by a thumbnail generation backend.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GenerationOutcome {
    /// Temp file was written successfully and is ready for atomic rename into cache.
    Generated,
    /// Generation skipped gracefully (e.g. optional tool not installed on `PATH`).
    Skipped,
    /// Permanent failure for this `(path, size, mtime)` signature; write `.failed` marker.
    FailedPermanent,
    /// Transient failure (e.g. timeout); do not persist a `.failed` marker.
    FailedTransient,
}

/// Injectable thumbnail generator callback: `(source_path, tmp_output_path, max_px) -> GenerationOutcome`.
pub type ThumbnailGenerator =
    Arc<dyn Fn(&Path, &Path, u32) -> GenerationOutcome + Send + Sync + 'static>;

type ReadyCallback = Arc<dyn Fn(ThumbnailReady) + Send + Sync + 'static>;

struct ThumbnailJob {
    sig: FileSignature,
    hash: String,
    max_px: u32,
    on_ready: ReadyCallback,
}

struct QueueState {
    pending: VecDeque<ThumbnailJob>,
    in_flight: HashSet<FileSignature>,
    workers_started: bool,
    shutdown: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct IndexFileStamp {
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    len: u64,
    #[cfg(unix)]
    mtime_secs: i64,
    #[cfg(unix)]
    mtime_nanos: i64,
    #[cfg(not(unix))]
    modified: Option<SystemTime>,
}

impl IndexFileStamp {
    fn from_path(path: &Path) -> Option<Self> {
        let meta = fs::metadata(path).ok()?;
        if !meta.is_file() {
            return None;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Some(Self {
                dev: meta.dev(),
                ino: meta.ino(),
                len: meta.len(),
                mtime_secs: meta.mtime(),
                mtime_nanos: meta.mtime_nsec(),
            })
        }
        #[cfg(not(unix))]
        {
            Some(Self {
                len: meta.len(),
                modified: meta.modified().ok(),
            })
        }
    }
}

#[derive(Default)]
struct CachedTsvIndex {
    stamp: Option<IndexFileStamp>,
    entries: HashMap<(u64, i64), Vec<(String, String)>>,
    #[cfg(test)]
    parse_count: usize,
}

/// Mtime-cached in-memory index of Omarchy's `<cache_dir>/index.tsv`, re-parsed only when
/// `index.tsv`'s metadata `(len, mtime)` changes.
pub(crate) struct TsvIndexCache {
    inner: Mutex<CachedTsvIndex>,
}

impl TsvIndexCache {
    pub(crate) fn new() -> Self {
        Self {
            inner: Mutex::new(CachedTsvIndex::default()),
        }
    }

    fn lookup_candidates(
        &self,
        cache_dir: &Path,
        size: u64,
        mtime_secs: i64,
    ) -> Vec<(String, String)> {
        let index_path = cache_dir.join("index.tsv");
        let current_stamp = IndexFileStamp::from_path(&index_path);
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.stamp != current_stamp {
            guard.entries.clear();
            if current_stamp.is_some() {
                match fs::read_to_string(&index_path) {
                    Ok(raw) => {
                        guard.entries = parse_index_tsv(&raw);
                        guard.stamp = current_stamp;
                        #[cfg(test)]
                        {
                            guard.parse_count += 1;
                        }
                    }
                    Err(_) => {
                        guard.stamp = None;
                    }
                }
            } else {
                guard.stamp = None;
            }
        }
        guard
            .entries
            .get(&(size, mtime_secs))
            .cloned()
            .unwrap_or_default()
    }

    #[cfg(test)]
    fn parse_count(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .parse_count
    }

    pub(crate) fn cached_path_for(
        &self,
        cache_dir: &Path,
        source_path: &Path,
        slug_hint: Option<&str>,
    ) -> Option<PathBuf> {
        let sig = FileSignature::from_path(source_path)?;
        self.cached_path_for_sig(cache_dir, &sig, slug_hint)
    }

    fn cached_path_for_sig(
        &self,
        cache_dir: &Path,
        sig: &FileSignature,
        slug_hint: Option<&str>,
    ) -> Option<PathBuf> {
        let direct_hash = sig.cache_hash();
        let direct_candidate = thumbnail_path_for_hash(cache_dir, &direct_hash);
        if is_failed_hash(cache_dir, &direct_hash, &direct_candidate) {
            return None;
        }
        if direct_candidate.is_file() {
            return Some(direct_candidate);
        }

        if let Ok(canon) = fs::canonicalize(&sig.path)
            && canon != sig.path
        {
            let canon_sig = FileSignature {
                path: canon,
                size: sig.size,
                mtime_secs: sig.mtime_secs,
            };
            let canon_hash = canon_sig.cache_hash();
            if let Some(hit) = existing_cache_file(cache_dir, &canon_hash) {
                return Some(hit);
            }
        }

        let candidates = self.lookup_candidates(cache_dir, sig.size, sig.mtime_secs);
        if candidates.is_empty() {
            return None;
        }

        let valid: Vec<(&str, PathBuf)> = candidates
            .iter()
            .filter_map(|(indexed_path, hash)| {
                existing_cache_file(cache_dir, hash).map(|path| (indexed_path.as_str(), path))
            })
            .collect();
        if valid.is_empty() {
            return None;
        }

        if let Some(source_name) = sig.path.file_name()
            && let Some((_, hit)) = valid
                .iter()
                .find(|(indexed_path, _)| Path::new(indexed_path).file_name() == Some(source_name))
        {
            return Some(hit.clone());
        }

        if let Some(slug) = slug_hint {
            let source_ext = sig.path.extension().and_then(|e| e.to_str());
            if let Some((_, hit)) = valid.iter().find(|(indexed_path, _)| {
                let path = Path::new(indexed_path);
                let stem_matches = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .is_some_and(|s| s.eq_ignore_ascii_case(slug));
                if !stem_matches {
                    return false;
                }
                match (source_ext, path.extension().and_then(|e| e.to_str())) {
                    (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
                    _ => true,
                }
            }) {
                return Some(hit.clone());
            }
        }

        if sig.size > 0 {
            let mut unique: Option<&PathBuf> = None;
            let mut ambiguous = false;
            for (_, path) in &valid {
                match unique {
                    None => unique = Some(path),
                    Some(prev) if prev == path => {}
                    Some(_) => {
                        ambiguous = true;
                        break;
                    }
                }
            }
            if !ambiguous && let Some(hit) = unique {
                return Some(hit.clone());
            }
        }

        None
    }
}

fn is_valid_md5_hash(hash: &str) -> bool {
    hash.len() == 32 && hash.bytes().all(|b| b.is_ascii_hexdigit())
}

fn parse_index_tsv(raw: &str) -> HashMap<(u64, i64), Vec<(String, String)>> {
    let mut map: HashMap<(u64, i64), Vec<(String, String)>> = HashMap::new();
    for raw_line in raw.lines() {
        let line = raw_line.trim_end_matches('\r');
        let Some((rest, hash)) = line.rsplit_once('\t') else {
            continue;
        };
        let Some((indexed_path, sig_part)) = rest.rsplit_once('\t') else {
            continue;
        };
        let hash = hash.trim();
        if indexed_path.is_empty() || !is_valid_md5_hash(hash) {
            continue;
        }
        let Some((size_str, mtime_str)) = sig_part.split_once(':') else {
            continue;
        };
        let Ok(size) = size_str.parse::<u64>() else {
            continue;
        };
        let Ok(mtime) = mtime_str.parse::<i64>() else {
            continue;
        };
        let normalized_hash = hash.to_ascii_lowercase();
        let bucket = map.entry((size, mtime)).or_default();
        if !bucket
            .iter()
            .any(|(p, h)| p == indexed_path && h == &normalized_hash)
        {
            bucket.push((indexed_path.to_owned(), normalized_hash));
        }
    }
    map
}

fn shared_index_cache_for_dir(cache_dir: &Path) -> Arc<TsvIndexCache> {
    static CACHES: OnceLock<Mutex<HashMap<PathBuf, Arc<TsvIndexCache>>>> = OnceLock::new();
    let map = CACHES.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(existing) = guard.get(cache_dir) {
        return Arc::clone(existing);
    }
    if guard.len() >= MAX_STATIC_INDEX_CACHES {
        guard.clear();
    }
    let cache = Arc::new(TsvIndexCache::new());
    guard.insert(cache_dir.to_path_buf(), Arc::clone(&cache));
    cache
}

struct ThumbnailManagerInner {
    cache_dir: PathBuf,
    generator: ThumbnailGenerator,
    index_cache: TsvIndexCache,
    queue: Mutex<QueueState>,
    condvar: Condvar,
    workers: Mutex<Vec<JoinHandle<()>>>,
    temp_seq: AtomicU64,
}

/// Owns the lifetime of the background worker pool; worker threads hold only
/// `Arc<ThumbnailManagerInner>`, so dropping the last [`ThumbnailManager`] breaks any cycle and
/// cleanly signals + joins all worker threads.
struct ThumbnailManagerOwner {
    inner: Arc<ThumbnailManagerInner>,
}

impl Drop for ThumbnailManagerOwner {
    fn drop(&mut self) {
        self.inner.shutdown();
    }
}

impl ThumbnailManagerInner {
    fn ensure_workers_started(self: &Arc<Self>) {
        let mut handles = self
            .workers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        {
            let mut state = self
                .queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if state.shutdown || state.workers_started {
                return;
            }
            state.workers_started = true;
        }
        for idx in 0..WORKER_THREADS {
            let shared = Arc::clone(self);
            if let Ok(handle) = thread::Builder::new()
                .name(format!("runeshell-thumb-{idx}"))
                .spawn(move || shared.worker_loop())
            {
                handles.push(handle);
            }
        }
    }

    fn worker_loop(&self) {
        loop {
            let job = {
                let mut state = self
                    .queue
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                while state.pending.is_empty() && !state.shutdown {
                    state = self
                        .condvar
                        .wait(state)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                }
                if state.shutdown {
                    return;
                }
                state.pending.pop_front()
            };

            let Some(job) = job else {
                continue;
            };

            let ready = self.process_job(&job);

            {
                let mut state = self
                    .queue
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                state.in_flight.remove(&job.sig);
            }

            if let Some(event) = ready {
                (job.on_ready)(event);
            }
        }
    }

    fn process_job(&self, job: &ThumbnailJob) -> Option<ThumbnailReady> {
        let target = thumbnail_path_for_hash(&self.cache_dir, &job.hash);
        let failed_marker = failed_marker_path(&target);

        if failed_marker.is_file() {
            return None;
        }
        if target.is_file() {
            let (width, height) = read_image_dimensions(&target).unzip();
            return Some(ThumbnailReady {
                source_path: job.sig.path.clone(),
                thumbnail_path: target,
                width,
                height,
            });
        }

        if fs::create_dir_all(&self.cache_dir).is_err() {
            return None;
        }

        let seq = self.temp_seq.fetch_add(1, Ordering::Relaxed);
        let tmp = self
            .cache_dir
            .join(format!("{}.{}.{seq}.tmp.jpg", job.hash, std::process::id()));

        let outcome = (self.generator)(&job.sig.path, &tmp, job.max_px);
        match outcome {
            GenerationOutcome::Generated => {
                let valid = fs::metadata(&tmp).is_ok_and(|m| m.is_file() && m.len() > 0);
                if !valid {
                    let _ = fs::remove_file(&tmp);
                    return None;
                }
                if fs::rename(&tmp, &target).is_err() {
                    let _ = fs::remove_file(&tmp);
                    return None;
                }
                let (width, height) = read_image_dimensions(&target).unzip();
                Some(ThumbnailReady {
                    source_path: job.sig.path.clone(),
                    thumbnail_path: target,
                    width,
                    height,
                })
            }
            GenerationOutcome::FailedPermanent => {
                let _ = fs::remove_file(&tmp);
                let _ = fs::write(&failed_marker, b"");
                None
            }
            GenerationOutcome::Skipped | GenerationOutcome::FailedTransient => {
                let _ = fs::remove_file(&tmp);
                None
            }
        }
    }

    fn shutdown(&self) {
        {
            let mut state = self
                .queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if state.shutdown {
                return;
            }
            state.shutdown = true;
            state.pending.clear();
            state.in_flight.clear();
        }
        self.condvar.notify_all();
        let handles: Vec<_> = self
            .workers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain(..)
            .collect();
        let current_id = thread::current().id();
        for handle in handles {
            if handle.thread().id() != current_id {
                let _ = handle.join();
            }
        }
    }
}

/// Bounded 2-thread background thumbnail pipeline sharing Omarchy's on-disk cache.
#[derive(Clone)]
pub struct ThumbnailManager {
    inner: Arc<ThumbnailManagerInner>,
    _owner: Arc<ThumbnailManagerOwner>,
}

impl std::fmt::Debug for ThumbnailManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ThumbnailManager")
            .field("cache_dir", &self.inner.cache_dir)
            .finish_non_exhaustive()
    }
}

impl ThumbnailManager {
    /// Creates a [`ThumbnailManager`] backed by `cache_dir` using the default `ffmpegthumbnailer`
    /// + `vipsthumbnail` backend.
    #[must_use]
    pub fn new(cache_dir: PathBuf) -> Self {
        Self::with_generator(cache_dir, Arc::new(default_generate_thumbnail))
    }

    /// Creates a [`ThumbnailManager`] targeting Omarchy's live shared disk cache
    /// (`$XDG_CACHE_HOME/omarchy/image-selector`).
    #[must_use]
    pub fn live() -> Self {
        Self::new(default_thumbnail_cache_dir())
    }

    /// Creates a [`ThumbnailManager`] with an explicit generator callback (for deterministic
    /// isolated unit tests).
    #[must_use]
    pub fn with_generator(cache_dir: PathBuf, generator: ThumbnailGenerator) -> Self {
        let inner = Arc::new(ThumbnailManagerInner {
            cache_dir,
            generator,
            index_cache: TsvIndexCache::new(),
            queue: Mutex::new(QueueState {
                pending: VecDeque::new(),
                in_flight: HashSet::new(),
                workers_started: false,
                shutdown: false,
            }),
            condvar: Condvar::new(),
            workers: Mutex::new(Vec::new()),
            temp_seq: AtomicU64::new(0),
        });
        let owner = Arc::new(ThumbnailManagerOwner {
            inner: Arc::clone(&inner),
        });
        Self {
            inner,
            _owner: owner,
        }
    }

    /// Returns the disk cache directory managed by this instance.
    #[must_use]
    pub fn cache_dir(&self) -> &Path {
        &self.inner.cache_dir
    }

    /// Returns `true` if an external image thumbnailer (`vipsthumbnail`) is available on `PATH`.
    #[must_use]
    pub fn has_external_thumbnailer(&self) -> bool {
        vipsthumbnail_available()
    }

    /// Looks up a cached thumbnail on disk inside `cache_dir` for `source_path`.
    ///
    /// Checks direct `omarchy_cache_key`, canonicalized path hash, and Omarchy's mtime-cached
    /// `index.tsv` (`<path>\t<size>:<mtime>\t<md5_hash>`) for matching basename or unique
    /// `(size, mtime)` entries. Returns `None` on a cache miss or when a `.failed` marker exists.
    #[must_use]
    pub fn cached_path_for_in_dir(cache_dir: &Path, source_path: &Path) -> Option<PathBuf> {
        shared_index_cache_for_dir(cache_dir).cached_path_for(cache_dir, source_path, None)
    }

    /// Looks up a cached theme preview thumbnail on disk inside `cache_dir` for `source_path`,
    /// preferring `<slug>.<ext>` entries in `index.tsv` (matching stock Omarchy's
    /// `~/.cache/omarchy/theme-selector/previews/<slug>.<ext>` symlinks).
    #[must_use]
    pub fn cached_path_for_theme_preview_in_dir(
        cache_dir: &Path,
        slug: &str,
        source_path: &Path,
    ) -> Option<PathBuf> {
        shared_index_cache_for_dir(cache_dir).cached_path_for(cache_dir, source_path, Some(slug))
    }

    /// Looks up a cached thumbnail on disk for `source_path`.
    #[must_use]
    pub fn cached_path_for(&self, source_path: &Path) -> Option<PathBuf> {
        self.inner
            .index_cache
            .cached_path_for(&self.inner.cache_dir, source_path, None)
    }

    /// Looks up a cached theme preview thumbnail on disk for `source_path`, preferring
    /// `<slug>.<ext>` entries in `index.tsv`.
    #[must_use]
    pub fn cached_path_for_theme_preview(&self, slug: &str, source_path: &Path) -> Option<PathBuf> {
        self.inner
            .index_cache
            .cached_path_for(&self.inner.cache_dir, source_path, Some(slug))
    }

    /// Enqueues missing thumbnails in caller priority order (e.g. `active ± 4` first) onto the
    /// bounded 2-thread background worker pool.
    ///
    /// - Deduplicates by `(source_path, file_size, mtime_secs)`.
    /// - Skips paths that already have a cached thumbnail or `.failed` marker.
    /// - Pushes newer requests to the front of the bounded queue so visible carousel windows
    ///   preempt stale background items.
    pub fn prefetch<I, F>(&self, paths: I, max_px: u32, on_ready: F)
    where
        I: IntoIterator<Item = PathBuf>,
        F: Fn(ThumbnailReady) + Send + Sync + 'static,
    {
        let video_max_px = max_px.clamp(MIN_THUMBNAIL_MAX_PX, MAX_THUMBNAIL_MAX_PX);
        let image_max_px = max_px.clamp(MIN_THUMBNAIL_MAX_PX, MAX_IMAGE_THUMBNAIL_PX);
        let on_ready: ReadyCallback = Arc::new(on_ready);
        let mut prepared = Vec::new();
        let mut seen_in_batch = HashSet::new();

        for path in paths {
            let Some(sig) = FileSignature::from_path(&path) else {
                continue;
            };
            if !seen_in_batch.insert(sig.clone()) {
                continue;
            }
            let hash = sig.cache_hash();
            let target = thumbnail_path_for_hash(&self.inner.cache_dir, &hash);
            if is_failed_hash(&self.inner.cache_dir, &hash, &target)
                || self
                    .inner
                    .index_cache
                    .cached_path_for_sig(&self.inner.cache_dir, &sig, None)
                    .is_some()
            {
                continue;
            }
            let job_max_px = if is_video_path(&sig.path) {
                video_max_px
            } else {
                image_max_px
            };
            prepared.push(ThumbnailJob {
                sig,
                hash,
                max_px: job_max_px,
                on_ready: Arc::clone(&on_ready),
            });
        }

        if prepared.is_empty() {
            return;
        }

        let enqueued = {
            let mut state = self
                .inner
                .queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if state.shutdown {
                return;
            }
            let mut added = false;
            // Push in reverse so the first path in `paths` ends up at the front of the deque.
            for job in prepared.into_iter().rev() {
                if !state.in_flight.insert(job.sig.clone()) {
                    continue;
                }
                state.pending.push_front(job);
                added = true;
            }
            while state.pending.len() > MAX_QUEUE_LEN {
                if let Some(evicted) = state.pending.pop_back() {
                    state.in_flight.remove(&evicted.sig);
                }
            }
            added
        };

        if enqueued {
            self.inner.ensure_workers_started();
            self.inner.condvar.notify_all();
        }
    }

    /// Shuts down background thumbnail workers and clears pending jobs.
    pub fn shutdown(&self) {
        self.inner.shutdown();
    }

    #[cfg(test)]
    pub(crate) fn index_parse_count(&self) -> usize {
        self.inner.index_cache.parse_count()
    }
}

fn thumbnail_path_for_hash(cache_dir: &Path, hash: &str) -> PathBuf {
    cache_dir.join(format!("{hash}.jpg"))
}

fn failed_marker_path(thumbnail_path: &Path) -> PathBuf {
    let mut name = thumbnail_path.as_os_str().to_os_string();
    name.push(".failed");
    PathBuf::from(name)
}

fn is_failed_hash(cache_dir: &Path, hash: &str, candidate: &Path) -> bool {
    failed_marker_path(candidate).is_file() || cache_dir.join(format!("{hash}.failed")).is_file()
}

fn existing_cache_file(cache_dir: &Path, hash: &str) -> Option<PathBuf> {
    let candidate = thumbnail_path_for_hash(cache_dir, hash);
    if is_failed_hash(cache_dir, hash, &candidate) {
        return None;
    }
    candidate.is_file().then_some(candidate)
}

fn image_thumbnail_dimensions(max_px: u32) -> (u32, u32) {
    let width = max_px.clamp(1, MAX_IMAGE_THUMBNAIL_PX);
    let height = ((u64::from(width) * 9) / 16).max(1) as u32;
    (width, height)
}

fn has_command_on_path(cmd: &str) -> bool {
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|dir| dir.join(cmd).is_file())
}

fn vipsthumbnail_available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| has_command_on_path("vipsthumbnail"))
}

fn default_generate_thumbnail(
    source_path: &Path,
    tmp_path: &Path,
    max_px: u32,
) -> GenerationOutcome {
    if is_video_path(source_path) {
        return generate_video_thumbnail(source_path, tmp_path, max_px);
    }
    if is_supported_image_path(source_path) {
        return generate_image_thumbnail(source_path, tmp_path, max_px);
    }
    GenerationOutcome::Skipped
}

fn safe_cli_input_path(path: &Path) -> PathBuf {
    if let Ok(canon) = fs::canonicalize(path) {
        return canon;
    }
    if path.is_relative() {
        Path::new(".").join(path)
    } else {
        path.to_path_buf()
    }
}

fn safe_cli_output_path(path: &Path) -> PathBuf {
    if path.is_relative() {
        Path::new(".").join(path)
    } else {
        path.to_path_buf()
    }
}

fn generate_video_thumbnail(source_path: &Path, tmp_path: &Path, max_px: u32) -> GenerationOutcome {
    let size_arg = max_px.to_string();
    let safe_source = safe_cli_input_path(source_path);
    let safe_tmp = safe_cli_output_path(tmp_path);
    let status = Command::new("timeout")
        .args(["-k", "5", "10", "ffmpegthumbnailer", "-i"])
        .arg(&safe_source)
        .arg("-o")
        .arg(&safe_tmp)
        .args(["-s", &size_arg, "-q", "8"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    match status {
        Ok(st) if st.success() => GenerationOutcome::Generated,
        Ok(st) => match st.code() {
            // 124 = timeout, 127 = ffmpegthumbnailer not found, 137 = SIGKILL from timeout
            Some(124 | 127 | 137) => GenerationOutcome::FailedTransient,
            _ => GenerationOutcome::FailedPermanent,
        },
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            // Fallback if `timeout` binary is unavailable: try `ffmpegthumbnailer` directly.
            match Command::new("ffmpegthumbnailer")
                .arg("-i")
                .arg(&safe_source)
                .arg("-o")
                .arg(&safe_tmp)
                .args(["-s", &size_arg, "-q", "8"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
            {
                Ok(st) if st.success() => GenerationOutcome::Generated,
                Ok(_) => GenerationOutcome::FailedPermanent,
                Err(_) => GenerationOutcome::Skipped,
            }
        }
        Err(_) => GenerationOutcome::FailedTransient,
    }
}

fn generate_image_thumbnail(source_path: &Path, tmp_path: &Path, max_px: u32) -> GenerationOutcome {
    if !vipsthumbnail_available() {
        return GenerationOutcome::Skipped;
    }
    let (width, height) = image_thumbnail_dimensions(max_px);
    let size_spec = format!("{width}x{height}");
    // Note: libvips 8.18's `vipsthumbnail` does NOT strip `--` (it treats `--` as a filename),
    // while bare `-foo.png` is parsed as GLib options. Canonicalizing (or prefixing `./`) ensures
    // positional inputs never begin with `-`, and all flags precede the positional argument.
    let safe_source = safe_cli_input_path(source_path);
    let safe_tmp = safe_cli_output_path(tmp_path);
    let out_spec = format!("{}[Q=82,strip]", safe_tmp.to_string_lossy());

    let status = Command::new("vipsthumbnail")
        .env("VIPS_CONCURRENCY", "1")
        .args([
            "--size",
            &size_spec,
            "--smartcrop=attention",
            "--path",
            &out_spec,
        ])
        .arg(&safe_source)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    match status {
        Ok(st) if st.success() => GenerationOutcome::Generated,
        _ => GenerationOutcome::Skipped,
    }
}
