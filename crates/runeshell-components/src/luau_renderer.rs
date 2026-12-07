//! Pure-Rust declarative [`ViewNode`] IR → Rune [`El`] + `strata-kit` renderer (`WI-03`/`WI-04`/`WI-06`).
//!
//! Lowers all 26 [`ViewNode`] variants and all 8 [`CanvasOp`] primitives from `runeshell-luau` into
//! native Rune elements styled with Strata [`Look`], [`crate::bar_chrome`], and [`crate::panel_ui`],
//! wiring interaction callbacks, touchpad wheel accumulation, floating tooltip hover/layout rects,
//! and `OverlayInput::Regions` hit regions without re-entering the Luau VM during layout/paint.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::f32::consts::PI;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
use std::thread;
use std::time::SystemTime;

use rune::el::{Phase, PointerPress, ScrollSpec};
use rune::{
    Align as RuneAlign, Beat, Color, Cursor, Cycle, Drag, Easing, Effect, El, Family, GesturePhase,
    GridTrack, Icon, Image, ImageCache, ImageLimits, Key, KeyEvent, LineCap, LoopSpec,
    Path as RunePath, Pixels, Sequence, Shadow, Shape, Spring, SpringPair, SurfaceFit, TextStyle,
    Transition, Tx, Vec2, WheelEvent, canvas, col, el, icon, row, spacer, text,
};
use runeshell_core::{BarEdge, LogicalRect, ShellAction, SurfaceContext, SurfaceHost};
use runeshell_luau::{
    ActionBinding, ActionRef, Align as NodeAlign, BarSlotKind as LuauBarSlotKind, ButtonVariant,
    CanvasOp, ChoiceOption, EffectSequencePreset, EffectSequenceSpec, ExtensionManager, FontWeight,
    IconSource, ImageAnchor, ImageFit, Justify, NodeProps, NodeStyle, ScrollAxis, SliderTick,
    SpringSpec, SurfaceEffectsRole, TextAlign, TransitionSpec, ViewNode,
};
use runeshell_services::{
    HyprlandBorder, ScrollBar, ScrollBarLook, SurfaceEffects, hyprland_border_overlay, scrollbar,
};
use serde_json::json;
use strata_kit::icons::{IconName, catppuccin, lucide};
use strata_kit::look::Look;

use crate::bar_chrome::{
    BarBackgroundMode, BarChromePalette, BarGlyph, BarIconButtonSpec, BarMetrics,
    BarSlotKind as ChromeBarSlotKind, NERD_FONT_FAMILY, OMARCHY_ICON_FONT_FAMILY,
    bar_icon_button_el, nerd_font_family, optical_glyph,
};
use crate::panel_ui::{
    MenuRowSpec, PanelStyle, SegmentOption, clamp_font_scale, menu_row_styled,
    normalize_slider_position, panel_hero_styled, panel_section_header_styled, panel_separator,
    readable_accent_ink, resolve_panel_card_border, resolve_panel_radius, resolve_pill_radius,
    scale_text_style, segmented_control_styled, toggle_switch_styled,
};

/// Default logical pixel delta per discrete detent step on high-resolution touchpads.
pub const DEFAULT_WHEEL_STEP_THRESHOLD: f32 = 24.0;
/// Maximum number of distinct dynamic font family strings cached in the bounded interner.
const MAX_INTERNED_FONT_FAMILIES: usize = 64;
/// Maximum number of failed local image fingerprints retained to avoid corrupt-file re-decode loops.
const MAX_FAILED_IMAGE_ENTRIES: usize = 256;
/// Strict default LRU handle cap for [`ScaledImagePool`] so departing wallpapers release RGBA/GPU memory.
pub const DEFAULT_SCALED_IMAGE_LRU_CAP: usize = 16;
/// Maximum logical point edge length requested for scaled raster decodes (further clamped to
/// [`MAX_SCALED_DECODE_PX`] physical pixels).
pub const MAX_SCALED_DECODE_PT: f32 = 768.0;
/// Hard physical pixel cap for scaled raster decodes (prevents 2× HiDPI `768pt` requests from
/// decoding to `1536px` RGBA + mipmaps on the heap).
pub const MAX_SCALED_DECODE_PX: u32 = 960;
const SCALED_IO_WORKERS: usize = 2;
const MAX_SCALED_IO_QUEUE: usize = 128;

/// Returns a process-wide lazily initialized fallback [`ImageCache`].
///
/// Using a shared fallback avoids spawning fresh `"rune-images"` decoder threads per render or
/// surface construction. Live daemon surfaces should prefer [`create_image_cache`] wired to the
/// host's redraw trigger so completed decodes and corrupt-file fallbacks request a redraw promptly.
#[must_use]
pub fn default_image_cache() -> Arc<ImageCache> {
    static FALLBACK_CACHE: OnceLock<Arc<ImageCache>> = OnceLock::new();
    Arc::clone(FALLBACK_CACHE.get_or_init(|| Arc::new(ImageCache::new(Arc::new(|| {})))))
}

type RedrawWaker = Arc<dyn Fn() + Send + Sync>;

/// Creates a shared [`ImageCache`] whose waker invokes `on_ready` whenever an image decode
/// finishes (succeeding or failing).
#[must_use]
pub fn create_image_cache(on_ready: impl Fn() + Send + Sync + 'static) -> Arc<ImageCache> {
    let waker: RedrawWaker = Arc::new(on_ready);
    let cache = Arc::new(ImageCache::new(Arc::clone(&waker)));
    register_image_cache_waker(&cache, waker);
    cache
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FailedImageFingerprint {
    len: u64,
    modified: Option<SystemTime>,
}

fn failed_image_cache() -> &'static Mutex<HashMap<PathBuf, FailedImageFingerprint>> {
    static FAILED_IMAGES: OnceLock<Mutex<HashMap<PathBuf, FailedImageFingerprint>>> =
        OnceLock::new();
    FAILED_IMAGES.get_or_init(|| Mutex::new(HashMap::new()))
}

fn image_file_key_and_fingerprint(path: &Path) -> Option<(PathBuf, FailedImageFingerprint)> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let key = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    Some((
        key,
        FailedImageFingerprint {
            len: meta.len(),
            modified: meta.modified().ok(),
        },
    ))
}

fn is_known_failed_image(key: &Path, fp: FailedImageFingerprint) -> bool {
    let mut cache = failed_image_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    match cache.get(key).copied() {
        Some(cached) if cached == fp => true,
        Some(_) => {
            cache.remove(key);
            false
        }
        None => false,
    }
}

fn record_failed_image(key: PathBuf, fp: FailedImageFingerprint) {
    let mut cache = failed_image_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !cache.contains_key(&key) && cache.len() >= MAX_FAILED_IMAGE_ENTRIES {
        cache.clear();
    }
    cache.insert(key, fp);
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ScaledImageKey {
    canonical_path: PathBuf,
    len: u64,
    modified: Option<SystemTime>,
    max_px: u32,
}

struct ScaledLruEntry {
    image: Image,
    last_used_seq: u64,
}

struct ScaledImagePoolInner {
    capacity: usize,
    seq: u64,
    generation: u64,
    entries: HashMap<ScaledImageKey, ScaledLruEntry>,
    in_flight: HashSet<ScaledImageKey>,
}

/// Lookup outcome returned by [`ScaledImagePool::request`].
pub enum ScaledImageStatus {
    /// Scaled image handle is present in the LRU and ready to attach to a Rune element.
    Ready(Image),
    /// Encoded file bytes are currently being read off the UI thread.
    Pending,
    /// File is missing, unreadable, or failed image decoding.
    Failed,
}

struct ScaledIoJob {
    pool: Weak<Mutex<ScaledImagePoolInner>>,
    cache: Arc<ImageCache>,
    waker: Option<RedrawWaker>,
    path: PathBuf,
    canonical_key: PathBuf,
    fp: FailedImageFingerprint,
    key: ScaledImageKey,
    generation: u64,
}

struct ScaledIoQueue {
    pending: Mutex<VecDeque<ScaledIoJob>>,
    condvar: Condvar,
}

fn scaled_io_queue() -> &'static Arc<ScaledIoQueue> {
    static QUEUE: OnceLock<Arc<ScaledIoQueue>> = OnceLock::new();
    QUEUE.get_or_init(|| {
        let queue = Arc::new(ScaledIoQueue {
            pending: Mutex::new(VecDeque::new()),
            condvar: Condvar::new(),
        });
        for idx in 0..SCALED_IO_WORKERS {
            let q = Arc::clone(&queue);
            let _ = thread::Builder::new()
                .name(format!("runeshell-imgio-{idx}"))
                .spawn(move || scaled_io_worker_loop(&q));
        }
        queue
    })
}

fn scaled_io_worker_loop(queue: &ScaledIoQueue) {
    // Allow decoding up to 8K 16:9 wallpapers (7680x4320 ~= 33.2M px, ~133 MiB) before
    // downsampling to `decode_max_pt * scale`, while still rejecting extreme decompression bombs.
    const PREVIEW_LIMITS: ImageLimits = ImageLimits::new()
        .with_max_side(8192)
        .with_max_pixels(36_000_000)
        .with_max_alloc(160 * 1024 * 1024);

    loop {
        let job = {
            let mut pending = queue
                .pending
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            while pending.is_empty() {
                pending = queue
                    .condvar
                    .wait(pending)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
            pending.pop_front()
        };
        let Some(job) = job else {
            continue;
        };
        let Some(pool) = job.pool.upgrade() else {
            continue;
        };
        if pool
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .generation
            != job.generation
        {
            continue;
        }

        let bytes = match std::fs::read(&job.path) {
            Ok(bytes) => bytes,
            Err(_) => {
                let still_current = {
                    let mut state = pool
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if state.generation == job.generation {
                        state.in_flight.remove(&job.key);
                        true
                    } else {
                        false
                    }
                };
                if still_current {
                    record_failed_image(job.canonical_key, job.fp);
                    if let Some(waker) = &job.waker {
                        waker();
                    }
                }
                continue;
            }
        };

        // Hold the pool mutex across `load_scaled_with_limits` + LRU insertion (microseconds;
        // `load_scaled_with_limits` only hashes bytes and enqueues onto Rune's decoder thread,
        // never invoking the waker synchronously) so a wakeup on fast decode failure can never
        // observe `Pending` before the handle is stored in the LRU.
        let already_resolved = {
            let mut state = pool
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if state.generation != job.generation {
                continue;
            }
            let img = job.cache.load_scaled_with_limits(
                bytes,
                job.key.max_px as f32,
                1.0,
                PREVIEW_LIMITS,
            );
            let resolved = img.size().is_some() || img.error().is_some();
            state.seq = state.seq.wrapping_add(1);
            let seq = state.seq;
            state.entries.insert(
                job.key.clone(),
                ScaledLruEntry {
                    image: img,
                    last_used_seq: seq,
                },
            );
            state.in_flight.remove(&job.key);
            evict_lru_to_capacity(&mut state);
            resolved
        };
        // If `ImageCache` returned an already-resolved handle (e.g. duplicate bytes at another
        // path, or an LRU-evicted entry whose `Image` handle is still alive elsewhere), Rune's
        // decoder does not re-fire its waker, so wake the UI after releasing the pool mutex.
        if already_resolved && let Some(waker) = &job.waker {
            waker();
        }
    }
}

fn evict_lru_to_capacity(state: &mut ScaledImagePoolInner) {
    while state.entries.len() > state.capacity {
        let oldest_key = state
            .entries
            .iter()
            .min_by_key(|(_, entry)| entry.last_used_seq)
            .map(|(k, _)| k.clone());
        let Some(key) = oldest_key else {
            break;
        };
        state.entries.remove(&key);
    }
}

/// Tier-3 bounded LRU pool reading raster image bytes off the Rune UI thread and decoding them
/// downscaled via [`ImageCache::load_scaled_with_limits`].
///
/// Retaining at most `capacity` (default [`DEFAULT_SCALED_IMAGE_LRU_CAP`] = 16) active
/// [`rune::Image`] handles ensures departing wallpaper entries drop and allow [`ImageCache`]'s
/// `Weak` storage to release decoded RGBA + GPU atlas memory promptly.
pub struct ScaledImagePool {
    inner: Arc<Mutex<ScaledImagePoolInner>>,
}

impl Default for ScaledImagePool {
    fn default() -> Self {
        Self::new()
    }
}

impl ScaledImagePool {
    /// Creates a new [`ScaledImagePool`] with the default 16-entry LRU cap.
    #[must_use]
    pub fn new() -> Self {
        Self::with_capacity(DEFAULT_SCALED_IMAGE_LRU_CAP)
    }

    /// Creates a new [`ScaledImagePool`] with an explicit LRU capacity (minimum `1`).
    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            inner: Arc::new(Mutex::new(ScaledImagePoolInner {
                capacity: capacity.max(1),
                seq: 0,
                generation: 0,
                entries: HashMap::new(),
                in_flight: HashSet::new(),
            })),
        }
    }

    /// Returns the configured LRU handle limit.
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .capacity
    }

    /// Returns the number of currently retained [`rune::Image`] handles in the LRU.
    #[must_use]
    pub fn len(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entries
            .len()
    }

    /// Returns `true` when no [`rune::Image`] handles are currently retained.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Drops all retained [`rune::Image`] handles immediately and invalidates any in-flight jobs.
    pub fn clear(&self) {
        let mut state = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.generation = state.generation.wrapping_add(1);
        state.entries.clear();
        state.in_flight.clear();
    }

    /// Looks up a scaled raster handle for `path` at `(decode_max_pt, scale)` or enqueues a
    /// non-blocking background file read + `ImageCache::load_scaled_with_limits` decode.
    pub fn request(
        &self,
        cache: &Arc<ImageCache>,
        path: &Path,
        decode_max_pt: f32,
        scale: f32,
    ) -> ScaledImageStatus {
        let Some((canonical_key, fp)) = image_file_key_and_fingerprint(path) else {
            return ScaledImageStatus::Failed;
        };
        if is_known_failed_image(&canonical_key, fp) {
            return ScaledImageStatus::Failed;
        }
        let safe_pt = if decode_max_pt.is_finite() {
            decode_max_pt.clamp(1.0, MAX_SCALED_DECODE_PT)
        } else {
            MAX_SCALED_DECODE_PT
        };
        let safe_scale = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
        let max_px = (safe_pt * safe_scale)
            .ceil()
            .clamp(1.0, MAX_SCALED_DECODE_PX as f32) as u32;
        let key = ScaledImageKey {
            canonical_path: canonical_key.clone(),
            len: fp.len,
            modified: fp.modified,
            max_px,
        };

        let mut failed_decode = false;
        let outcome = {
            let mut state = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(entry) = state.entries.get_mut(&key) {
                if entry.image.error().is_some() {
                    state.entries.remove(&key);
                    failed_decode = true;
                    ScaledImageStatus::Failed
                } else {
                    let img = entry.image.clone();
                    state.seq = state.seq.wrapping_add(1);
                    let seq = state.seq;
                    if let Some(slot) = state.entries.get_mut(&key) {
                        slot.last_used_seq = seq;
                    }
                    ScaledImageStatus::Ready(img)
                }
            } else if state.in_flight.contains(&key) {
                ScaledImageStatus::Pending
            } else {
                state.in_flight.insert(key.clone());
                let generation = state.generation;
                let job = ScaledIoJob {
                    pool: Arc::downgrade(&self.inner),
                    cache: Arc::clone(cache),
                    waker: waker_for_image_cache(cache),
                    path: path.to_path_buf(),
                    canonical_key: canonical_key.clone(),
                    fp,
                    key: key.clone(),
                    generation,
                };
                drop(state);
                let queue = scaled_io_queue();
                {
                    let mut pending = queue
                        .pending
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    pending.push_front(job);
                    while pending.len() > MAX_SCALED_IO_QUEUE {
                        if let Some(evicted) = pending.pop_back()
                            && let Some(evicted_pool) = evicted.pool.upgrade()
                        {
                            let mut evicted_state = evicted_pool
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            if evicted_state.generation == evicted.generation {
                                evicted_state.in_flight.remove(&evicted.key);
                            }
                        }
                    }
                }
                queue.condvar.notify_one();
                return ScaledImageStatus::Pending;
            }
        };

        if failed_decode {
            record_failed_image(canonical_key, fp);
        }
        outcome
    }
}

struct CachePoolEntry {
    cache: Weak<ImageCache>,
    pool: Arc<ScaledImagePool>,
    waker: Option<RedrawWaker>,
}

fn cache_pool_registry() -> &'static Mutex<Vec<CachePoolEntry>> {
    static POOLS: OnceLock<Mutex<Vec<CachePoolEntry>>> = OnceLock::new();
    POOLS.get_or_init(|| Mutex::new(Vec::new()))
}

fn register_image_cache_waker(cache: &Arc<ImageCache>, waker: RedrawWaker) {
    let mut guard = cache_pool_registry()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.retain(|entry| entry.cache.strong_count() > 0);
    for entry in guard.iter_mut() {
        if let Some(existing) = entry.cache.upgrade()
            && Arc::ptr_eq(&existing, cache)
        {
            entry.waker = Some(waker);
            return;
        }
    }
    guard.push(CachePoolEntry {
        cache: Arc::downgrade(cache),
        pool: Arc::new(ScaledImagePool::new()),
        waker: Some(waker),
    });
}

pub(crate) fn waker_for_image_cache(cache: &Arc<ImageCache>) -> Option<RedrawWaker> {
    let mut guard = cache_pool_registry()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.retain(|entry| entry.cache.strong_count() > 0);
    for entry in guard.iter() {
        if let Some(existing) = entry.cache.upgrade()
            && Arc::ptr_eq(&existing, cache)
        {
            return entry.waker.clone();
        }
    }
    None
}

/// Returns the persistent [`ScaledImagePool`] associated with `cache`, pruning dropped caches.
#[must_use]
pub fn scaled_image_pool_for_cache(cache: &Arc<ImageCache>) -> Arc<ScaledImagePool> {
    let mut guard = cache_pool_registry()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.retain(|entry| entry.cache.strong_count() > 0);
    for entry in guard.iter() {
        if let Some(existing) = entry.cache.upgrade()
            && Arc::ptr_eq(&existing, cache)
        {
            return Arc::clone(&entry.pool);
        }
    }
    let pool = Arc::new(ScaledImagePool::new());
    guard.push(CachePoolEntry {
        cache: Arc::downgrade(cache),
        pool: Arc::clone(&pool),
        waker: None,
    });
    pool
}

fn is_svg_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("svg") || ext.eq_ignore_ascii_case("svgz"))
}

fn decode_hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn percent_decode_utf8(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (
                decode_hex_nibble(bytes[i + 1]),
                decode_hex_nibble(bytes[i + 2]),
            )
        {
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Resolves a local image source string (plain filesystem path or RFC 8089 `file://` /
/// `file://localhost/` URI with `%XX` UTF-8 percent-encoding) into a local [`PathBuf`].
#[must_use]
pub fn resolve_local_image_path(source: &str) -> Option<PathBuf> {
    let trimmed = source.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed
        .as_bytes()
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"file://"))
    {
        let rest = &trimmed[7..];
        let uri_path = if rest.starts_with('/') {
            rest
        } else if rest.as_bytes().get(..10).is_some_and(|prefix| {
            prefix[..9].eq_ignore_ascii_case(b"localhost") && prefix[9] == b'/'
        }) {
            &rest[9..]
        } else {
            return None;
        };
        let path_part = uri_path.split(['?', '#']).next().unwrap_or(uri_path);
        let decoded = percent_decode_utf8(path_part)?;
        return (!decoded.is_empty()).then(|| PathBuf::from(decoded));
    }
    Some(PathBuf::from(trimmed))
}

/// Action dispatch & layout/tooltip callback sink for lowered Luau [`ViewNode`] trees.
pub trait LuauActionSink: Send + Sync + 'static {
    /// Dispatches a UI interaction callback to the extension's `on_action(state, handler, payload)`
    /// and triggers cross-surface redraw syncing.
    fn dispatch_action(&self, ext_id: &str, handler: &str, payload: serde_json::Value);

    /// Dispatches a high-frequency local gesture move (such as slider drag `Phase::Move`) where
    /// Rune already commits the active surface on the current frame, avoiding cross-surface redraw
    /// storms across unaffected bar/HUD/background surfaces.
    fn dispatch_action_local(&self, ext_id: &str, handler: &str, payload: serde_json::Value) {
        self.dispatch_action(ext_id, handler, payload);
    }

    /// Reports a node's layout rectangle captured via `El::on_layout`.
    fn on_layout(&self, _ext_id: &str, _node_key: &str, _rect: LogicalRect) {}

    /// Reports pointer hover transitions on a node carrying a `tooltip` string.
    fn on_tooltip_hover(
        &self,
        _ext_id: &str,
        _node_key: &str,
        _tooltip: &str,
        _hovered: bool,
        _rect: Option<LogicalRect>,
    ) {
    }
}

/// No-op [`LuauActionSink`] useful for static renders and headless tests.
#[derive(Debug, Default)]
pub struct NoopActionSink;

impl LuauActionSink for NoopActionSink {
    fn dispatch_action(&self, _ext_id: &str, _handler: &str, _payload: serde_json::Value) {}
}

/// Callback invoked after [`ExtensionActionSink`] dispatches an extension action.
pub type AfterActionHook = Arc<dyn Fn(&str, &str) + Send + Sync>;

/// Default [`LuauActionSink`] forwarding actions directly into a shared [`ExtensionManager`].
pub struct ExtensionActionSink {
    extensions: Arc<Mutex<ExtensionManager>>,
    on_after_action: Option<AfterActionHook>,
}

impl ExtensionActionSink {
    /// Creates an [`ExtensionActionSink`] backed by `extensions`.
    #[must_use]
    pub fn new(extensions: Arc<Mutex<ExtensionManager>>) -> Self {
        Self {
            extensions,
            on_after_action: None,
        }
    }

    /// Attaches an optional hook invoked after every dispatched action (e.g. to request a surface
    /// redraw).
    #[must_use]
    pub fn with_after_action(mut self, hook: impl Fn(&str, &str) + Send + Sync + 'static) -> Self {
        self.on_after_action = Some(Arc::new(hook));
        self
    }
}

impl LuauActionSink for ExtensionActionSink {
    fn dispatch_action(&self, ext_id: &str, handler: &str, payload: serde_json::Value) {
        self.dispatch_action_local(ext_id, handler, payload);
        if let Some(hook) = &self.on_after_action {
            hook(ext_id, handler);
        }
    }

    fn dispatch_action_local(&self, ext_id: &str, handler: &str, payload: serde_json::Value) {
        let result = {
            let mut mgr = self
                .extensions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            mgr.on_action(ext_id, handler, payload)
        };
        if let Err(err) = result {
            tracing::warn!(
                extension = %ext_id,
                handler = %handler,
                error = %err,
                "Luau extension on_action failed"
            );
        }
    }
}

/// Touchpad & discrete mouse wheel step accumulator for `ViewNode` `on_wheel` bindings.
///
/// Discrete notched scroll wheels emit immediate integer steps; high-resolution touchpads
/// accumulate sub-step pixel deltas until crossing `threshold` so bar widgets (workspaces,
/// brightness, calendar months, tray items) step cleanly without hypersensitive skipping.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WheelAccumulator {
    acc_x: f32,
    acc_y: f32,
    threshold: f32,
}

impl Default for WheelAccumulator {
    fn default() -> Self {
        Self::new(DEFAULT_WHEEL_STEP_THRESHOLD)
    }
}

impl WheelAccumulator {
    /// Creates a [`WheelAccumulator`] with a custom pixel threshold per detent step.
    #[must_use]
    pub fn new(threshold: f32) -> Self {
        let safe_threshold = if threshold.is_finite() && threshold > 0.0 {
            threshold
        } else {
            DEFAULT_WHEEL_STEP_THRESHOLD
        };
        Self {
            acc_x: 0.0,
            acc_y: 0.0,
            threshold: safe_threshold,
        }
    }

    /// Feeds a Rune [`WheelEvent`] and returns `(step_x, step_y)` discrete detent counts.
    pub fn push(&mut self, event: &WheelEvent) -> (i32, i32) {
        if !event.precise || event.notch {
            self.reset();
            let sx = discrete_step(event.dx);
            let sy = discrete_step(event.dy);
            return (sx, sy);
        }

        self.acc_x += event.dx;
        self.acc_y += event.dy;

        let sx = (self.acc_x / self.threshold).trunc() as i32;
        let sy = (self.acc_y / self.threshold).trunc() as i32;

        if sx != 0 {
            self.acc_x -= sx as f32 * self.threshold;
        }
        if sy != 0 {
            self.acc_y -= sy as f32 * self.threshold;
        }

        if event.phase == GesturePhase::Ended {
            self.reset();
        }

        (sx, sy)
    }

    /// Clears any residual fractional accumulation.
    pub fn reset(&mut self) {
        self.acc_x = 0.0;
        self.acc_y = 0.0;
    }
}

fn discrete_step(delta: f32) -> i32 {
    if !delta.is_finite() || delta.abs() < f32::EPSILON {
        0
    } else if delta > 0.0 {
        1
    } else {
        -1
    }
}

/// Rendering context passed to [`render_view_node`].
#[derive(Clone)]
pub struct RenderViewCtx {
    pub bar_edge: BarEdge,
    pub metrics: BarMetrics,
    pub active_popout_owner: Option<String>,
    pub monitor_name: Option<String>,
    pub monitor_global_id: Option<u32>,
    pub monitor_size: (f32, f32),
    pub scale: f32,
    /// Effective Hyprland / surface corner radius (`0.0` forces strict square corners).
    pub corner_radius: f32,
    pub reduce_motion: bool,
    /// Suppresses continuous ambient loops (marquees, pulsing indicators, repeating loops)
    /// when a surface is hidden or covered by fullscreen, without disabling normal motion springs.
    pub suppress_loops: bool,
    /// Shared per-node layout rect cache populated by `El::on_layout` for tooltip anchoring.
    pub layout_rects: Arc<Mutex<HashMap<String, LogicalRect>>>,
    /// Shared per-node touchpad wheel step accumulators.
    pub wheel_accum: Arc<Mutex<HashMap<String, WheelAccumulator>>>,
    /// Optional Rune image cache used to decode local image files / SVGs.
    pub image_cache: Option<Arc<ImageCache>>,
    /// Optional explicit Tier-3 [`ScaledImagePool`] (falls back to the persistent pool associated
    /// with `image_cache` when `None`).
    pub scaled_image_pool: Option<Arc<ScaledImagePool>>,
    /// Resolved host [`SurfaceEffects`] (panel border, glow, drop shadow) applied to nodes declaring
    /// `surface_effects = "panel" | "card"`.
    pub effects: Option<SurfaceEffects>,
    /// Full resolved Hyprland active border (including multi-stop angled gradients) when enabled.
    pub hyprland_border: Option<HyprlandBorder>,
    /// Default slider track width when no explicit `width` is specified in `NodeStyle`.
    pub default_slider_width: f32,
    /// Named slot injections (e.g. `"tray-drawer-slot"` populated from `bar.layout.tray`).
    pub slot_nodes: HashMap<String, Vec<(String, ViewNode)>>,
    /// Optional per-surface scrollbar pool identifier attaching Strata thin-expanding scrollbars
    /// to [`ViewNode::Scroll`] viewports rendered inside popout panels.
    pub scrollbar_pool_id: Option<u64>,
}

impl Default for RenderViewCtx {
    fn default() -> Self {
        Self {
            bar_edge: BarEdge::Top,
            metrics: BarMetrics::default(),
            active_popout_owner: None,
            monitor_name: None,
            monitor_global_id: None,
            monitor_size: (1920.0, 1080.0),
            scale: 1.0,
            corner_radius: 8.0,
            reduce_motion: false,
            suppress_loops: false,
            layout_rects: Arc::new(Mutex::new(HashMap::new())),
            wheel_accum: Arc::new(Mutex::new(HashMap::new())),
            image_cache: Some(default_image_cache()),
            scaled_image_pool: None,
            effects: None,
            hyprland_border: None,
            default_slider_width: 240.0,
            slot_nodes: HashMap::new(),
            scrollbar_pool_id: None,
        }
    }
}

#[derive(Default)]
struct ScrollBarPool {
    owner_id: Option<String>,
    bars: HashMap<String, ScrollBar>,
}

static NEXT_SCROLLBAR_POOL_ID: AtomicU64 = AtomicU64::new(1);

thread_local! {
    static SCROLLBAR_POOLS: RefCell<HashMap<u64, ScrollBarPool>> = RefCell::new(HashMap::new());
}

/// Allocates a unique scrollbar pool identifier for a [`crate::LuauPanelSurface`] instance.
#[must_use]
pub(crate) fn alloc_scrollbar_pool_id() -> u64 {
    NEXT_SCROLLBAR_POOL_ID.fetch_add(1, Ordering::Relaxed)
}

/// Synchronizes a surface's scrollbar pool to `active_owner`, releasing and clearing stale
/// [`ScrollBar`] handles whenever a panel closes or switches owners.
pub(crate) fn sync_scrollbar_pool_owner(pool_id: u64, active_owner: Option<&str>) {
    SCROLLBAR_POOLS.with(|pools| {
        let mut pools = pools.borrow_mut();
        match active_owner {
            None => {
                if let Some(pool) = pools.remove(&pool_id) {
                    for bar in pool.bars.values() {
                        bar.release();
                    }
                }
            }
            Some(owner) => {
                let pool = pools.entry(pool_id).or_default();
                if pool.owner_id.as_deref() != Some(owner) {
                    for bar in pool.bars.values() {
                        bar.release();
                    }
                    pool.bars.clear();
                    pool.owner_id = Some(owner.to_owned());
                }
            }
        }
    });
}

/// Releases and removes a surface's scrollbar pool when the surface is dropped.
pub(crate) fn drop_scrollbar_pool(pool_id: u64) {
    sync_scrollbar_pool_owner(pool_id, None);
}

fn scrollbar_for_key(pool_id: u64, key: &str) -> ScrollBar {
    SCROLLBAR_POOLS.with(|pools| {
        let mut pools = pools.borrow_mut();
        let pool = pools.entry(pool_id).or_default();
        pool.bars
            .entry(key.to_owned())
            .or_insert_with(ScrollBar::always)
            .clone()
    })
}

fn panel_scrollbar_look(ctx: &RenderViewCtx, look: &Look, horizontal: bool) -> ScrollBarLook {
    let mut bar_look = ScrollBarLook::from_strata_look(look)
        .with_insets(2.0, 2.0)
        .with_animations(!ctx.reduce_motion);
    bar_look.thumb_radius = ctx.effective_radius(bar_look.thumb_radius);
    bar_look.trough_radius = ctx.effective_radius(bar_look.trough_radius);
    if horizontal {
        bar_look = bar_look.horizontal();
    }
    bar_look
}

impl RenderViewCtx {
    /// Builds a [`RenderViewCtx`] synchronized to a live [`SurfaceContext`] backed by the shared
    /// lazily initialized fallback [`ImageCache`]. Long-lived daemon surfaces should prefer
    /// [`Self::from_surface_context_with_cache`] with a redraw-wired `Arc<ImageCache>`.
    #[must_use]
    pub fn from_surface_context(
        ctx: &SurfaceContext,
        bar_edge: BarEdge,
        metrics: BarMetrics,
        layout_rects: Arc<Mutex<HashMap<String, LogicalRect>>>,
        wheel_accum: Arc<Mutex<HashMap<String, WheelAccumulator>>>,
    ) -> Self {
        Self::from_surface_context_with_cache(
            ctx,
            bar_edge,
            metrics,
            layout_rects,
            wheel_accum,
            default_image_cache(),
        )
    }

    /// Builds a [`RenderViewCtx`] synchronized to a live [`SurfaceContext`] backed by a persistent
    /// [`ImageCache`].
    #[must_use]
    pub fn from_surface_context_with_cache(
        ctx: &SurfaceContext,
        bar_edge: BarEdge,
        metrics: BarMetrics,
        layout_rects: Arc<Mutex<HashMap<String, LogicalRect>>>,
        wheel_accum: Arc<Mutex<HashMap<String, WheelAccumulator>>>,
        image_cache: Arc<ImageCache>,
    ) -> Self {
        let scale = ctx
            .monitor_name
            .as_deref()
            .and_then(|name| {
                ctx.snapshot
                    .hyprland
                    .monitors
                    .iter()
                    .find(|m| m.name == name)
                    .map(|m| m.scale)
            })
            .filter(|s| s.is_finite() && *s > 0.0)
            .unwrap_or(1.0);
        let corner_radius = if ctx.snapshot.geometry.corner_radius.is_finite() {
            ctx.snapshot.geometry.corner_radius.max(0.0)
        } else {
            0.0
        };

        Self {
            bar_edge,
            metrics,
            active_popout_owner: ctx.active_popout_owner.clone(),
            monitor_name: ctx.monitor_name.clone(),
            monitor_global_id: ctx.monitor_global_id,
            monitor_size: (ctx.monitor_width(), ctx.monitor_height()),
            scale,
            corner_radius,
            reduce_motion: !ctx.snapshot.geometry.animations_enabled,
            suppress_loops: false,
            layout_rects,
            wheel_accum,
            image_cache: Some(image_cache),
            scaled_image_pool: None,
            effects: Some(ctx.snapshot.theme.effects),
            hyprland_border: ctx.snapshot.theme.hyprland_border.clone(),
            default_slider_width: 260.0,
            slot_nodes: HashMap::new(),
            scrollbar_pool_id: None,
        }
    }

    /// Replaces the [`ImageCache`] attached to this render context.
    #[must_use]
    pub fn with_image_cache(mut self, image_cache: Arc<ImageCache>) -> Self {
        self.image_cache = Some(image_cache);
        self
    }

    /// Attaches an explicit [`ScaledImagePool`] to this render context.
    #[must_use]
    pub fn with_scaled_image_pool(mut self, pool: Arc<ScaledImagePool>) -> Self {
        self.scaled_image_pool = Some(pool);
        self
    }

    /// Attaches explicit [`SurfaceEffects`] to this render context.
    #[must_use]
    pub const fn with_surface_effects(mut self, effects: SurfaceEffects) -> Self {
        self.effects = Some(effects);
        self
    }

    /// Attaches an explicit [`HyprlandBorder`] to this render context.
    #[must_use]
    pub fn with_hyprland_border(mut self, border: Option<HyprlandBorder>) -> Self {
        self.hyprland_border = border;
        self
    }

    /// Returns the clamped typography scale factor (`[0.5, 2.5]`, defaulting to `1.0`).
    #[must_use]
    pub fn font_scale(&self) -> f32 {
        clamp_font_scale(self.metrics.font_scale)
    }

    /// Scales a base font size (in logical points) by [`Self::font_scale`].
    #[must_use]
    pub fn effective_font_size(&self, base_size: f32) -> f32 {
        let sz = if base_size.is_finite() && base_size > 0.0 {
            base_size
        } else {
            12.0
        };
        (sz * self.font_scale()).max(1.0)
    }

    /// Scales a Rune [`TextStyle`] by [`Self::font_scale`].
    #[must_use]
    pub fn scale_text_style(&self, style: TextStyle) -> TextStyle {
        scale_text_style(style, self.metrics.font_scale)
    }

    /// Resolves a requested corner radius against [`Self::corner_radius`].
    ///
    /// When `self.corner_radius <= 0.0` (e.g. Hyprland `decoration:rounding = 0`), returns `0.0`
    /// for strict square corners everywhere.
    #[must_use]
    pub fn effective_radius(&self, requested: f32) -> f32 {
        resolve_panel_radius(requested, self.corner_radius)
    }

    /// Resolves a pill/circular control radius (such as toggle tracks/knobs, slider tracks/thumbs,
    /// or progress rails) against [`Self::corner_radius`]. Returns `0.0` when `corner_radius <= 0.0`.
    #[must_use]
    pub fn effective_pill_radius(&self, pill_radius: f32) -> f32 {
        resolve_pill_radius(pill_radius, self.corner_radius)
    }

    /// Builds a [`PanelStyle`] matching this render context's `corner_radius` and `font_scale`.
    #[must_use]
    pub fn panel_style(&self) -> PanelStyle {
        PanelStyle {
            corner_radius: self.corner_radius,
            font_scale: self.font_scale(),
        }
    }
}

// ============================================================================
// Theme Color Tokens, Hex Parsing, Icons & Font Families
// ============================================================================

/// Parses CSS/Omarchy hex colors (`#rgb`, `#rgba`, `#rrggbb`, `#rrggbbaa`) into a Rune [`Color`].
#[must_use]
pub fn parse_hex_color(raw: &str) -> Option<Color> {
    let hex = raw.trim().strip_prefix('#')?;
    let bytes = hex.as_bytes();
    let parse_nibble = |b: u8| -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    };
    let parse_byte =
        |hi: u8, lo: u8| -> Option<u8> { Some((parse_nibble(hi)? << 4) | parse_nibble(lo)?) };

    let (r, g, b, a) = match bytes.len() {
        3 => (
            parse_nibble(bytes[0])? * 17,
            parse_nibble(bytes[1])? * 17,
            parse_nibble(bytes[2])? * 17,
            255,
        ),
        4 => (
            parse_nibble(bytes[0])? * 17,
            parse_nibble(bytes[1])? * 17,
            parse_nibble(bytes[2])? * 17,
            parse_nibble(bytes[3])? * 17,
        ),
        6 => (
            parse_byte(bytes[0], bytes[1])?,
            parse_byte(bytes[2], bytes[3])?,
            parse_byte(bytes[4], bytes[5])?,
            255,
        ),
        8 => (
            parse_byte(bytes[0], bytes[1])?,
            parse_byte(bytes[2], bytes[3])?,
            parse_byte(bytes[4], bytes[5])?,
            parse_byte(bytes[6], bytes[7])?,
        ),
        _ => return None,
    };

    Some(Color {
        r: f32::from(r) / 255.0,
        g: f32::from(g) / 255.0,
        b: f32::from(b) / 255.0,
        a: f32::from(a) / 255.0,
    })
}

/// Resolves a semantic RuneShell/Omarchy theme token (e.g. `"bar.bg"`, `"accent"`, `"urgent"`,
/// `"popup.border"`, `"surface.raised"`, `"transparent"`) or hex color (`#rgb`, `#rrggbb`,
/// `#rrggbbaa`) into a Rune [`Color`].
#[must_use]
pub fn resolve_color(token: &str, look: &Look) -> Option<Color> {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with('#') {
        return parse_hex_color(trimmed);
    }

    let kit = &look.kit;
    let c = &kit.c;
    match trimmed.to_ascii_lowercase().as_str() {
        "bar.bg" => Some(c.bg_base),
        "bar.fg" => Some(c.text_strong),
        "bar.active" => Some(c.bg_accent),
        "popup.bg" => Some(kit.alpha(c.bg_base, 0.96)),
        "popup.fg" => Some(c.text_base),
        "popup.border" => Some(c.border_base),
        "tooltip.bg" => Some(kit.alpha(c.bg_base, 0.96)),
        "tooltip.fg" => Some(c.text_base),
        "tooltip.border" => Some(c.border_base),
        "accent" => Some(c.bg_accent),
        "accent.bg" => Some(kit.alpha(c.bg_accent, 0.18)),
        "accent.fg" | "text.accent" => Some(c.text_accent),
        "urgent" | "danger" | "error" => Some(c.danger.fg),
        "urgent.bg" | "danger.bg" => Some(c.danger.bg),
        "warning" => Some(c.warning.fg),
        "success" => Some(c.success.fg),
        "info" => Some(c.info.fg),
        "fg" | "text" | "text.base" => Some(c.text_base),
        "text.strong" => Some(c.text_strong),
        "muted" | "text.muted" => Some(c.text_muted),
        "subtle" | "faint" | "text.faint" => Some(c.text_faint),
        "inverse" | "text.inverse" => Some(c.text_inverse),
        "bg.opaque" => Some(look.transparency.opaque(c.bg_base)),
        "surface" => Some(c.layer_01),
        "surface.opaque" => Some(look.transparency.opaque(c.layer_01)),
        "surface.raised" | "surface.card" | "surface.tile" => Some(look.fill.muted),
        "surface.deep" => Some(c.bg_deep),
        "border" => Some(c.border_base),
        "border.muted" => Some(c.border_muted),
        "border.strong" => Some(c.border_strong),
        "hover" => Some(c.hover),
        "pressed" => Some(c.pressed),
        "transparent" | "none" => Some(Color::TRANSPARENT),
        "white" => Some(Color::WHITE),
        "black" => Some(Color::BLACK),
        _ => parse_rgb_function(trimmed),
    }
}

fn parse_rgb_function(raw: &str) -> Option<Color> {
    let lower = raw.to_ascii_lowercase();
    let inner = lower
        .strip_prefix("rgba(")
        .or_else(|| lower.strip_prefix("rgb("))?
        .strip_suffix(')')?;
    let parts: Vec<f32> = inner
        .split(',')
        .map(|s| s.trim().parse::<f32>().ok().filter(|v| v.is_finite()))
        .collect::<Option<Vec<_>>>()?;
    match parts.as_slice() {
        [r, g, b] => Some(Color {
            r: (r / 255.0).clamp(0.0, 1.0),
            g: (g / 255.0).clamp(0.0, 1.0),
            b: (b / 255.0).clamp(0.0, 1.0),
            a: 1.0,
        }),
        [r, g, b, a] => Some(Color {
            r: (r / 255.0).clamp(0.0, 1.0),
            g: (g / 255.0).clamp(0.0, 1.0),
            b: (b / 255.0).clamp(0.0, 1.0),
            a: a.clamp(0.0, 1.0),
        }),
        _ => None,
    }
}

/// Resolves a named vector icon from `strata_kit::icons` (Lucide, Catppuccin, or active `Look`).
#[must_use]
pub fn resolve_named_icon(name: &str, look: &Look) -> Option<&'static Icon> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return None;
    }

    if let Some(rest) = trimmed.strip_prefix("catppuccin:") {
        return (catppuccin::SET.named)(rest)
            .or_else(|| find_icon_by_id(catppuccin::SET.icon, rest));
    }
    if let Some(rest) = trimmed.strip_prefix("lucide:") {
        return (lucide::SET.named)(rest).or_else(|| find_icon_by_id(lucide::SET.icon, rest));
    }

    look.icon_named(trimmed)
        .or_else(|| (lucide::SET.named)(trimmed))
        .or_else(|| (catppuccin::SET.named)(trimmed))
        .or_else(|| find_icon_by_id(lucide::SET.icon, trimmed))
}

fn find_icon_by_id(lookup: fn(IconName) -> &'static Icon, query: &str) -> Option<&'static Icon> {
    let normalized = query.trim().to_ascii_lowercase().replace('_', "-");
    IconName::ALL
        .iter()
        .copied()
        .find(|candidate| candidate.id().eq_ignore_ascii_case(&normalized))
        .map(lookup)
}

/// Resolves a runtime font family string to a Rune [`Family`] without unbounded leaking.
#[must_use]
pub fn resolve_font_family(name: &str) -> Family {
    let trimmed = name.trim();
    match trimmed {
        "" | "sans" | "system" | "default" => Family::Sans,
        "mono" | "monospace" => Family::Mono,
        "system-mono" => Family::SystemMono,
        OMARCHY_ICON_FONT_FAMILY => Family::Named(OMARCHY_ICON_FONT_FAMILY),
        NERD_FONT_FAMILY | "nerd" | "nerdfont" | "nerd-font" => Family::Named(nerd_font_family()),
        other => intern_font_family(other)
            .map(Family::Named)
            .unwrap_or(Family::Sans),
    }
}

fn intern_font_family(name: &str) -> Option<&'static str> {
    static INTERNED: OnceLock<Mutex<HashSet<&'static str>>> = OnceLock::new();
    let set_lock = INTERNED.get_or_init(|| Mutex::new(HashSet::new()));
    let mut set = set_lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(&existing) = set.get(name) {
        return Some(existing);
    }
    if set.len() >= MAX_INTERNED_FONT_FAMILIES {
        return None;
    }
    let leaked: &'static str = Box::leak(name.to_owned().into_boxed_str());
    set.insert(leaked);
    Some(leaked)
}

const fn font_weight_to_f32(weight: FontWeight) -> f32 {
    match weight {
        FontWeight::Thin => 100.0,
        FontWeight::Light => 300.0,
        FontWeight::Normal => 400.0,
        FontWeight::Medium => 500.0,
        FontWeight::SemiBold => 600.0,
        FontWeight::Bold => 700.0,
        FontWeight::ExtraBold => 800.0,
    }
}

// ============================================================================
// ============================================================================
// Native Rune Animation Presets & Pure Math Helpers (Marquee, Cycles, Slider)
// ============================================================================

const MARQUEE_DWELL_SECS: f64 = 1.5;

/// Quantized static piecewise dwell curves (`0.05..=0.40` in `0.05` steps) so `El::looping`
/// preserves the 1.5 s start-of-cycle dwell with zero heap allocation.
const MARQUEE_DWELL_CURVES: &[(f32, &[[f32; 2]])] = &[
    (0.05, &[[0.0, 0.0], [0.05, 0.0], [1.0, 1.0]]),
    (0.10, &[[0.0, 0.0], [0.10, 0.0], [1.0, 1.0]]),
    (0.15, &[[0.0, 0.0], [0.15, 0.0], [1.0, 1.0]]),
    (0.20, &[[0.0, 0.0], [0.20, 0.0], [1.0, 1.0]]),
    (0.25, &[[0.0, 0.0], [0.25, 0.0], [1.0, 1.0]]),
    (0.30, &[[0.0, 0.0], [0.30, 0.0], [1.0, 1.0]]),
    (0.35, &[[0.0, 0.0], [0.35, 0.0], [1.0, 1.0]]),
    (0.40, &[[0.0, 0.0], [0.40, 0.0], [1.0, 1.0]]),
];

const PROGRESS_PULSE_STOPS: &[(f32, f32)] = &[
    (0.0, 0.65),
    (0.25, 0.90),
    (0.5, 1.0),
    (0.75, 0.90),
    (1.0, 0.65),
];

const OPACITY_CYCLE_STOPS: &[(f32, &[(f32, f32)])] = &[
    (0.0, &[(0.0, 0.0), (0.5, 1.0), (1.0, 0.0)]),
    (0.1, &[(0.0, 0.1), (0.5, 1.0), (1.0, 0.1)]),
    (0.2, &[(0.0, 0.2), (0.5, 1.0), (1.0, 0.2)]),
    (0.3, &[(0.0, 0.3), (0.5, 1.0), (1.0, 0.3)]),
    (0.4, &[(0.0, 0.4), (0.5, 1.0), (1.0, 0.4)]),
    (0.5, &[(0.0, 0.5), (0.5, 1.0), (1.0, 0.5)]),
    (0.6, &[(0.0, 0.6), (0.5, 1.0), (1.0, 0.6)]),
    (0.7, &[(0.0, 0.7), (0.5, 1.0), (1.0, 0.7)]),
    (0.8, &[(0.0, 0.8), (0.5, 1.0), (1.0, 0.8)]),
    (0.9, &[(0.0, 0.9), (0.5, 1.0), (1.0, 0.9)]),
    (1.0, &[(0.0, 1.0), (1.0, 1.0)]),
];

const SHAKE_SMALL_EVEN: &[Beat] = &[
    Beat::new(0.0).translate(2.0, 0.0),
    Beat::new(0.03).translate(0.0, -2.0).easing(Easing::LINEAR),
    Beat::new(0.06).translate(-2.0, 0.0).easing(Easing::LINEAR),
    Beat::new(0.09).translate(0.0, 2.0).easing(Easing::LINEAR),
    Beat::new(0.12).translate(0.0, 0.0).easing(Easing::EASE_OUT),
];

const SHAKE_SMALL_ODD: &[Beat] = &[
    Beat::new(0.0).translate(-2.0, 0.0),
    Beat::new(0.03).translate(0.0, 2.0).easing(Easing::LINEAR),
    Beat::new(0.06).translate(2.0, 0.0).easing(Easing::LINEAR),
    Beat::new(0.09).translate(0.0, -2.0).easing(Easing::LINEAR),
    Beat::new(0.12).translate(0.0, 0.0).easing(Easing::EASE_OUT),
];

const SHAKE_MEDIUM_EVEN: &[Beat] = &[
    Beat::new(0.0).translate(3.2, 0.0),
    Beat::new(0.03).translate(0.0, -3.2).easing(Easing::LINEAR),
    Beat::new(0.06).translate(-3.2, 0.0).easing(Easing::LINEAR),
    Beat::new(0.09).translate(0.0, 3.2).easing(Easing::LINEAR),
    Beat::new(0.12).translate(0.0, 0.0).easing(Easing::EASE_OUT),
];

const SHAKE_MEDIUM_ODD: &[Beat] = &[
    Beat::new(0.0).translate(-3.2, 0.0),
    Beat::new(0.03).translate(0.0, 3.2).easing(Easing::LINEAR),
    Beat::new(0.06).translate(3.2, 0.0).easing(Easing::LINEAR),
    Beat::new(0.09).translate(0.0, -3.2).easing(Easing::LINEAR),
    Beat::new(0.12).translate(0.0, 0.0).easing(Easing::EASE_OUT),
];

const SHAKE_LARGE_EVEN: &[Beat] = &[
    Beat::new(0.0).translate(4.8, 0.0),
    Beat::new(0.03).translate(0.0, -4.8).easing(Easing::LINEAR),
    Beat::new(0.06).translate(-4.8, 0.0).easing(Easing::LINEAR),
    Beat::new(0.09).translate(0.0, 4.8).easing(Easing::LINEAR),
    Beat::new(0.12).translate(0.0, 0.0).easing(Easing::EASE_OUT),
];

const SHAKE_LARGE_ODD: &[Beat] = &[
    Beat::new(0.0).translate(-4.8, 0.0),
    Beat::new(0.03).translate(0.0, 4.8).easing(Easing::LINEAR),
    Beat::new(0.06).translate(4.8, 0.0).easing(Easing::LINEAR),
    Beat::new(0.09).translate(0.0, -4.8).easing(Easing::LINEAR),
    Beat::new(0.12).translate(0.0, 0.0).easing(Easing::EASE_OUT),
];

const JITTER_BEATS: &[Beat] = &[
    Beat::new(0.0).translate(0.0, 0.0),
    Beat::new(0.08).translate(1.5, -1.0).easing(Easing::LINEAR),
    Beat::new(0.16).translate(-1.2, 1.4).easing(Easing::LINEAR),
    Beat::new(0.24).translate(-1.5, -0.8).easing(Easing::LINEAR),
    Beat::new(0.32).translate(1.0, 1.5).easing(Easing::LINEAR),
    Beat::new(0.40).translate(0.0, 0.0).easing(Easing::LINEAR),
];

const POP_UP_EVEN: &[Beat] = &[
    Beat::new(0.0).opacity(1.0).scale(0.92).translate(0.0, 0.0),
    Beat::new(0.08)
        .opacity(1.0)
        .scale(1.08)
        .translate(0.0, -4.0)
        .easing(Easing::EASE_OUT),
    Beat::new(0.50)
        .opacity(0.0)
        .scale(1.0)
        .translate(0.0, -20.0)
        .easing(Easing::EASE_OUT),
];

const POP_UP_ODD: &[Beat] = &[
    Beat::new(0.0).opacity(1.0).scale(0.92).translate(0.0, 0.0),
    Beat::new(0.08)
        .opacity(1.0)
        .scale(1.08)
        .translate(0.0, -4.0)
        .easing(Easing::EASE_OUT),
    Beat::new(0.50)
        .opacity(0.0)
        .scale(1.0)
        .translate(0.0, -20.5)
        .easing(Easing::EASE_OUT),
];

/// Selects the closest quantized piecewise dwell curve (`0.05..=0.40` in `0.05` steps)
/// matching `dwell_frac`.
#[must_use]
pub fn select_marquee_dwell_curve(dwell_frac: f32) -> &'static [[f32; 2]] {
    let target = if dwell_frac.is_finite() {
        dwell_frac.clamp(0.05, 0.40)
    } else {
        0.20
    };
    let mut best = MARQUEE_DWELL_CURVES[0];
    let mut best_dist = (best.0 - target).abs();
    for &entry in &MARQUEE_DWELL_CURVES[1..] {
        let dist = (entry.0 - target).abs();
        if dist < best_dist {
            best = entry;
            best_dist = dist;
        }
    }
    best.1
}

/// Computes the native Rune [`LoopSpec`] for an actively scrolling [`ViewNode::Marquee`].
///
/// Returns `None` when fitting, paused, or under reduced motion so the caller omits `.looping(...)`
/// completely and the track rests cleanly at offset `0.0`.
#[must_use]
pub fn build_marquee_loop_spec(
    text_width: f32,
    max_width: f32,
    speed_px_per_sec: f32,
    paused: bool,
    gap: f32,
    reduce_motion: bool,
) -> Option<LoopSpec> {
    if paused || reduce_motion || !text_width.is_finite() || !max_width.is_finite() {
        return None;
    }
    if text_width <= max_width || max_width <= 0.0 {
        return None;
    }
    let speed = if speed_px_per_sec.is_finite() && speed_px_per_sec > 0.0 {
        speed_px_per_sec
    } else {
        28.0
    };
    let safe_gap = if gap.is_finite() { gap.max(8.0) } else { 28.0 };
    let track_w = 2.0 * text_width + safe_gap;
    let travel = text_width + safe_gap;
    let scroll_secs = f64::from(travel / speed);
    let period = MARQUEE_DWELL_SECS + scroll_secs;
    if !period.is_finite() || period <= 0.0 || !track_w.is_finite() || track_w <= 0.0 {
        return None;
    }
    let end_frac = -travel / track_w;
    let dwell_curve = select_marquee_dwell_curve((MARQUEE_DWELL_SECS / period) as f32);
    Some(
        LoopSpec::slide(period, [0.0, 0.0], [end_frac, 0.0]).easing(Easing::Piecewise(dwell_curve)),
    )
}

fn select_opacity_cycle_stops(low_ratio: f32) -> &'static [(f32, f32)] {
    let target = if low_ratio.is_finite() {
        low_ratio.clamp(0.0, 1.0)
    } else {
        0.5
    };
    let mut best = OPACITY_CYCLE_STOPS[0];
    let mut best_dist = (best.0 - target).abs();
    for &entry in &OPACITY_CYCLE_STOPS[1..] {
        let dist = (entry.0 - target).abs();
        if dist < best_dist {
            best = entry;
            best_dist = dist;
        }
    }
    best.1
}

fn build_effect_sequence(spec: EffectSequenceSpec) -> Option<Sequence> {
    let odd = spec.trigger.unwrap_or(0) % 2 == 1;
    match spec.preset {
        EffectSequencePreset::None => None,
        EffectSequencePreset::Shake => {
            let amp = spec
                .amplitude
                .filter(|a| a.is_finite())
                .unwrap_or(3.0)
                .clamp(0.0, 32.0);
            let beats = if amp <= 2.2 {
                if odd {
                    SHAKE_SMALL_ODD
                } else {
                    SHAKE_SMALL_EVEN
                }
            } else if amp <= 3.6 {
                if odd {
                    SHAKE_MEDIUM_ODD
                } else {
                    SHAKE_MEDIUM_EVEN
                }
            } else if odd {
                SHAKE_LARGE_ODD
            } else {
                SHAKE_LARGE_EVEN
            };
            Some(Sequence::new(beats).release())
        }
        EffectSequencePreset::Jitter => Some(Sequence::new(JITTER_BEATS).repeating().fps(30.0)),
        EffectSequencePreset::PopUp => {
            let beats = if odd { POP_UP_ODD } else { POP_UP_EVEN };
            Some(Sequence::new(beats))
        }
    }
}

/// Converts a normalized `0.0..=1.0` slider fraction into a clamped, optionally step-snapped value.
#[must_use]
pub fn snap_slider_value(fraction: f32, min: f64, max: f64, step: Option<f64>) -> f64 {
    if max <= min || !min.is_finite() || !max.is_finite() {
        return min;
    }
    let f = f64::from(fraction.clamp(0.0, 1.0));
    let raw = min + (max - min) * f;
    let snapped = match step {
        Some(s) if s.is_finite() && s > 0.0 => min + ((raw - min) / s).round() * s,
        _ => raw,
    };
    snapped.clamp(min, max)
}

fn slider_fraction(value: f64, min: f64, max: f64) -> f32 {
    if max <= min || !value.is_finite() || !min.is_finite() || !max.is_finite() {
        return 0.0;
    }
    ((value - min) / (max - min)).clamp(0.0, 1.0) as f32
}

fn format_numeric_value(value: f64, step: Option<f64>, unit: Option<&str>) -> String {
    let decimals = match step {
        Some(s) if s > 0.0 && s < 1.0 => {
            if s < 0.1 {
                2
            } else {
                1
            }
        }
        _ if (value - value.round()).abs() > 1e-4 => 1,
        _ => 0,
    };
    let formatted = format!("{value:.decimals$}");
    match unit {
        Some(u) if !u.is_empty() => format!("{formatted}{u}"),
        _ => formatted,
    }
}

// ============================================================================
// 2D Vector Canvas Lowering (8 CanvasOp Primitives)
// ============================================================================

/// Lowers vector drawing operations (`Rect`, `Circle`, `Arc`, `Line`, `Polyline`, `Polygon`) into
/// a Rune [`Shape`] sized to `view_box(width, height)`.
#[must_use]
pub fn build_canvas_shape(width: f32, height: f32, ops: &[CanvasOp], look: &Look) -> Shape {
    build_canvas_shape_with_corner_radius(width, height, ops, look, 100.0)
}

fn build_canvas_shape_with_corner_radius(
    width: f32,
    height: f32,
    ops: &[CanvasOp],
    look: &Look,
    corner_radius: f32,
) -> Shape {
    let w = if width.is_finite() {
        width.max(1.0)
    } else {
        1.0
    };
    let h = if height.is_finite() {
        height.max(1.0)
    } else {
        1.0
    };
    let mut shape = Shape::new().view_box(w, h);
    let default_fg = look.kit.c.text_strong;

    for op in ops {
        match op {
            CanvasOp::Rect {
                x,
                y,
                width: rw,
                height: rh,
                fill,
                stroke,
                stroke_width,
                radius,
            } => {
                if !x.is_finite()
                    || !y.is_finite()
                    || !rw.is_finite()
                    || !rh.is_finite()
                    || *rw <= 0.0
                    || *rh <= 0.0
                {
                    continue;
                }
                let r = resolve_panel_radius(
                    radius.filter(|v| v.is_finite()).unwrap_or(0.0).max(0.0),
                    corner_radius,
                );
                if let Some(fill_tok) = fill
                    && let Some(c) = resolve_color(fill_tok, look)
                {
                    shape = if r > 0.0 {
                        shape.rounded_rect([*x, *y, *rw, *rh], r, c)
                    } else {
                        shape.rect([*x, *y, *rw, *rh], c)
                    };
                }
                if let Some(stroke_tok) = stroke
                    && let Some(c) = resolve_color(stroke_tok, look)
                {
                    let sw = stroke_width
                        .filter(|v| v.is_finite())
                        .unwrap_or(1.0)
                        .max(0.5);
                    let pts = rect_outline_points(*x, *y, *rw, *rh, r);
                    shape = shape.stroke_with(pts, true, sw, LineCap::Butt, c);
                }
            }
            CanvasOp::Circle {
                cx,
                cy,
                radius,
                fill,
                stroke,
                stroke_width,
            } => {
                let pts = sample_circle_points(*cx, *cy, *radius);
                if pts.is_empty() {
                    continue;
                }
                if let Some(fill_tok) = fill
                    && let Some(c) = resolve_color(fill_tok, look)
                {
                    shape = shape.fill(pts.clone(), c);
                }
                if let Some(stroke_tok) = stroke
                    && let Some(c) = resolve_color(stroke_tok, look)
                {
                    let sw = stroke_width
                        .filter(|v| v.is_finite())
                        .unwrap_or(1.0)
                        .max(0.5);
                    shape = shape.stroke_with(pts, true, sw, LineCap::Round, c);
                }
            }
            CanvasOp::Arc {
                cx,
                cy,
                radius,
                start_angle,
                end_angle,
                fill,
                stroke,
                stroke_width,
            } => {
                let arc_pts = sample_arc_points(*cx, *cy, *radius, *start_angle, *end_angle);
                if arc_pts.len() < 2 {
                    continue;
                }
                if let Some(fill_tok) = fill
                    && let Some(c) = resolve_color(fill_tok, look)
                {
                    let mut wedge = Vec::with_capacity(arc_pts.len() + 1);
                    wedge.push([*cx, *cy]);
                    wedge.extend_from_slice(&arc_pts);
                    shape = shape.fill(wedge, c);
                }
                if let Some(stroke_tok) = stroke
                    && let Some(c) = resolve_color(stroke_tok, look)
                {
                    let sw = stroke_width
                        .filter(|v| v.is_finite())
                        .unwrap_or(1.0)
                        .max(0.5);
                    shape = shape.stroke_with(arc_pts, false, sw, LineCap::Round, c);
                }
            }
            CanvasOp::Line {
                x1,
                y1,
                x2,
                y2,
                stroke,
                stroke_width,
            } => {
                if !x1.is_finite() || !y1.is_finite() || !x2.is_finite() || !y2.is_finite() {
                    continue;
                }
                let c = resolve_color(stroke, look).unwrap_or(default_fg);
                let sw = stroke_width
                    .filter(|v| v.is_finite())
                    .unwrap_or(1.0)
                    .max(0.5);
                shape = shape.line([*x1, *y1], [*x2, *y2], sw, LineCap::Round, c);
            }
            CanvasOp::Polyline {
                points,
                stroke,
                stroke_width,
                closed,
            } => {
                let pts: Vec<[f32; 2]> = points
                    .iter()
                    .filter(|p| p.x.is_finite() && p.y.is_finite())
                    .map(|p| [p.x, p.y])
                    .collect();
                if pts.len() < 2 {
                    continue;
                }
                let c = resolve_color(stroke, look).unwrap_or(default_fg);
                let sw = stroke_width
                    .filter(|v| v.is_finite())
                    .unwrap_or(1.0)
                    .max(0.5);
                shape = shape.stroke_with(pts, *closed, sw, LineCap::Round, c);
            }
            CanvasOp::Polygon {
                points,
                fill,
                stroke,
                stroke_width,
            } => {
                let pts: Vec<[f32; 2]> = points
                    .iter()
                    .filter(|p| p.x.is_finite() && p.y.is_finite())
                    .map(|p| [p.x, p.y])
                    .collect();
                if pts.len() < 3 {
                    continue;
                }
                if let Some(fill_tok) = fill
                    && let Some(c) = resolve_color(fill_tok, look)
                {
                    shape = shape.fill(pts.clone(), c);
                }
                if let Some(stroke_tok) = stroke
                    && let Some(c) = resolve_color(stroke_tok, look)
                {
                    let sw = stroke_width
                        .filter(|v| v.is_finite())
                        .unwrap_or(1.0)
                        .max(0.5);
                    shape = shape.stroke_with(pts, true, sw, LineCap::Round, c);
                }
            }
            // Text and Pixels are lowered as positioned overlay elements inside the Canvas box.
            CanvasOp::Text { .. } | CanvasOp::Pixels { .. } => {}
        }
    }

    shape
}

/// Painter's-order layer partition produced from a [`ViewNode::Canvas`] op stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CanvasLayerKind {
    /// Contiguous slice `ops[start..end]` of vector drawing ops batched into one Rune `Shape`.
    VectorBatch { start: usize, end: usize },
    /// Positioned text overlay at `ops[index]`.
    Text(usize),
    /// Positioned RGBA pixel grid overlay at `ops[index]`.
    Pixels(usize),
}

/// Partitions `ops` in declaration order into contiguous vector batches interleaved with `Text`
/// and `Pixels` overlay items so painter's order is preserved faithfully.
#[must_use]
pub fn partition_canvas_layers(ops: &[CanvasOp]) -> Vec<CanvasLayerKind> {
    let mut layers = Vec::new();
    let mut batch_start: Option<usize> = None;

    for (idx, op) in ops.iter().enumerate() {
        match op {
            CanvasOp::Text { .. } => {
                if let Some(start) = batch_start.take() {
                    layers.push(CanvasLayerKind::VectorBatch { start, end: idx });
                }
                layers.push(CanvasLayerKind::Text(idx));
            }
            CanvasOp::Pixels { .. } => {
                if let Some(start) = batch_start.take() {
                    layers.push(CanvasLayerKind::VectorBatch { start, end: idx });
                }
                layers.push(CanvasLayerKind::Pixels(idx));
            }
            _ => {
                if batch_start.is_none() {
                    batch_start = Some(idx);
                }
            }
        }
    }

    if let Some(start) = batch_start {
        layers.push(CanvasLayerKind::VectorBatch {
            start,
            end: ops.len(),
        });
    }

    layers
}

fn rect_outline_points(x: f32, y: f32, w: f32, h: f32, radius: f32) -> Vec<[f32; 2]> {
    let r = radius.min(w * 0.5).min(h * 0.5);
    if r <= 0.5 {
        return vec![[x, y], [x + w, y], [x + w, y + h], [x, y + h]];
    }
    let mut pts = Vec::with_capacity(20);
    let corners = [
        (x + w - r, y + r, -PI * 0.5, 0.0),
        (x + w - r, y + h - r, 0.0, PI * 0.5),
        (x + r, y + h - r, PI * 0.5, PI),
        (x + r, y + r, PI, PI * 1.5),
    ];
    for (cx, cy, a0, a1) in corners {
        pts.extend(sample_arc_points(cx, cy, r, a0, a1));
    }
    pts
}

fn sample_circle_points(cx: f32, cy: f32, radius: f32) -> Vec<[f32; 2]> {
    if !cx.is_finite() || !cy.is_finite() || !radius.is_finite() || radius <= 0.0 {
        return Vec::new();
    }
    let circumference = 2.0 * PI * radius;
    let steps = (circumference / 2.5).ceil().clamp(16.0, 96.0) as usize;
    let mut pts = Vec::with_capacity(steps);
    for i in 0..steps {
        let angle = (i as f32 / steps as f32) * 2.0 * PI;
        pts.push([cx + radius * angle.cos(), cy + radius * angle.sin()]);
    }
    pts
}

fn sample_arc_points(
    cx: f32,
    cy: f32,
    radius: f32,
    start_angle: f32,
    end_angle: f32,
) -> Vec<[f32; 2]> {
    if !cx.is_finite()
        || !cy.is_finite()
        || !radius.is_finite()
        || radius <= 0.0
        || !start_angle.is_finite()
        || !end_angle.is_finite()
    {
        return Vec::new();
    }
    let span = end_angle - start_angle;
    if !span.is_finite() {
        return Vec::new();
    }
    let arc_len = span.abs() * radius;
    if !arc_len.is_finite() {
        return Vec::new();
    }
    let steps = (arc_len / 2.5).ceil().clamp(4.0, 96.0) as usize;
    let mut pts = Vec::with_capacity(steps + 1);
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        let angle = start_angle + span * t;
        pts.push([cx + radius * angle.cos(), cy + radius * angle.sin()]);
    }
    pts
}

// ============================================================================
// Main ViewNode -> Rune El Renderer (All 26 Variants)
// ============================================================================

/// Lowers any Luau [`ViewNode`] IR tree into a Rune [`El`] styled with [`Look`] and wired to
/// `dispatch` ([`LuauActionSink`]).
#[must_use]
pub fn render_view_node(
    node: &ViewNode,
    ext_id: &str,
    ctx: &RenderViewCtx,
    look: &Look,
    dispatch: &Arc<dyn LuauActionSink>,
) -> El {
    render_node_at(node, ext_id, "0", ctx, look, dispatch)
}

fn render_node_at(
    node: &ViewNode,
    ext_id: &str,
    path: &str,
    ctx: &RenderViewCtx,
    look: &Look,
    dispatch: &Arc<dyn LuauActionSink>,
) -> El {
    let props = node_props(node);
    let node_key = stable_node_key(ext_id, path, props.events.key.as_deref());

    // Check if this container node is a named slot injection point (e.g. `omarchy.tray`'s
    // `"tray-drawer-slot"`). Clear `slot_nodes` on the child context so injected widgets carrying
    // the same key can never trigger infinite recursive re-injection.
    let is_slot_container = matches!(
        node,
        ViewNode::Row { .. }
            | ViewNode::Col { .. }
            | ViewNode::Stack { .. }
            | ViewNode::Scroll { .. }
            | ViewNode::Grid { .. }
            | ViewNode::Box { .. }
    );
    let injected_children: Vec<El> = if is_slot_container
        && let Some(entries) = props
            .events
            .key
            .as_deref()
            .and_then(|k| ctx.slot_nodes.get(k))
    {
        let mut child_ctx = ctx.clone();
        child_ctx.slot_nodes.clear();
        entries
            .iter()
            .enumerate()
            .map(|(idx, (child_ext_id, child_node))| {
                render_node_at(
                    child_node,
                    child_ext_id,
                    &format!("{path}.slot.{idx}"),
                    &child_ctx,
                    look,
                    dispatch,
                )
            })
            .collect()
    } else {
        Vec::new()
    };

    match node {
        // --- Layout (7 variants) ---
        ViewNode::Row { props, children } => {
            let mut rendered = render_ordered_children(children, ext_id, path, ctx, look, dispatch);
            rendered.extend(injected_children);
            let mut element = row().children(rendered);
            if props.style.width.is_none()
                && props.style.flex.is_none()
                && props.style.margin.is_none()
                && matches!(
                    props.style.justify,
                    Some(Justify::SpaceBetween | Justify::SpaceAround | Justify::SpaceEvenly)
                )
            {
                element = element.w_full().min_w(0.0);
            }
            finish_element(element, props, &node_key, ext_id, ctx, look, dispatch)
        }
        ViewNode::Col { props, children } => {
            let mut rendered = render_ordered_children(children, ext_id, path, ctx, look, dispatch);
            rendered.extend(injected_children);
            let element = col().children(rendered);
            finish_element(element, props, &node_key, ext_id, ctx, look, dispatch)
        }
        ViewNode::Stack { props, children } => {
            let mut ordered = render_ordered_children(children, ext_id, path, ctx, look, dispatch);
            ordered.extend(injected_children);
            let fixed_box = props.style.width.is_some() && props.style.height.is_some();
            let mut container = el();
            for (idx, child) in ordered.into_iter().enumerate() {
                let layer = if fixed_box || idx > 0 {
                    el().absolute(0.0, 0.0).w_full().h_full().child(child)
                } else {
                    child
                };
                container = container.child(layer);
            }
            finish_element(container, props, &node_key, ext_id, ctx, look, dispatch)
        }
        ViewNode::Spacer { props, flex } => {
            let base = if (*flex - 1.0).abs() < f32::EPSILON
                && props.style.width.is_none()
                && props.style.height.is_none()
            {
                spacer()
            } else {
                el().grow(flex.max(0.0))
            };
            finish_element(base, props, &node_key, ext_id, ctx, look, dispatch)
        }
        ViewNode::Scroll {
            props,
            axis,
            children,
        } => {
            let mut rendered = render_ordered_children(children, ext_id, path, ctx, look, dispatch);
            rendered.extend(injected_children);
            let container = match axis {
                ScrollAxis::Vertical => col().scroll(ScrollSpec::default()).children(rendered),
                ScrollAxis::Horizontal => row().scroll_x().children(rendered),
                ScrollAxis::Both => col().scroll_xy().children(rendered),
            };
            if let Some(pool_id) = ctx.scrollbar_pool_id {
                let mut inner_props = props.clone();
                let outer_margin = inner_props.style.margin.take();
                let flex = inner_props.style.flex;
                let has_explicit_width = inner_props.style.width.is_some();

                let mut viewport = container;
                if !has_explicit_width {
                    viewport = viewport.w_full();
                }
                if flex.is_some_and(|f| f > 0.0) {
                    viewport = viewport.min_h(0.0).min_w(0.0);
                }

                let mut bars: Vec<El> = Vec::new();
                match axis {
                    ScrollAxis::Vertical => {
                        let bar = scrollbar_for_key(pool_id, &node_key);
                        viewport = viewport.on_scroll_offset(bar.watch());
                        let bar_look = panel_scrollbar_look(ctx, look, false);
                        bars.push(
                            bar.build::<SurfaceHost>(
                                &format!("{node_key}-scrollbar"),
                                &node_key,
                                bar_look,
                            )
                            .wheel_scrolls(node_key.clone()),
                        );
                    }
                    ScrollAxis::Horizontal => {
                        let bar = scrollbar_for_key(pool_id, &format!("{node_key}:x"));
                        viewport = viewport.on_scroll_offset(bar.watch());
                        let bar_look = panel_scrollbar_look(ctx, look, true);
                        bars.push(
                            bar.build::<SurfaceHost>(
                                &format!("{node_key}-scrollbar-x"),
                                &node_key,
                                bar_look,
                            )
                            .wheel_scrolls(node_key.clone()),
                        );
                    }
                    ScrollAxis::Both => {
                        let v_bar = scrollbar_for_key(pool_id, &format!("{node_key}:y"));
                        let h_bar = scrollbar_for_key(pool_id, &format!("{node_key}:x"));
                        let v_watch = v_bar.clone();
                        let h_watch = h_bar.clone();
                        viewport = viewport.on_scroll_offset(move |pos| {
                            v_watch.follow(pos);
                            h_watch.follow(pos);
                        });
                        let v_look = panel_scrollbar_look(ctx, look, false);
                        let h_look = panel_scrollbar_look(ctx, look, true);
                        bars.push(
                            v_bar
                                .build::<SurfaceHost>(
                                    &format!("{node_key}-scrollbar"),
                                    &node_key,
                                    v_look,
                                )
                                .wheel_scrolls(node_key.clone()),
                        );
                        bars.push(
                            h_bar
                                .build::<SurfaceHost>(
                                    &format!("{node_key}-scrollbar-x"),
                                    &node_key,
                                    h_look,
                                )
                                .wheel_scrolls(node_key.clone()),
                        );
                    }
                }

                let viewport = finish_element(
                    viewport,
                    &inner_props,
                    &node_key,
                    ext_id,
                    ctx,
                    look,
                    dispatch,
                );

                let mut wrapper = col().key(format!("{node_key}-scroll-wrap")).min_h(0.0);
                if !has_explicit_width {
                    wrapper = wrapper.w_full();
                }
                if let Some(f) = flex
                    && f > 0.0
                {
                    wrapper = wrapper.grow(f).min_w(0.0);
                } else {
                    wrapper = wrapper.shrink();
                }
                if let Some(margin) = outer_margin {
                    if margin.top != 0.0 {
                        wrapper = wrapper.mt(margin.top);
                    }
                    if margin.right != 0.0 {
                        wrapper = wrapper.mr(margin.right);
                    }
                    if margin.bottom != 0.0 {
                        wrapper = wrapper.mb(margin.bottom);
                    }
                    if margin.left != 0.0 {
                        wrapper = wrapper.ml(margin.left);
                    }
                }
                wrapper = wrapper.child(viewport);
                for bar_el in bars {
                    wrapper = wrapper.child(scrollbar::anchor(0.0, 0.0, bar_el));
                }
                wrapper
            } else {
                finish_element(container, props, &node_key, ext_id, ctx, look, dispatch)
            }
        }
        ViewNode::Grid {
            props,
            columns,
            row_gap,
            col_gap,
            children,
        } => {
            let cols = (*columns).max(1) as usize;
            let r_gap = row_gap
                .or(props.style.gap)
                .filter(|g| g.is_finite() && *g >= 0.0)
                .unwrap_or(4.0);
            let c_gap = col_gap
                .or(props.style.gap)
                .filter(|g| g.is_finite() && *g >= 0.0)
                .unwrap_or(4.0);
            let mut rendered = render_ordered_children(children, ext_id, path, ctx, look, dispatch);
            rendered.extend(injected_children);
            let tracks = vec![GridTrack::new(0.0, 1.0); cols];
            let grid_el = el()
                .w_full()
                .min_w(0.0)
                .grid_columns(&tracks)
                .gaps(r_gap, c_gap)
                .children(rendered);
            let mut styled = apply_node_style(
                grid_el,
                &props.style,
                &node_key,
                ctx,
                look,
                true,
                true,
                true,
            );
            if row_gap.is_some() || col_gap.is_some() {
                styled = styled.gaps(r_gap, c_gap);
            }
            apply_action_binding(
                styled,
                &props.events,
                &node_key,
                ext_id,
                ctx,
                dispatch,
                ActionWireOptions::all(),
            )
        }
        ViewNode::Box { props, children } => {
            let mut rendered = render_ordered_children(children, ext_id, path, ctx, look, dispatch);
            rendered.extend(injected_children);
            let container = if rendered.len() > 1 {
                col().children(rendered)
            } else {
                el().children(rendered)
            };
            finish_element(container, props, &node_key, ext_id, ctx, look, dispatch)
        }

        // --- Bar & Display (6 variants) ---
        ViewNode::BarIconButton {
            props,
            glyph,
            svg,
            font_family,
            slot,
            active,
            opacity,
            color,
            label,
        } => {
            let element = render_bar_icon_button(
                props,
                glyph.as_deref(),
                svg.as_deref(),
                font_family.as_deref(),
                *slot,
                *active,
                *opacity,
                color.as_deref(),
                label.as_deref(),
                &node_key,
                ext_id,
                ctx,
                look,
            );
            let element = apply_node_style(
                element,
                &props.style,
                &node_key,
                ctx,
                look,
                true,
                true,
                true,
            );
            apply_action_binding(
                element,
                &props.events,
                &node_key,
                ext_id,
                ctx,
                dispatch,
                ActionWireOptions::all(),
            )
        }
        ViewNode::Text {
            props,
            text: content,
            align,
        } => {
            let element = render_text_node(props, content, *align, ctx, look);
            finish_element(element, props, &node_key, ext_id, ctx, look, dispatch)
        }
        ViewNode::Icon {
            props,
            source,
            size,
            font_family,
            color,
        } => {
            let element = render_icon_node(
                props,
                source,
                *size,
                font_family.as_deref(),
                color.as_deref(),
                ctx,
                look,
            );
            finish_element(element, props, &node_key, ext_id, ctx, look, dispatch)
        }
        ViewNode::Marquee {
            props,
            text: content,
            max_width,
            speed_px_per_sec,
            paused,
            gap,
        } => {
            let element = render_marquee_node(
                props,
                content,
                *max_width,
                *speed_px_per_sec,
                *paused,
                *gap,
                ctx,
                look,
            );
            finish_element(element, props, &node_key, ext_id, ctx, look, dispatch)
        }
        ViewNode::Image {
            props,
            source,
            width,
            height,
            symbolic_tint,
            fit,
            decode_width,
            decode_height,
            placeholder_bg,
            anchor,
        } => {
            let element = render_image_node(
                props,
                source,
                *width,
                *height,
                *symbolic_tint,
                *fit,
                *decode_width,
                *decode_height,
                placeholder_bg.as_deref(),
                *anchor,
                ctx,
                look,
            );
            finish_element(element, props, &node_key, ext_id, ctx, look, dispatch)
        }
        ViewNode::Dot {
            props,
            diameter,
            fill,
            border_color,
            border_width,
        } => {
            let d = diameter.max(1.0);
            let dot_fill = fill
                .as_deref()
                .or(props.style.bg.as_deref())
                .and_then(|tok| resolve_color(tok, look))
                .unwrap_or(look.kit.c.bg_accent);
            let mut dot = el().size(d, d).radius(d * 0.5).fill(dot_fill);
            let bw = border_width.or(props.style.border_width).unwrap_or(0.0);
            if bw > 0.0 || border_color.is_some() {
                let bc = border_color
                    .as_deref()
                    .or(props.style.border_color.as_deref())
                    .and_then(|tok| resolve_color(tok, look))
                    .unwrap_or(look.kit.c.border_base);
                dot = dot.border(if bw > 0.0 { bw } else { 1.0 }, bc);
            }
            let dot =
                apply_node_style(dot, &props.style, &node_key, ctx, look, false, false, false);
            apply_action_binding(
                dot,
                &props.events,
                &node_key,
                ext_id,
                ctx,
                dispatch,
                ActionWireOptions::all(),
            )
        }

        // --- Panel Controls (12 variants) ---
        ViewNode::Button {
            props,
            label,
            icon: icon_opt,
            variant,
            disabled,
            active,
        } => render_button_node(
            props,
            label,
            icon_opt.as_deref(),
            *variant,
            *disabled,
            *active,
            &node_key,
            ext_id,
            ctx,
            look,
            dispatch,
        ),
        ViewNode::Toggle {
            props,
            label,
            description,
            checked,
            disabled,
            on_change,
        } => render_toggle_node(
            props,
            label,
            description.as_deref(),
            *checked,
            *disabled,
            on_change.as_ref(),
            &node_key,
            ext_id,
            ctx,
            look,
            dispatch,
        ),
        ViewNode::Slider {
            props,
            label,
            min,
            max,
            step,
            value,
            unit,
            ticks,
            disabled,
            on_change,
            on_commit,
        } => render_slider_node(
            props,
            label.as_deref(),
            *min,
            *max,
            *step,
            *value,
            unit.as_deref(),
            ticks,
            *disabled,
            on_change.as_ref(),
            on_commit.as_ref(),
            &node_key,
            ext_id,
            ctx,
            look,
            dispatch,
        ),
        ViewNode::Dropdown {
            props,
            label,
            selected,
            options,
            placeholder,
            disabled,
            on_change,
        } => render_dropdown_node(
            props,
            label.as_deref(),
            selected.as_deref(),
            options,
            placeholder.as_deref(),
            *disabled,
            on_change.as_ref(),
            &node_key,
            ext_id,
            ctx,
            look,
            dispatch,
        ),
        ViewNode::Segmented {
            props,
            selected,
            options,
            disabled,
            on_change,
        } => render_segmented_node(
            props,
            selected.as_deref(),
            options,
            *disabled,
            on_change.as_ref(),
            &node_key,
            ext_id,
            ctx,
            look,
            dispatch,
        ),
        ViewNode::TextField {
            props,
            value,
            placeholder,
            secret,
            autofocus,
            disabled,
            on_change,
            on_submit,
        } => render_text_field_node(
            props,
            value,
            placeholder.as_deref(),
            *secret,
            *autofocus,
            *disabled,
            on_change.as_ref(),
            on_submit.as_ref(),
            &node_key,
            ext_id,
            ctx,
            look,
            dispatch,
        ),
        ViewNode::NumberField {
            props,
            label,
            value,
            min,
            max,
            step,
            unit,
            disabled,
            on_change,
            on_commit,
        } => render_number_field_node(
            props,
            label.as_deref(),
            *value,
            *min,
            *max,
            *step,
            unit.as_deref(),
            *disabled,
            on_change.as_ref(),
            on_commit.as_ref(),
            &node_key,
            ext_id,
            ctx,
            look,
            dispatch,
        ),
        ViewNode::Progress {
            props,
            fraction,
            tick,
            pulsing,
            height,
            color,
            track_color,
        } => {
            let element = render_progress_node(
                props,
                *fraction,
                *tick,
                *pulsing,
                *height,
                color.as_deref(),
                track_color.as_deref(),
                ctx,
                look,
            );
            let element = apply_node_style(
                element,
                &props.style,
                &node_key,
                ctx,
                look,
                track_color.is_none(),
                true,
                true,
            );
            apply_action_binding(
                element,
                &props.events,
                &node_key,
                ext_id,
                ctx,
                dispatch,
                ActionWireOptions::all(),
            )
        }
        ViewNode::PanelHero {
            props,
            icon: icon_opt,
            icon_font_family,
            icon_size,
            title,
            subtitle,
            trailing,
        } => {
            let trailing_el = trailing.as_deref().map(|t| {
                render_node_at(t, ext_id, &format!("{path}.trailing"), ctx, look, dispatch)
            });
            let element = render_panel_hero_node(
                icon_opt.as_deref(),
                icon_font_family.as_deref(),
                *icon_size,
                title,
                subtitle.as_deref(),
                trailing_el,
                &node_key,
                ctx,
                look,
            );
            finish_element(element, props, &node_key, ext_id, ctx, look, dispatch)
        }
        ViewNode::SectionHeader {
            props,
            title,
            trailing,
        } => {
            let trailing_el = trailing.as_deref().map(|t| {
                render_node_at(t, ext_id, &format!("{path}.trailing"), ctx, look, dispatch)
            });
            let header =
                panel_section_header_styled(&node_key, title, trailing_el, look, ctx.panel_style());
            finish_element(header, props, &node_key, ext_id, ctx, look, dispatch)
        }
        ViewNode::Separator { props, vertical } => {
            let sep_color = props
                .style
                .color
                .as_deref()
                .or(props.style.bg.as_deref())
                .and_then(|tok| resolve_color(tok, look));
            let sep = if *vertical {
                el().w(1.0)
                    .h_full()
                    .min_h(12.0)
                    .fill(sep_color.unwrap_or(look.kit.c.border_muted))
            } else if let Some(col_override) = sep_color {
                el().w_full().h(1.0).fill(col_override)
            } else {
                panel_separator(look)
            };
            let sep = apply_node_style(sep, &props.style, &node_key, ctx, look, false, true, true);
            apply_action_binding(
                sep,
                &props.events,
                &node_key,
                ext_id,
                ctx,
                dispatch,
                ActionWireOptions::all(),
            )
        }
        ViewNode::MenuRow {
            props,
            label,
            subtitle,
            icon: icon_opt,
            trailing_text,
            checked,
            has_submenu,
            disabled,
            danger,
        } => render_menu_row_node(
            props,
            label,
            subtitle.as_deref(),
            icon_opt.as_deref(),
            trailing_text.as_deref(),
            *checked,
            *has_submenu,
            *disabled,
            *danger,
            &node_key,
            ext_id,
            ctx,
            look,
            dispatch,
        ),

        // --- 2D Vector Canvas (1 variant) ---
        ViewNode::Canvas {
            props,
            width,
            height,
            ops,
        } => {
            let element = render_canvas_node(props, *width, *height, ops, &node_key, ctx, look);
            finish_element(element, props, &node_key, ext_id, ctx, look, dispatch)
        }
    }
}

// ============================================================================
// Variant-Specific Lowering Implementations
// ============================================================================

#[expect(
    clippy::too_many_arguments,
    reason = "bar icon button variant carries 9 optional IR fields alongside render context"
)]
fn render_bar_icon_button(
    props: &NodeProps,
    glyph: Option<&str>,
    svg: Option<&str>,
    font_family: Option<&str>,
    slot: LuauBarSlotKind,
    active: bool,
    opacity: Option<f32>,
    color: Option<&str>,
    label: Option<&str>,
    node_key: &str,
    ext_id: &str,
    ctx: &RenderViewCtx,
    look: &Look,
) -> El {
    let is_active = active || ctx.active_popout_owner.as_deref() == Some(ext_id);
    let icon_color = color
        .or(props.style.color.as_deref())
        .and_then(|tok| resolve_color(tok, look));
    let chrome_slot = match slot {
        LuauBarSlotKind::Icon => ChromeBarSlotKind::Icon,
        LuauBarSlotKind::Status => ChromeBarSlotKind::Status,
    };
    let a11y_label = label.or(props.events.tooltip.as_deref()).unwrap_or(ext_id);
    let has_label = label.is_some_and(|l| !l.is_empty());

    let resolved_svg_icon = svg.and_then(|s| resolve_named_icon(s, look));
    let trimmed_font_family = font_family.map(str::trim);
    let uses_builtin_glyph_font = matches!(
        trimmed_font_family,
        None | Some("")
            | Some(OMARCHY_ICON_FONT_FAMILY)
            | Some(NERD_FONT_FAMILY)
            | Some("nerd")
            | Some("nerdfont")
            | Some("nerd-font")
    ) || trimmed_font_family == Some(nerd_font_family());
    let mut btn = if !has_label
        && (resolved_svg_icon.is_some() || (svg.is_none() && uses_builtin_glyph_font))
    {
        let bar_glyph = if let Some(svg_icon) = resolved_svg_icon {
            BarGlyph::Svg(svg_icon)
        } else if let Some(g) = glyph {
            if font_family.map(str::trim) == Some(OMARCHY_ICON_FONT_FAMILY) {
                BarGlyph::OmarchyIcon(g)
            } else {
                BarGlyph::NerdFont(g)
            }
        } else {
            BarGlyph::NerdFont("")
        };

        bar_icon_button_el(
            BarIconButtonSpec {
                key: node_key,
                a11y_label,
                glyph: bar_glyph,
                slot: chrome_slot,
                bar_edge: ctx.bar_edge,
                active: is_active,
                icon_color,
                accent_color: None,
                metrics: ctx.metrics,
            },
            look,
        )
    } else {
        // Custom SVG markup or labeled bar button using exact BarChromePalette + BarMetrics.
        let palette = BarChromePalette::from_look(look, BarBackgroundMode::Opaque, false);
        let accent = palette.accent;
        let fg = icon_color.unwrap_or(if is_active { accent } else { palette.fg });
        let thickness = ctx.metrics.bar_thickness(ctx.bar_edge);

        let mut content = row().gap(4.0 * ctx.metrics.font_scale).items_center();
        if let Some(svg_icon) = resolved_svg_icon {
            content = content.child(optical_glyph(BarGlyph::Svg(svg_icon), &ctx.metrics, fg));
        } else if let Some(raw_svg) = svg {
            content = content.child(render_raw_svg_el(raw_svg, ctx.metrics.icon_size, fg, ctx));
        } else if let Some(g) = glyph {
            let fam = font_family
                .map(resolve_font_family)
                .unwrap_or_else(|| Family::Named(nerd_font_family()));
            content = content.child(
                el().size(ctx.metrics.icon_canvas, ctx.metrics.icon_canvas)
                    .center()
                    .child(
                        text(g)
                            .font(
                                TextStyle::new(ctx.metrics.icon_font, 400.0)
                                    .family(fam)
                                    .lh(1.0),
                            )
                            .color(fg),
                    ),
            );
        }
        if let Some(lbl) = label
            && !lbl.is_empty()
        {
            content = content.child(
                text(lbl)
                    .font(TextStyle::new(
                        ctx.effective_font_size(look.kit.ty.small_medium.size),
                        500.0,
                    ))
                    .color(fg)
                    .truncate(),
            );
        }

        let mut custom_btn = el()
            .key(node_key)
            .role("button")
            .label(a11y_label)
            .center()
            .radius(ctx.effective_radius(ctx.metrics.corner_radius))
            .fill(if is_active {
                palette.hover_subtle
            } else {
                Color::TRANSPARENT
            })
            .hover_fill(palette.hover_fill)
            .press_fill(palette.press_fill)
            .press_scale(0.9)
            .cursor(Cursor::Pointer)
            .child(content);

        custom_btn = if ctx.bar_edge.is_horizontal() {
            let b = custom_btn.h(thickness);
            if has_label {
                b.px(6.0 * ctx.metrics.font_scale)
            } else {
                match chrome_slot {
                    ChromeBarSlotKind::Icon => b.w(ctx.metrics.icon_slot),
                    ChromeBarSlotKind::Status => b.w(ctx.metrics.status_slot),
                    ChromeBarSlotKind::Auto => b.px(6.0 * ctx.metrics.font_scale),
                }
            }
        } else {
            let b = custom_btn.w(thickness);
            if has_label {
                b.py(4.0 * ctx.metrics.font_scale)
            } else {
                match chrome_slot {
                    ChromeBarSlotKind::Icon => b.h(ctx.metrics.icon_slot),
                    ChromeBarSlotKind::Status => b.h(ctx.metrics.status_slot),
                    ChromeBarSlotKind::Auto => b.py(6.0 * ctx.metrics.font_scale),
                }
            }
        };

        if is_active {
            let ind = ctx.metrics.active_indicator_thickness;
            let sides = match ctx.bar_edge {
                BarEdge::Top => [0.0, 0.0, ind, 0.0],
                BarEdge::Bottom => [ind, 0.0, 0.0, 0.0],
                BarEdge::Left => [0.0, ind, 0.0, 0.0],
                BarEdge::Right => [0.0, 0.0, 0.0, ind],
            };
            custom_btn = custom_btn.border_sides(sides, accent);
        }
        custom_btn
    };

    if let Some(op) = opacity {
        btn = btn.opacity(op.clamp(0.0, 1.0));
    }
    btn
}

fn render_text_node(
    props: &NodeProps,
    content: &str,
    align: TextAlign,
    ctx: &RenderViewCtx,
    look: &Look,
) -> El {
    let raw_size = props
        .style
        .font_size
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(look.kit.ty.ui_compact.size);
    let base_size = ctx.effective_font_size(raw_size);
    let weight = props.style.font_weight.map_or(400.0, font_weight_to_f32);
    let mut style = TextStyle::new(base_size.max(1.0), weight);
    if let Some(fam) = props.style.font_family.as_deref() {
        style = style.family(resolve_font_family(fam));
    }
    if props.style.italic {
        style = style.italic();
    }

    let ink = props
        .style
        .color
        .as_deref()
        .and_then(|tok| resolve_color(tok, look))
        .unwrap_or(look.kit.c.text_base);

    let rune_align = match align {
        TextAlign::Left => RuneAlign::Start,
        TextAlign::Center => RuneAlign::Center,
        TextAlign::Right => RuneAlign::End,
    };

    let mut t = text(content).font(style).color(ink).align(rune_align);
    if props.style.ellipsize || (props.style.max_width.is_some() && !props.style.wrap) {
        t = t.truncate();
    } else if props.style.wrap {
        t = t.wrap();
    }
    t
}

fn render_icon_node(
    props: &NodeProps,
    source: &IconSource,
    size: Option<f32>,
    font_family: Option<&str>,
    color: Option<&str>,
    ctx: &RenderViewCtx,
    look: &Look,
) -> El {
    let icon_sz = size.unwrap_or(ctx.metrics.icon_size).max(4.0);
    let ink = color
        .or(props.style.color.as_deref())
        .and_then(|tok| resolve_color(tok, look))
        .unwrap_or(look.kit.c.text_strong);

    match source {
        IconSource::Glyph(glyph) => {
            let fam = font_family
                .or(props.style.font_family.as_deref())
                .map(resolve_font_family)
                .unwrap_or_else(|| Family::Named(nerd_font_family()));
            el().size(icon_sz, icon_sz).center().child(
                text(glyph)
                    .font(TextStyle::new(icon_sz, 400.0).family(fam).lh(1.0))
                    .color(ink),
            )
        }
        IconSource::Named(name) => {
            let svg_icon = resolve_named_icon(name, look)
                .unwrap_or_else(|| (lucide::SET.icon)(IconName::Help));
            icon(svg_icon, icon_sz).color(ink)
        }
        IconSource::Svg(raw) => {
            if let Some(svg_icon) = resolve_named_icon(raw, look) {
                icon(svg_icon, icon_sz).color(ink)
            } else {
                render_raw_svg_el(raw, icon_sz, ink, ctx)
            }
        }
    }
}

fn render_raw_svg_el(raw: &str, size: f32, color: Color, ctx: &RenderViewCtx) -> El {
    let trimmed = raw.trim();
    if trimmed.starts_with('<') {
        if let Some(cache) = &ctx.image_cache {
            let img = cache.svg(trimmed.as_bytes().to_vec(), size, ctx.scale);
            if img.error().is_none() {
                return el()
                    .size(size, size)
                    .pixels_fit(img.pixels(), SurfaceFit::Fit)
                    .pixels_tint(color);
            }
        }
        // Headless/fallback path: extract SVG path `d="..."` commands into Rune vector Shape.
        let mut shape = Shape::new().view_box(24.0, 24.0);
        for d in extract_svg_path_data(trimmed) {
            shape = shape.fill_svg(d, color);
        }
        if !shape.is_empty() {
            return canvas(shape).size(size, size);
        }
        return icon((lucide::SET.icon)(IconName::FileImage), size).color(color);
    }

    if !trimmed.is_empty() {
        let path = RunePath::from_svg(trimmed);
        let shape = Shape::new().view_box(24.0, 24.0).fill_path(&path, color);
        return canvas(shape).size(size, size);
    }
    el().size(size, size)
}

fn extract_svg_path_data(svg: &str) -> Vec<&str> {
    let mut paths = Vec::new();
    let mut rest = svg;
    while let Some(pos) = rest.find("d=\"") {
        let after = &rest[pos + 3..];
        if let Some(end) = after.find('"') {
            let d = &after[..end];
            if !d.is_empty() {
                paths.push(d);
            }
            rest = &after[end + 1..];
        } else {
            break;
        }
    }
    paths
}

/// Resolves the [`TextStyle`], effective `max_width`, and measured logical advance width for a
/// [`ViewNode::Marquee`].
#[must_use]
pub(crate) fn measure_marquee_metrics(
    props: &NodeProps,
    content: &str,
    max_width: Option<f32>,
    ctx: &RenderViewCtx,
    look: &Look,
) -> (TextStyle, f32, f32) {
    let raw_font_size = props
        .style
        .font_size
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(look.kit.ty.small_medium.size);
    let font_size = ctx.effective_font_size(raw_font_size);
    let weight = props.style.font_weight.map_or(500.0, font_weight_to_f32);
    let mut ts = TextStyle::new(font_size.max(1.0), weight);
    if let Some(fam) = props.style.font_family.as_deref() {
        ts = ts.family(resolve_font_family(fam));
    }
    let max_w = max_width
        .or(props.style.max_width)
        .filter(|v| v.is_finite())
        .unwrap_or(180.0)
        .max(16.0);
    let text_w = if content.is_empty() {
        0.0
    } else {
        let measured = rune::text::advance(content, ts);
        if measured.is_finite() && measured > 0.0 {
            measured
        } else {
            content.chars().count() as f32 * font_size * 0.62
        }
    };
    (ts, max_w, text_w)
}

#[expect(
    clippy::too_many_arguments,
    reason = "marquee variant forwards layout, speed, pause, and gap parameters"
)]
fn render_marquee_node(
    props: &NodeProps,
    content: &str,
    max_width: Option<f32>,
    speed_px_per_sec: Option<f32>,
    paused: bool,
    gap: Option<f32>,
    ctx: &RenderViewCtx,
    look: &Look,
) -> El {
    let (ts, max_w, text_w) = measure_marquee_metrics(props, content, max_width, ctx, look);
    let ink = props
        .style
        .color
        .as_deref()
        .and_then(|tok| resolve_color(tok, look))
        .unwrap_or(look.kit.c.text_strong);

    let safe_gap = gap.filter(|v| v.is_finite()).unwrap_or(28.0).max(8.0);
    let speed = speed_px_per_sec
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(28.0);
    let loops_suppressed = ctx.reduce_motion || ctx.suppress_loops;
    let overflows = text_w > max_w;
    let loop_spec =
        build_marquee_loop_spec(text_w, max_w, speed, paused, safe_gap, loops_suppressed);
    let actively_scrolling = loop_spec.is_some();

    let node_key = props.events.key.as_deref().unwrap_or("marquee");
    let track_key = format!(
        "{node_key}:track:{content}:{speed_bits}:{gap_bits}:{state_tag}",
        speed_bits = speed.to_bits(),
        gap_bits = safe_gap.to_bits(),
        state_tag = if actively_scrolling { "run" } else { "rest" },
    );
    let make_copy = || {
        text(content)
            .font(ts)
            .color(ink)
            .nowrap()
            .transition(Transition::none())
    };
    let mut track = row()
        .key(track_key)
        .transition(Transition::none())
        .items_center()
        .child(make_copy());
    if let Some(spec) = loop_spec {
        let track_w = 2.0 * text_w + safe_gap;
        track = track
            .w(track_w)
            .gap(safe_gap)
            .child(make_copy())
            .looping(spec);
    }

    let clip_r = ctx.effective_radius(props.style.radius.unwrap_or(0.0));
    let mut viewport = el().max_w(max_w);
    if overflows {
        let fade_right = 10.0_f32.min(max_w * 0.25);
        let fade_left = if actively_scrolling {
            10.0_f32.min(max_w * 0.25)
        } else {
            0.0
        };
        viewport = viewport.clip_fade(fade_left, 0.0, fade_right, 0.0);
        if clip_r > 0.0 {
            viewport = viewport.radius(clip_r);
        }
    } else if clip_r > 0.0 {
        viewport = viewport.clip_rounded(clip_r);
    }

    viewport.child(track)
}

fn map_image_anchor(anchor: ImageAnchor) -> (RuneAlign, RuneAlign) {
    match anchor {
        ImageAnchor::Center => (RuneAlign::Center, RuneAlign::Center),
        ImageAnchor::Top => (RuneAlign::Center, RuneAlign::Start),
        ImageAnchor::Bottom => (RuneAlign::Center, RuneAlign::End),
        ImageAnchor::Left => (RuneAlign::Start, RuneAlign::Center),
        ImageAnchor::Right => (RuneAlign::End, RuneAlign::Center),
        ImageAnchor::TopLeft => (RuneAlign::Start, RuneAlign::Start),
        ImageAnchor::TopRight => (RuneAlign::End, RuneAlign::Start),
        ImageAnchor::BottomLeft => (RuneAlign::Start, RuneAlign::End),
        ImageAnchor::BottomRight => (RuneAlign::End, RuneAlign::End),
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "image variant forwards source, sizing, tinting, fit, decode hints, placeholder, and anchor"
)]
fn render_image_node(
    props: &NodeProps,
    source: &str,
    width: Option<f32>,
    height: Option<f32>,
    symbolic_tint: bool,
    fit: ImageFit,
    decode_width: Option<f32>,
    decode_height: Option<f32>,
    placeholder_bg: Option<&str>,
    anchor: Option<ImageAnchor>,
    ctx: &RenderViewCtx,
    look: &Look,
) -> El {
    let w = width
        .or(props.style.width)
        .filter(|v| v.is_finite())
        .unwrap_or(24.0)
        .max(1.0);
    let h = height
        .or(props.style.height)
        .filter(|v| v.is_finite())
        .unwrap_or(w)
        .max(1.0);
    let surface_fit = match fit {
        ImageFit::Cover | ImageFit::Fill => SurfaceFit::Fill,
        ImageFit::Contain | ImageFit::None => SurfaceFit::Fit,
    };
    let effective_radius = ctx.effective_radius(props.style.radius.unwrap_or(0.0));
    let tint_color = props
        .style
        .color
        .as_deref()
        .and_then(|tok| resolve_color(tok, look))
        .unwrap_or(look.kit.c.text_strong);
    let placeholder_color = placeholder_bg.and_then(|tok| resolve_color(tok, look));

    let finalize_image_el = |mut img_el: El| -> El {
        if symbolic_tint {
            img_el = img_el.pixels_tint(tint_color);
        }
        if let Some(img_anchor) = anchor {
            let (h_align, v_align) = map_image_anchor(img_anchor);
            img_el = img_el.surface_anchor(h_align, v_align);
        }
        if fit == ImageFit::Cover {
            img_el = img_el.clip_rounded(effective_radius);
        }
        img_el
    };

    #[cfg(target_arch = "wasm32")]
    if source.starts_with("http://") || source.starts_with("https://") {
        let mut img_el = el().size(w, h).web_image_fit(source, surface_fit);
        if let Some(bg) = placeholder_color {
            img_el = img_el.fill(bg);
        }
        return finalize_image_el(img_el);
    }

    if let Some(cache) = &ctx.image_cache
        && let Some(local_path) = resolve_local_image_path(source)
    {
        if is_svg_path(&local_path) {
            if let Some((canonical_key, fp)) = image_file_key_and_fingerprint(&local_path)
                && !is_known_failed_image(&canonical_key, fp)
            {
                let img = cache.file(&local_path, w.max(h), ctx.scale);
                if img.error().is_none() {
                    let mut img_el = el().size(w, h).pixels_fit(img.pixels(), surface_fit);
                    if let Some(bg) = placeholder_color {
                        img_el = img_el.fill(bg);
                    }
                    return finalize_image_el(img_el);
                }
                record_failed_image(canonical_key, fp);
            }
        } else {
            let decode_w = decode_width
                .or(width)
                .or(props.style.width)
                .filter(|v| v.is_finite() && *v > 0.0)
                .unwrap_or(w);
            let decode_h = decode_height
                .or(height)
                .or(props.style.height)
                .filter(|v| v.is_finite() && *v > 0.0)
                .unwrap_or(h);
            let decode_max_pt = decode_w.max(decode_h).clamp(1.0, MAX_SCALED_DECODE_PT);
            let pool = ctx
                .scaled_image_pool
                .clone()
                .unwrap_or_else(|| scaled_image_pool_for_cache(cache));
            match pool.request(cache, &local_path, decode_max_pt, ctx.scale) {
                ScaledImageStatus::Ready(img) => {
                    let mut img_el = el().size(w, h).pixels_fit(img.pixels(), surface_fit);
                    if let Some(bg) = placeholder_color {
                        img_el = img_el.fill(bg);
                    }
                    return finalize_image_el(img_el);
                }
                ScaledImageStatus::Pending => {
                    let fill_color = placeholder_color.unwrap_or(look.kit.c.layer_01);
                    let mut pending = el().size(w, h).radius(effective_radius).fill(fill_color);
                    if fit == ImageFit::Cover {
                        pending = pending.clip_rounded(effective_radius);
                    }
                    return pending;
                }
                ScaledImageStatus::Failed => {}
            }
        }
    }

    if let Some(named) = resolve_named_icon(source, look) {
        return el()
            .size(w, h)
            .center()
            .child(icon(named, w.min(h)).color(tint_color));
    }

    // When the caller explicitly supplied `placeholder_bg` (e.g. picker cards), render a clean
    // muted fill without flashing a bordered error box.
    if let Some(bg) = placeholder_color {
        let mut clean = el().size(w, h).radius(effective_radius).fill(bg);
        if fit == ImageFit::Cover {
            clean = clean.clip_rounded(effective_radius);
        }
        return clean;
    }

    // Symbolic / missing-file fallback placeholder.
    let fallback_icon = (lucide::SET.icon)(IconName::FileImage);
    el().size(w, h)
        .center()
        .radius(ctx.effective_radius(props.style.radius.unwrap_or(look.round(4.0))))
        .fill(look.kit.c.layer_01)
        .border(1.0, look.kit.c.border_muted)
        .child(
            icon(fallback_icon, (w.min(h) * 0.65).max(10.0)).color(if symbolic_tint {
                tint_color
            } else {
                look.kit.c.text_muted
            }),
        )
}

#[expect(
    clippy::too_many_arguments,
    reason = "button variant carries variant, active, disabled, icon, and action dispatch params"
)]
fn render_button_node(
    props: &NodeProps,
    label: &str,
    icon_str: Option<&str>,
    variant: ButtonVariant,
    disabled: bool,
    active: bool,
    node_key: &str,
    ext_id: &str,
    ctx: &RenderViewCtx,
    look: &Look,
    dispatch: &Arc<dyn LuauActionSink>,
) -> El {
    let glyph = icon_str.map(|s| {
        if let Some(svg_icon) = resolve_named_icon(s, look) {
            BarGlyph::Svg(svg_icon)
        } else {
            BarGlyph::NerdFont(s)
        }
    });

    let kit = &look.kit;
    let c = &kit.c;
    let icon_only = label.is_empty() && glyph.is_some();
    let a11y_label = if label.is_empty() {
        props.events.tooltip.as_deref().unwrap_or("")
    } else {
        label
    };
    let press_action = props.events.on_press.clone();
    let sink = Arc::clone(dispatch);
    let ext = ext_id.to_owned();

    let (fill, hover, press, border, ink, radius) = match variant {
        ButtonVariant::Ghost if active => {
            let fill = kit.alpha(c.bg_accent, 0.14);
            let hover = kit.alpha(c.bg_accent, 0.24);
            let press = kit.alpha(c.bg_accent, 0.32);
            let ink = readable_accent_ink(look, c.bg_base, fill, hover, press);
            (
                fill,
                hover,
                press,
                kit.alpha(c.bg_accent, 0.35),
                ink,
                ctx.effective_radius(look.round(6.0)),
            )
        }
        ButtonVariant::Ghost => (
            Color::TRANSPARENT,
            c.hover,
            c.pressed,
            Color::TRANSPARENT,
            c.text_base,
            ctx.effective_radius(look.round(6.0)),
        ),
        ButtonVariant::Pill if active => {
            let fill = kit.alpha(c.bg_accent, 0.20);
            let hover = kit.alpha(c.bg_accent, 0.28);
            let press = kit.alpha(c.bg_accent, 0.36);
            let ink = readable_accent_ink(look, c.bg_base, fill, hover, press);
            (
                fill,
                hover,
                press,
                kit.alpha(c.bg_accent, 0.65),
                ink,
                ctx.effective_radius(999.0),
            )
        }
        ButtonVariant::Pill => (
            kit.alpha(look.fill.muted, 0.75),
            c.hover,
            c.pressed,
            kit.alpha(c.std_border, c.std_border.a * 0.55),
            c.text_base,
            ctx.effective_radius(999.0),
        ),
        ButtonVariant::Primary => {
            let fill = kit.alpha(c.bg_accent, 0.20);
            let hover = kit.alpha(c.bg_accent, 0.28);
            let press = kit.alpha(c.bg_accent, 0.36);
            let ink = readable_accent_ink(look, c.bg_base, fill, hover, press);
            (
                fill,
                hover,
                press,
                kit.alpha(c.bg_accent, 0.65),
                ink,
                ctx.effective_radius(look.round(6.0)),
            )
        }
        ButtonVariant::Danger => (
            c.danger.bg,
            kit.alpha(c.danger.fg, 0.22),
            kit.alpha(c.danger.fg, 0.30),
            c.danger.border,
            c.danger.fg,
            ctx.effective_radius(look.round(6.0)),
        ),
        ButtonVariant::Default if active => {
            let fill = kit.alpha(c.bg_accent, 0.20);
            let hover = kit.alpha(c.bg_accent, 0.28);
            let press = kit.alpha(c.bg_accent, 0.36);
            let ink = readable_accent_ink(look, c.bg_base, fill, hover, press);
            (
                fill,
                hover,
                press,
                kit.alpha(c.bg_accent, 0.65),
                ink,
                ctx.effective_radius(look.round(6.0)),
            )
        }
        ButtonVariant::Default => (
            look.fill.muted,
            c.hover,
            c.pressed,
            kit.alpha(c.std_border, c.std_border.a * 0.85),
            c.text_base,
            ctx.effective_radius(look.round(6.0)),
        ),
    };

    let mut btn = row()
        .key(node_key)
        .role("button")
        .label(a11y_label)
        .h(if variant == ButtonVariant::Pill {
            26.0
        } else {
            32.0
        })
        .px(if icon_only {
            0.0
        } else if variant == ButtonVariant::Pill {
            12.0
        } else {
            10.0
        })
        .gap(if icon_only { 0.0 } else { 6.0 })
        .items_center()
        .justify_center()
        .radius(radius)
        .fill(fill)
        .border(1.0, border);

    let btn_ink = props
        .style
        .color
        .as_deref()
        .and_then(|tok| resolve_color(tok, look))
        .unwrap_or(ink);
    let default_ty = if variant == ButtonVariant::Pill {
        kit.ty.small_medium
    } else {
        kit.ty.ui_compact
    };
    let mut btn_font = ctx.scale_text_style(default_ty);
    if let Some(sz) = props.style.font_size.filter(|v| v.is_finite() && *v > 0.0) {
        let weight = props
            .style
            .font_weight
            .map_or(btn_font.weight, font_weight_to_f32);
        btn_font = TextStyle::new(ctx.effective_font_size(sz), weight);
    } else if let Some(weight) = props.style.font_weight {
        btn_font = TextStyle::new(btn_font.size, font_weight_to_f32(weight));
    }
    if let Some(fam) = props.style.font_family.as_deref() {
        btn_font = btn_font.family(resolve_font_family(fam));
    }

    if let Some(g) = glyph {
        btn = btn.child(optical_glyph(g, &BarMetrics::default(), btn_ink));
    }
    if !icon_only {
        btn = btn.child(text(label).font(btn_font).color(btn_ink).truncate());
    }

    if disabled {
        btn = btn.disabled(true).opacity(0.45);
    } else {
        btn = btn
            .hover_fill(hover)
            .press_fill(press)
            .press_scale(0.98)
            .cursor(Cursor::Pointer)
            .on_press(move |_host: &mut SurfaceHost| {
                if let Some(act) = &press_action {
                    sink.dispatch_action(
                        &ext,
                        &act.handler,
                        act.payload.clone().unwrap_or(serde_json::Value::Null),
                    );
                }
            });
    }

    btn = apply_node_style(btn, &props.style, node_key, ctx, look, true, true, true);
    // Attach non-press events (secondary/middle/wheel/hover/tooltip/hit_region) without duplicating on_press.
    apply_action_binding(
        btn,
        &props.events,
        node_key,
        ext_id,
        ctx,
        dispatch,
        ActionWireOptions::without_press(disabled),
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "toggle variant forwards label, description, checked, disabled, and on_change action"
)]
fn render_toggle_node(
    props: &NodeProps,
    label: &str,
    description: Option<&str>,
    checked: bool,
    disabled: bool,
    on_change: Option<&ActionRef>,
    node_key: &str,
    ext_id: &str,
    ctx: &RenderViewCtx,
    look: &Look,
    dispatch: &Arc<dyn LuauActionSink>,
) -> El {
    let action = on_change.or(props.events.on_press.as_ref()).cloned();
    let sink = Arc::clone(dispatch);
    let ext = ext_id.to_owned();
    let next_checked = !checked;

    let mut sw = toggle_switch_styled(
        node_key,
        label,
        checked,
        look,
        ctx.panel_style(),
        move |_host: &mut SurfaceHost| {
            if disabled {
                return;
            }
            if let Some(act) = &action {
                let payload = merge_event_payload(
                    act.payload.as_ref(),
                    json!({ "checked": next_checked, "value": next_checked }),
                );
                sink.dispatch_action(&ext, &act.handler, payload);
            }
        },
    );

    if disabled {
        sw = sw.disabled(true).opacity(0.45);
    }

    let root = if let Some(desc) = description
        && !desc.is_empty()
    {
        col().w_full().gap(2.0).child(sw).child(
            text(desc)
                .font(ctx.scale_text_style(look.kit.ty.small))
                .color(look.kit.c.text_muted)
                .pl(8.0)
                .wrap(),
        )
    } else {
        sw
    };

    let root = apply_node_style(root, &props.style, node_key, ctx, look, true, true, true);
    apply_action_binding(
        root,
        &props.events,
        node_key,
        ext_id,
        ctx,
        dispatch,
        ActionWireOptions::without_press(disabled),
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "slider variant carries range, ticks, unit, live on_change, and release on_commit"
)]
fn render_slider_node(
    props: &NodeProps,
    label: Option<&str>,
    min: f64,
    max: f64,
    step: Option<f64>,
    value: f64,
    unit: Option<&str>,
    ticks: &[SliderTick],
    disabled: bool,
    on_change: Option<&ActionRef>,
    on_commit: Option<&ActionRef>,
    node_key: &str,
    ext_id: &str,
    ctx: &RenderViewCtx,
    look: &Look,
    dispatch: &Arc<dyn LuauActionSink>,
) -> El {
    let kit = &look.kit;
    let clamped = slider_fraction(value, min, max);
    let track_w = props
        .style
        .width
        .unwrap_or(ctx.default_slider_width)
        .max(60.0);
    let track_h = 6.0;
    let hit_h = 20.0;
    let knob_d = 12.0;
    let fill_w = (track_w * clamped).clamp(0.0, track_w);
    let knob_x = (fill_w - knob_d * 0.5).clamp(0.0, (track_w - knob_d).max(0.0));
    let track_r = ctx.effective_pill_radius(track_h * 0.5);
    let tick_r = ctx.effective_pill_radius(1.0);
    let knob_r = ctx.effective_pill_radius(knob_d * 0.5);
    let val_label = format_numeric_value(value, step, unit);

    let mut container = col().key(node_key).w_full().gap(4.0);
    if label.is_some() || unit.is_some() {
        let mut header = row().w_full().items_center();
        if let Some(lbl) = label {
            header = header.child(
                text(lbl)
                    .font(ctx.scale_text_style(kit.ty.small_medium))
                    .color(kit.c.text_base),
            );
        }
        header = header.child(spacer()).child(
            text(&val_label)
                .font(ctx.scale_text_style(kit.ty.small))
                .color(kit.c.text_muted),
        );
        container = container.child(header);
    }

    let change_act = on_change.cloned();
    let commit_act = on_commit.cloned();
    let sink = Arc::clone(dispatch);
    let ext = ext_id.to_owned();

    let track_fill = kit.alpha(look.fill.muted, look.fill.muted.a * 0.72);
    let track_border = kit.alpha(kit.c.std_border, kit.c.std_border.a * 0.68);
    let mut track = el()
        .key(format!("{node_key}-track"))
        .role("slider")
        .label(label.unwrap_or("Slider"))
        .range_value(value, min, max)
        .w(track_w)
        .h(hit_h)
        .child(
            el().absolute(0.0, (hit_h - track_h) * 0.5)
                .size(track_w, track_h)
                .radius(track_r)
                .fill(track_fill)
                .border(1.0, track_border),
        )
        .child(
            el().absolute(0.0, (hit_h - track_h) * 0.5)
                .size(fill_w, track_h)
                .radius(track_r)
                .fill(kit.c.bg_accent),
        );

    for tick in ticks {
        let frac = slider_fraction(tick.value, min, max);
        let tx_pos = (frac * (track_w - 2.0)).clamp(0.0, (track_w - 2.0).max(0.0));
        track = track.child(
            el().absolute(tx_pos, (hit_h - 4.0) * 0.5)
                .size(2.0, 4.0)
                .radius(tick_r)
                .fill(kit.alpha(kit.c.text_muted, 0.65)),
        );
    }

    track = track.child(
        el().absolute(knob_x, (hit_h - knob_d) * 0.5)
            .size(knob_d, knob_d)
            .radius(knob_r)
            .fill(look.transparency.opaque(kit.c.surface_raised))
            .border(2.0, kit.c.border_active),
    );

    if disabled {
        track = track.disabled(true).opacity(0.45);
    } else {
        track = track.cursor(Cursor::Pointer).drag_threshold(0.0).on_drag(
            move |_host: &mut SurfaceHost, drag: &mut Drag, tx: &mut Tx| {
                if drag.phase == Phase::Up && drag.cancelled() {
                    tx.live_only();
                    return;
                }
                let norm = normalize_slider_position(drag.x, drag.w.max(track_w));
                let snapped = snap_slider_value(norm, min, max, step);
                let snapped_f32 = snapped as f32;
                let event_payload = json!({
                    "value": snapped,
                    "fraction": norm,
                    "phase": drag_phase_str(drag.phase),
                });
                match drag.phase {
                    Phase::Down => {
                        drag.data = snapped_f32;
                        if let Some(act) = &change_act {
                            let merged = merge_event_payload(act.payload.as_ref(), event_payload);
                            sink.dispatch_action(&ext, &act.handler, merged);
                        }
                    }
                    Phase::Move => {
                        if (snapped_f32 - drag.data).abs() < 1e-6 {
                            tx.live_only();
                            return;
                        }
                        drag.data = snapped_f32;
                        if let Some(act) = &change_act {
                            let merged = merge_event_payload(act.payload.as_ref(), event_payload);
                            sink.dispatch_action_local(&ext, &act.handler, merged);
                        }
                    }
                    Phase::Up => {
                        let changed = (snapped_f32 - drag.data).abs() >= 1e-6;
                        drag.data = snapped_f32;
                        if let Some(act) = &change_act
                            && (changed || commit_act.is_none())
                        {
                            let merged =
                                merge_event_payload(act.payload.as_ref(), event_payload.clone());
                            if commit_act.is_some() {
                                sink.dispatch_action_local(&ext, &act.handler, merged);
                            } else {
                                sink.dispatch_action(&ext, &act.handler, merged);
                            }
                        }
                        if let Some(act) = &commit_act {
                            let merged = merge_event_payload(act.payload.as_ref(), event_payload);
                            sink.dispatch_action(&ext, &act.handler, merged);
                        }
                    }
                }
            },
        );
    }

    container = container.child(track);
    let container = apply_node_style(
        container,
        &props.style,
        node_key,
        ctx,
        look,
        true,
        true,
        true,
    );
    apply_action_binding(
        container,
        &props.events,
        node_key,
        ext_id,
        ctx,
        dispatch,
        ActionWireOptions::without_press(disabled),
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "dropdown variant carries label, selected value, options, placeholder, and on_change"
)]
fn render_dropdown_node(
    props: &NodeProps,
    label: Option<&str>,
    selected: Option<&str>,
    options: &[ChoiceOption],
    placeholder: Option<&str>,
    disabled: bool,
    on_change: Option<&ActionRef>,
    node_key: &str,
    ext_id: &str,
    ctx: &RenderViewCtx,
    look: &Look,
    dispatch: &Arc<dyn LuauActionSink>,
) -> El {
    let kit = &look.kit;
    let selected_idx = selected.and_then(|sel| options.iter().position(|o| o.value == sel));
    let display_text = selected_idx
        .and_then(|idx| options.get(idx))
        .map(|o| o.label.as_str())
        .or(placeholder)
        .unwrap_or("Select…");
    let is_placeholder = selected_idx.is_none();

    let next_option = next_enabled_choice(options, selected_idx);
    let prev_option = prev_enabled_choice(options, selected_idx);

    let press_override = props.events.on_press.clone();
    let change_act = on_change.cloned();
    let sink = Arc::clone(dispatch);
    let ext = ext_id.to_owned();

    let mut trigger = row()
        .key(format!("{node_key}-trigger"))
        .role("combobox")
        .label(label.unwrap_or(display_text))
        .w_full()
        .h(30.0)
        .px(10.0)
        .gap(8.0)
        .items_center()
        .radius(ctx.effective_radius(look.round(6.0)))
        .fill(look.fill.muted)
        .border(1.0, kit.alpha(kit.c.std_border, kit.c.std_border.a * 0.90))
        .child(
            text(display_text)
                .font(ctx.scale_text_style(kit.ty.ui_compact))
                .color(if is_placeholder {
                    kit.c.text_faint
                } else {
                    kit.c.text_base
                })
                .truncate(),
        )
        .child(spacer())
        .child(icon((lucide::SET.icon)(IconName::ChevronDown), 12.0).color(kit.c.text_muted));

    if disabled {
        trigger = trigger.disabled(true).opacity(0.45);
    } else {
        let sink_press = Arc::clone(&sink);
        let ext_press = ext.clone();
        let change_press = change_act.clone();
        trigger = trigger
            .hover_fill(kit.c.hover)
            .press_fill(kit.c.pressed)
            .cursor(Cursor::Pointer)
            .on_press(move |_host: &mut SurfaceHost| {
                if let Some(act) = &press_override {
                    sink_press.dispatch_action(
                        &ext_press,
                        &act.handler,
                        act.payload.clone().unwrap_or(serde_json::Value::Null),
                    );
                } else if let (Some(act), Some((idx, opt))) = (&change_press, &next_option) {
                    let payload = merge_event_payload(
                        act.payload.as_ref(),
                        json!({ "value": opt.value, "label": opt.label, "index": idx }),
                    );
                    sink_press.dispatch_action(&ext_press, &act.handler, payload);
                }
            });

        if props.events.on_secondary_press.is_none()
            && let (Some(act), Some((idx, opt))) = (change_act, prev_option)
        {
            trigger = trigger.on_secondary_press(
                move |_host: &mut SurfaceHost, _press: PointerPress, _tx: &mut Tx| {
                    let payload = merge_event_payload(
                        act.payload.as_ref(),
                        json!({ "value": opt.value, "label": opt.label, "index": idx }),
                    );
                    sink.dispatch_action(&ext, &act.handler, payload);
                },
            );
        }
    }

    let root = if let Some(lbl) = label
        && !lbl.is_empty()
    {
        col()
            .key(node_key)
            .w_full()
            .gap(4.0)
            .child(
                text(lbl)
                    .font(ctx.scale_text_style(kit.ty.small_medium))
                    .color(kit.c.text_muted),
            )
            .child(trigger)
    } else {
        trigger
    };

    let root = apply_node_style(root, &props.style, node_key, ctx, look, true, true, true);
    apply_action_binding(
        root,
        &props.events,
        node_key,
        ext_id,
        ctx,
        dispatch,
        ActionWireOptions::without_press(disabled),
    )
}

fn next_enabled_choice(
    options: &[ChoiceOption],
    current: Option<usize>,
) -> Option<(usize, ChoiceOption)> {
    if options.is_empty() {
        return None;
    }
    let start = current.map_or(0, |i| (i + 1) % options.len());
    for offset in 0..options.len() {
        let idx = (start + offset) % options.len();
        if let Some(opt) = options.get(idx)
            && !opt.disabled
        {
            return Some((idx, opt.clone()));
        }
    }
    None
}

fn prev_enabled_choice(
    options: &[ChoiceOption],
    current: Option<usize>,
) -> Option<(usize, ChoiceOption)> {
    if options.is_empty() {
        return None;
    }
    let len = options.len();
    let start = current.map_or(len - 1, |i| (i + len - 1) % len);
    for offset in 0..len {
        let idx = (start + len - offset) % len;
        if let Some(opt) = options.get(idx)
            && !opt.disabled
        {
            return Some((idx, opt.clone()));
        }
    }
    None
}

#[expect(
    clippy::too_many_arguments,
    reason = "segmented control forwards options, selection, disabled flag, and on_change action"
)]
fn render_segmented_node(
    props: &NodeProps,
    selected: Option<&str>,
    options: &[ChoiceOption],
    disabled: bool,
    on_change: Option<&ActionRef>,
    node_key: &str,
    ext_id: &str,
    ctx: &RenderViewCtx,
    look: &Look,
    dispatch: &Arc<dyn LuauActionSink>,
) -> El {
    let seg_options: Vec<SegmentOption<'_>> = options
        .iter()
        .map(|o| SegmentOption {
            id: o.value.as_str(),
            label: o.label.as_str(),
        })
        .collect();
    let selected_idx = selected
        .and_then(|sel| options.iter().position(|o| o.value == sel))
        .unwrap_or(0);

    let owned_opts: Vec<ChoiceOption> = options.to_vec();
    let change_act = on_change.cloned();
    let sink = Arc::clone(dispatch);
    let ext = ext_id.to_owned();

    let mut seg = segmented_control_styled(
        node_key,
        &seg_options,
        selected_idx,
        look,
        ctx.panel_style(),
        move |_host: &mut SurfaceHost, idx: usize| {
            if disabled {
                return;
            }
            if let (Some(act), Some(opt)) = (&change_act, owned_opts.get(idx))
                && !opt.disabled
            {
                let payload = merge_event_payload(
                    act.payload.as_ref(),
                    json!({ "value": opt.value, "label": opt.label, "index": idx }),
                );
                sink.dispatch_action(&ext, &act.handler, payload);
            }
        },
    );

    if disabled {
        seg = seg.disabled(true).opacity(0.45);
    }

    let seg = apply_node_style(seg, &props.style, node_key, ctx, look, true, true, true);
    apply_action_binding(
        seg,
        &props.events,
        node_key,
        ext_id,
        ctx,
        dispatch,
        ActionWireOptions::without_press(disabled),
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "text field carries value, placeholder, secret mask, autofocus, disabled, on_change, and on_submit"
)]
fn render_text_field_node(
    props: &NodeProps,
    value: &str,
    placeholder: Option<&str>,
    secret: bool,
    autofocus: bool,
    disabled: bool,
    on_change: Option<&ActionRef>,
    on_submit: Option<&ActionRef>,
    node_key: &str,
    ext_id: &str,
    ctx: &RenderViewCtx,
    look: &Look,
    dispatch: &Arc<dyn LuauActionSink>,
) -> El {
    let kit = &look.kit;
    let display_text = if value.is_empty() {
        placeholder.unwrap_or("").to_owned()
    } else if secret {
        "•".repeat(value.chars().count())
    } else {
        value.to_owned()
    };
    let ink = if value.is_empty() {
        kit.c.text_faint
    } else {
        kit.c.text_base
    };

    let mut field = row()
        .key(node_key)
        .role("textbox")
        .label(placeholder.unwrap_or("Text field"))
        .a11y_value(if secret { "" } else { value })
        .w_full()
        .h(30.0)
        .px(10.0)
        .items_center()
        .radius(ctx.effective_radius(look.round(6.0)))
        .fill(look.fill.muted)
        .border(
            1.0,
            if autofocus {
                kit.c.border_focus
            } else {
                kit.alpha(kit.c.std_border, kit.c.std_border.a * 0.90)
            },
        )
        .focus_border(kit.c.border_focus)
        .child(
            text(&display_text)
                .font(ctx.scale_text_style(kit.ty.ui_compact))
                .color(ink)
                .truncate(),
        );

    if disabled {
        field = field.disabled(true).opacity(0.45);
    } else {
        let current_val = value.to_owned();
        let change_act = on_change.cloned();
        let submit_act = on_submit.cloned();
        let key_act = props.events.on_key.clone();
        let sink = Arc::clone(dispatch);
        let ext = ext_id.to_owned();

        field = field.cursor(Cursor::Text).on_key(
            move |_host: &mut SurfaceHost, ev: &KeyEvent, tx: &mut Tx| -> bool {
                let mut handled = match &ev.key {
                    Key::Enter => {
                        if let Some(act) = &submit_act {
                            let payload = merge_event_payload(
                                act.payload.as_ref(),
                                json!({ "value": current_val }),
                            );
                            sink.dispatch_action(&ext, &act.handler, payload);
                            true
                        } else {
                            false
                        }
                    }
                    Key::Backspace => {
                        if let Some(act) = &change_act {
                            let mut next = current_val.clone();
                            next.pop();
                            let payload =
                                merge_event_payload(act.payload.as_ref(), json!({ "value": next }));
                            sink.dispatch_action(&ext, &act.handler, payload);
                            true
                        } else {
                            false
                        }
                    }
                    Key::Text(ch) if !ev.mods.ctrl && !ev.mods.alt && !ev.mods.logo => {
                        if let Some(act) = &change_act {
                            let mut next = current_val.clone();
                            next.push_str(ch);
                            let payload =
                                merge_event_payload(act.payload.as_ref(), json!({ "value": next }));
                            sink.dispatch_action(&ext, &act.handler, payload);
                            true
                        } else {
                            false
                        }
                    }
                    _ => false,
                };
                if let Some(act) = &key_act {
                    let merged = merge_event_payload(
                        act.payload.as_ref(),
                        key_event_to_json_with_repeat(ev, tx.key_repeat()),
                    );
                    sink.dispatch_action(&ext, &act.handler, merged);
                    handled = true;
                }
                handled
            },
        );
    }

    let field = apply_node_style(field, &props.style, node_key, ctx, look, true, true, true);
    apply_action_binding(
        field,
        &props.events,
        node_key,
        ext_id,
        ctx,
        dispatch,
        ActionWireOptions {
            wire_press: !disabled,
            wire_key: false,
            disabled,
        },
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "number field carries label, bounds, step, unit, disabled flag, on_change, and on_commit"
)]
fn render_number_field_node(
    props: &NodeProps,
    label: Option<&str>,
    value: f64,
    min: Option<f64>,
    max: Option<f64>,
    step: Option<f64>,
    unit: Option<&str>,
    disabled: bool,
    on_change: Option<&ActionRef>,
    on_commit: Option<&ActionRef>,
    node_key: &str,
    ext_id: &str,
    ctx: &RenderViewCtx,
    look: &Look,
    dispatch: &Arc<dyn LuauActionSink>,
) -> El {
    let kit = &look.kit;
    let delta = step.filter(|s| s.is_finite() && *s > 0.0).unwrap_or(1.0);
    let clamp_val = move |v: f64| -> f64 {
        let v = min.map_or(v, |lo| v.max(lo));
        max.map_or(v, |hi| v.min(hi))
    };
    let dec_val = clamp_val(value - delta);
    let inc_val = clamp_val(value + delta);
    let readout = format_numeric_value(value, step, unit);

    let make_step_btn = |suffix: &str, sym: &str, target: f64| -> El {
        let change_act = on_change.cloned();
        let commit_act = on_commit.cloned();
        let sink = Arc::clone(dispatch);
        let ext = ext_id.to_owned();
        let mut b = el()
            .key(format!("{node_key}-{suffix}"))
            .role("button")
            .label(if suffix == "dec" {
                "Decrement"
            } else {
                "Increment"
            })
            .size(26.0, 26.0)
            .center()
            .radius(ctx.effective_radius(look.round(5.0)))
            .fill(look.fill.muted)
            .border(1.0, kit.alpha(kit.c.std_border, kit.c.std_border.a * 0.75))
            .child(
                text(sym)
                    .font(ctx.scale_text_style(kit.ty.ui_medium))
                    .color(kit.c.text_strong),
            );
        if disabled {
            b = b.disabled(true).opacity(0.45);
        } else {
            b = b
                .hover_fill(kit.c.hover)
                .press_fill(kit.c.pressed)
                .cursor(Cursor::Pointer)
                .on_press(move |_host: &mut SurfaceHost| {
                    let ev = json!({ "value": target });
                    if let Some(act) = &change_act {
                        let merged = merge_event_payload(act.payload.as_ref(), ev.clone());
                        sink.dispatch_action(&ext, &act.handler, merged);
                    }
                    if let Some(act) = &commit_act {
                        let merged = merge_event_payload(act.payload.as_ref(), ev);
                        sink.dispatch_action(&ext, &act.handler, merged);
                    }
                });
        }
        b
    };

    let stepper = row()
        .gap(6.0)
        .items_center()
        .child(make_step_btn("dec", "−", dec_val))
        .child(
            el().min_w(48.0)
                .h(26.0)
                .px(8.0)
                .center()
                .radius(ctx.effective_radius(look.round(5.0)))
                .fill(look.fill.muted)
                .border(1.0, kit.alpha(kit.c.std_border, kit.c.std_border.a * 0.90))
                .child(
                    text(&readout)
                        .font(ctx.scale_text_style(kit.ty.small_medium))
                        .color(kit.c.text_strong),
                ),
        )
        .child(make_step_btn("inc", "+", inc_val));

    let mut container = row().key(node_key).w_full().gap(8.0).items_center();
    if let Some(lbl) = label
        && !lbl.is_empty()
    {
        container = container
            .child(
                text(lbl)
                    .font(ctx.scale_text_style(kit.ty.ui_compact))
                    .color(kit.c.text_base)
                    .truncate(),
            )
            .child(spacer());
    }
    container = container.child(stepper);

    if disabled {
        container = container.disabled(true).opacity(0.45);
    } else if props.events.on_wheel.is_none() && (on_change.is_some() || on_commit.is_some()) {
        let change_act = on_change.cloned();
        let commit_act = on_commit.cloned();
        let sink = Arc::clone(dispatch);
        let ext = ext_id.to_owned();
        let accum_map = Arc::clone(&ctx.wheel_accum);
        let key_owned = format!("{node_key}-wheel");
        container = container.on_wheel(
            move |_host: &mut SurfaceHost, ev: WheelEvent, _tx: &mut Tx| -> bool {
                let (_, step_y) = {
                    let mut map = accum_map
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    map.entry(key_owned.clone()).or_default().push(&ev)
                };
                if step_y == 0 {
                    return true;
                }
                let next = clamp_val(value - f64::from(step_y) * delta);
                let payload = json!({ "value": next });
                if let Some(act) = &change_act {
                    let merged = merge_event_payload(act.payload.as_ref(), payload.clone());
                    sink.dispatch_action(&ext, &act.handler, merged);
                }
                if let Some(act) = &commit_act {
                    let merged = merge_event_payload(act.payload.as_ref(), payload);
                    sink.dispatch_action(&ext, &act.handler, merged);
                }
                true
            },
        );
    }

    let container = apply_node_style(
        container,
        &props.style,
        node_key,
        ctx,
        look,
        true,
        true,
        true,
    );
    apply_action_binding(
        container,
        &props.events,
        node_key,
        ext_id,
        ctx,
        dispatch,
        ActionWireOptions {
            wire_press: !disabled,
            wire_key: !disabled,
            disabled,
        },
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "progress bar carries fraction, tick marker, pulsing state, height, and track/bar colors"
)]
fn render_progress_node(
    props: &NodeProps,
    fraction: f32,
    tick: Option<f32>,
    pulsing: bool,
    height: Option<f32>,
    color: Option<&str>,
    track_color: Option<&str>,
    ctx: &RenderViewCtx,
    look: &Look,
) -> El {
    let kit = &look.kit;
    let clamped = if fraction.is_finite() {
        fraction.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let rail_h = height
        .or(props.style.height)
        .filter(|h| h.is_finite())
        .unwrap_or(6.0)
        .max(2.0);
    let rail_radius = match props.style.radius.filter(|r| r.is_finite()) {
        Some(r) => ctx.effective_radius(r),
        None => ctx.effective_pill_radius(rail_h * 0.5),
    };
    let bar_fill = color
        .or(props.style.color.as_deref())
        .and_then(|tok| resolve_color(tok, look))
        .unwrap_or(kit.c.bg_accent);
    let bg_fill = track_color
        .or(props.style.bg.as_deref())
        .and_then(|tok| resolve_color(tok, look))
        .unwrap_or(look.fill.muted);

    let mut fill_row = row()
        .w_full()
        .min_w(0.0)
        .h(rail_h)
        .clip_rounded(rail_radius);
    if clamped > 0.0 {
        let mut fill_bar = el()
            .key("progress-fill")
            .grow(clamped)
            .min_w(0.0)
            .h(rail_h)
            .radius(rail_radius)
            .fill(bar_fill);
        if pulsing && !ctx.reduce_motion && !ctx.suppress_loops {
            fill_bar = fill_bar.a11y_hidden().cycle(Cycle {
                period: 2.094,
                phase: 0.0,
                stops: PROGRESS_PULSE_STOPS,
                still: 1.0,
                fps: 30.0,
            });
        }
        fill_row = fill_row.child(fill_bar);
    }
    if clamped < 1.0 {
        fill_row = fill_row.child(el().grow(1.0 - clamped).min_w(0.0).h(rail_h));
    }

    let mut rail = el()
        .role("progressbar")
        .range_value(f64::from(clamped), 0.0, 1.0)
        .w_full()
        .min_w(0.0)
        .h(rail_h)
        .radius(rail_radius)
        .fill(bg_fill)
        .child(fill_row);

    if let Some(tick_pos) = tick.filter(|t| t.is_finite()) {
        let t = tick_pos.clamp(0.0, 1.0);
        let mut tick_overlay = row()
            .absolute(0.0, -2.0)
            .w_full()
            .h(rail_h + 4.0)
            .items_center();
        if t > 0.0 {
            tick_overlay = tick_overlay.child(el().grow(t));
        }
        tick_overlay = tick_overlay.child(
            el().w(2.0)
                .h(rail_h + 4.0)
                .radius(ctx.effective_pill_radius(1.0))
                .fill(kit.c.text_strong),
        );
        if t < 1.0 {
            tick_overlay = tick_overlay.child(el().grow(1.0 - t));
        }
        rail = rail.child(tick_overlay);
    }

    rail
}

#[expect(
    clippy::too_many_arguments,
    reason = "panel hero forwards icon, font family, custom icon size, title, subtitle, and trailing child"
)]
fn render_panel_hero_node(
    icon_opt: Option<&str>,
    icon_font_family: Option<&str>,
    icon_size: Option<f32>,
    title: &str,
    subtitle: Option<&str>,
    trailing: Option<El>,
    node_key: &str,
    ctx: &RenderViewCtx,
    look: &Look,
) -> El {
    let glyph = icon_opt.map(|ic| {
        if icon_font_family == Some(OMARCHY_ICON_FONT_FAMILY) {
            BarGlyph::OmarchyIcon(ic)
        } else if let Some(svg_icon) = resolve_named_icon(ic, look) {
            BarGlyph::Svg(svg_icon)
        } else {
            BarGlyph::NerdFont(ic)
        }
    });

    if let Some(custom_sz) = icon_size
        && let Some(g) = glyph
    {
        let kit = &look.kit;
        let box_sz = (custom_sz + 12.0).max(40.0);
        let hero_metrics = BarMetrics {
            icon_canvas: box_sz - 4.0,
            icon_size: custom_sz,
            icon_font: custom_sz,
            ..BarMetrics::default()
        };
        let mut text_col = col().grow(1.0).min_w(0.0).gap(2.0).child(
            text(title)
                .font(ctx.scale_text_style(look.ty.title))
                .color(kit.c.text_strong)
                .truncate(),
        );
        if let Some(sub) = subtitle
            && !sub.is_empty()
        {
            text_col = text_col.child(
                text(sub)
                    .font(ctx.scale_text_style(kit.ty.small))
                    .color(kit.c.text_muted)
                    .truncate(),
            );
        }
        let mut hero = row()
            .key(node_key)
            .w_full()
            .min_w(0.0)
            .gap(12.0)
            .items_center()
            .child(
                el().size(box_sz, box_sz)
                    .center()
                    .radius(ctx.effective_radius(look.round(6.0)))
                    .fill(kit.alpha(kit.c.bg_accent, 0.14))
                    .border(1.0, kit.alpha(kit.c.bg_accent, 0.28))
                    .child(optical_glyph(g, &hero_metrics, kit.c.text_accent)),
            )
            .child(text_col);
        if let Some(right) = trailing {
            hero = hero.child(right);
        }
        return hero;
    }

    panel_hero_styled(
        node_key,
        glyph,
        title,
        subtitle,
        trailing,
        look,
        ctx.panel_style(),
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "menu row variant carries subtitle, icon, trailing text, checked, submenu, disabled, and danger"
)]
fn render_menu_row_node(
    props: &NodeProps,
    label: &str,
    subtitle: Option<&str>,
    icon_opt: Option<&str>,
    trailing_text: Option<&str>,
    checked: bool,
    has_submenu: bool,
    disabled: bool,
    danger: bool,
    node_key: &str,
    ext_id: &str,
    ctx: &RenderViewCtx,
    look: &Look,
    dispatch: &Arc<dyn LuauActionSink>,
) -> El {
    let glyph = icon_opt.map(|ic| {
        if let Some(svg_icon) = resolve_named_icon(ic, look) {
            BarGlyph::Svg(svg_icon)
        } else {
            BarGlyph::NerdFont(ic)
        }
    });

    let composed_trailing: Option<String> = match (trailing_text, has_submenu) {
        (Some(t), true) if !t.is_empty() => Some(format!("{t} ›")),
        (Some(t), false) if !t.is_empty() => Some(t.to_owned()),
        (None | Some(""), true) => Some("›".to_owned()),
        _ => None,
    };

    let press_act = props.events.on_press.clone();
    let sink = Arc::clone(dispatch);
    let ext = ext_id.to_owned();

    let mut item = if subtitle.is_none() && !danger {
        menu_row_styled(
            MenuRowSpec {
                key: node_key,
                label,
                trailing: composed_trailing.as_deref(),
                glyph: glyph.or_else(|| checked.then_some(BarGlyph::Lucide(IconName::Check))),
                selected: checked,
                disabled,
            },
            look,
            ctx.panel_style(),
            move |_host: &mut SurfaceHost| {
                if let Some(act) = &press_act {
                    sink.dispatch_action(
                        &ext,
                        &act.handler,
                        act.payload.clone().unwrap_or(serde_json::Value::Null),
                    );
                }
            },
        )
    } else {
        let kit = &look.kit;
        let fg = if disabled {
            kit.c.text_faint
        } else if danger {
            kit.c.danger.fg
        } else if checked {
            kit.c.text_accent
        } else {
            kit.c.text_base
        };
        let fill = if checked {
            kit.alpha(kit.c.bg_accent, 0.14)
        } else {
            Color::TRANSPARENT
        };

        let mut text_col = col().grow(1.0).min_w(0.0).gap(1.0).child(
            text(label)
                .font(ctx.scale_text_style(kit.ty.ui_compact))
                .color(fg)
                .truncate(),
        );
        if let Some(sub) = subtitle
            && !sub.is_empty()
        {
            text_col = text_col.child(
                text(sub)
                    .font(ctx.scale_text_style(kit.ty.small))
                    .color(kit.c.text_muted)
                    .truncate(),
            );
        }

        let mut r = row()
            .key(node_key)
            .role("menuitem")
            .label(label)
            .w_full()
            .min_h(if subtitle.is_some() { 38.0 } else { 30.0 })
            .px(10.0)
            .py(4.0)
            .gap(8.0)
            .items_center()
            .radius(ctx.effective_radius(look.round(5.0)))
            .fill(fill);

        if let Some(g) = glyph.or_else(|| checked.then_some(BarGlyph::Lucide(IconName::Check))) {
            r = r.child(optical_glyph(g, &BarMetrics::default(), fg));
        }
        r = r.child(text_col);
        if let Some(right_txt) = composed_trailing.as_deref() {
            r = r.child(
                text(right_txt)
                    .font(ctx.scale_text_style(kit.ty.small))
                    .color(if danger {
                        kit.c.danger.fg
                    } else if checked {
                        kit.c.text_accent
                    } else {
                        kit.c.text_muted
                    }),
            );
        }

        if disabled {
            r = r.disabled(true).opacity(0.45);
        } else {
            r = r
                .hover_fill(if danger {
                    kit.danger_hover()
                } else {
                    kit.c.hover
                })
                .press_fill(kit.c.pressed)
                .cursor(Cursor::Pointer)
                .on_press(move |_host: &mut SurfaceHost| {
                    if let Some(act) = &press_act {
                        sink.dispatch_action(
                            &ext,
                            &act.handler,
                            act.payload.clone().unwrap_or(serde_json::Value::Null),
                        );
                    }
                });
        }
        r
    };

    item = apply_node_style(item, &props.style, node_key, ctx, look, true, true, true);
    apply_action_binding(
        item,
        &props.events,
        node_key,
        ext_id,
        ctx,
        dispatch,
        ActionWireOptions::without_press(disabled),
    )
}

fn render_canvas_node(
    props: &NodeProps,
    width: f32,
    height: f32,
    ops: &[CanvasOp],
    node_key: &str,
    ctx: &RenderViewCtx,
    look: &Look,
) -> El {
    let w = if width.is_finite() {
        width.max(1.0)
    } else {
        1.0
    };
    let h = if height.is_finite() {
        height.max(1.0)
    } else {
        1.0
    };
    let clip_r = ctx.effective_radius(
        props
            .style
            .radius
            .filter(|r| r.is_finite())
            .unwrap_or(0.0)
            .max(0.0),
    );

    let mut root = el().key(node_key).size(w, h).clip_rounded(clip_r);

    // Emit contiguous vector batches, Text, and Pixels in exact declaration (painter's) order so
    // vector overlays drawn after Pixels/Text remain visible on top.
    for (layer_idx, layer) in partition_canvas_layers(ops).into_iter().enumerate() {
        match layer {
            CanvasLayerKind::VectorBatch { start, end } => {
                let shape = build_canvas_shape_with_corner_radius(
                    w,
                    h,
                    &ops[start..end],
                    look,
                    ctx.corner_radius,
                );
                if !shape.is_empty() {
                    root = root.child(
                        el().key(format!("{node_key}-vec-{layer_idx}"))
                            .absolute(0.0, 0.0)
                            .size(w, h)
                            .child(canvas(shape).size(w, h)),
                    );
                }
            }
            CanvasLayerKind::Text(idx) => {
                if let Some(CanvasOp::Text {
                    x,
                    y,
                    text: content,
                    color,
                    font_size,
                    font_family,
                    align,
                }) = ops.get(idx)
                {
                    if !x.is_finite() || !y.is_finite() {
                        continue;
                    }
                    let raw_sz = font_size
                        .filter(|v| v.is_finite() && *v > 0.0)
                        .unwrap_or(11.0);
                    let sz = ctx.effective_font_size(raw_sz);
                    let mut ts = TextStyle::new(sz, 400.0);
                    if let Some(fam) = font_family.as_deref() {
                        ts = ts.family(resolve_font_family(fam));
                    }
                    let ink = color
                        .as_deref()
                        .and_then(|tok| resolve_color(tok, look))
                        .unwrap_or(look.kit.c.text_strong);
                    let rune_align = match align {
                        TextAlign::Left => RuneAlign::Start,
                        TextAlign::Center => RuneAlign::Center,
                        TextAlign::Right => RuneAlign::End,
                    };
                    let est_w = content.chars().count() as f32 * sz * 0.6;
                    let adj_x = match align {
                        TextAlign::Left => *x,
                        TextAlign::Center => *x - est_w * 0.5,
                        TextAlign::Right => *x - est_w,
                    };
                    root = root.child(
                        el().key(format!("{node_key}-txt-{idx}"))
                            .absolute(adj_x, *y)
                            .child(text(content).font(ts).color(ink).align(rune_align)),
                    );
                }
            }
            CanvasLayerKind::Pixels(idx) => {
                if let Some(CanvasOp::Pixels {
                    x,
                    y,
                    width: pw,
                    height: ph,
                    draw_width,
                    draw_height,
                    rgba,
                }) = ops.get(idx)
                {
                    if !x.is_finite() || !y.is_finite() {
                        continue;
                    }
                    let expected = (*pw as usize)
                        .saturating_mul(*ph as usize)
                        .saturating_mul(4);
                    if *pw == 0 || *ph == 0 || rgba.len() != expected {
                        continue;
                    }
                    let pixels = Pixels::new();
                    pixels.set(*pw, *ph, rgba.clone());
                    let dw = draw_width
                        .filter(|v| v.is_finite())
                        .unwrap_or(*pw as f32)
                        .max(1.0);
                    let dh = draw_height
                        .filter(|v| v.is_finite())
                        .unwrap_or(*ph as f32)
                        .max(1.0);
                    root = root.child(
                        el().key(format!("{node_key}-px-{idx}"))
                            .absolute(*x, *y)
                            .size(dw, dh)
                            .pixels_fit(&pixels, SurfaceFit::Fill),
                    );
                }
            }
        }
    }

    root
}

// ============================================================================
// Shared Style, Event & Child Helpers
// ============================================================================

trait KitExt {
    fn danger_hover(&self) -> Color;
}

impl KitExt for rune_kit::Kit {
    fn danger_hover(&self) -> Color {
        self.alpha(self.c.danger.fg, 0.16)
    }
}

fn node_props(node: &ViewNode) -> &NodeProps {
    match node {
        ViewNode::Row { props, .. }
        | ViewNode::Col { props, .. }
        | ViewNode::Stack { props, .. }
        | ViewNode::Spacer { props, .. }
        | ViewNode::Scroll { props, .. }
        | ViewNode::Grid { props, .. }
        | ViewNode::Box { props, .. }
        | ViewNode::BarIconButton { props, .. }
        | ViewNode::Text { props, .. }
        | ViewNode::Icon { props, .. }
        | ViewNode::Marquee { props, .. }
        | ViewNode::Image { props, .. }
        | ViewNode::Dot { props, .. }
        | ViewNode::Button { props, .. }
        | ViewNode::Toggle { props, .. }
        | ViewNode::Slider { props, .. }
        | ViewNode::Dropdown { props, .. }
        | ViewNode::Segmented { props, .. }
        | ViewNode::TextField { props, .. }
        | ViewNode::NumberField { props, .. }
        | ViewNode::Progress { props, .. }
        | ViewNode::PanelHero { props, .. }
        | ViewNode::SectionHeader { props, .. }
        | ViewNode::Separator { props, .. }
        | ViewNode::MenuRow { props, .. }
        | ViewNode::Canvas { props, .. } => props,
    }
}

fn stable_node_key(ext_id: &str, path: &str, explicit_key: Option<&str>) -> String {
    match explicit_key {
        Some(k) if !k.is_empty() => format!("{ext_id}:{k}"),
        _ => format!("{ext_id}:n{path}"),
    }
}

fn render_ordered_children(
    children: &[ViewNode],
    ext_id: &str,
    path: &str,
    ctx: &RenderViewCtx,
    look: &Look,
    dispatch: &Arc<dyn LuauActionSink>,
) -> Vec<El> {
    let has_z = children
        .iter()
        .any(|c| node_props(c).style.z_index.is_some());
    if !has_z {
        return children
            .iter()
            .enumerate()
            .map(|(idx, child)| {
                render_node_at(child, ext_id, &format!("{path}.{idx}"), ctx, look, dispatch)
            })
            .collect();
    }

    let mut indexed: Vec<(usize, i32, &ViewNode)> = children
        .iter()
        .enumerate()
        .map(|(idx, child)| (idx, node_props(child).style.z_index.unwrap_or(0), child))
        .collect();
    indexed.sort_by_key(|&(_, z, _)| z);

    indexed
        .into_iter()
        .map(|(idx, _, child)| {
            render_node_at(child, ext_id, &format!("{path}.{idx}"), ctx, look, dispatch)
        })
        .collect()
}

#[derive(Clone, Copy, Debug)]
struct ActionWireOptions {
    wire_press: bool,
    wire_key: bool,
    disabled: bool,
}

impl ActionWireOptions {
    const fn all() -> Self {
        Self {
            wire_press: true,
            wire_key: true,
            disabled: false,
        }
    }

    const fn without_press(disabled: bool) -> Self {
        Self {
            wire_press: false,
            wire_key: !disabled,
            disabled,
        }
    }
}

fn finish_element(
    element: El,
    props: &NodeProps,
    node_key: &str,
    ext_id: &str,
    ctx: &RenderViewCtx,
    look: &Look,
    dispatch: &Arc<dyn LuauActionSink>,
) -> El {
    let styled = apply_node_style(element, &props.style, node_key, ctx, look, true, true, true);
    apply_action_binding(
        styled,
        &props.events,
        node_key,
        ext_id,
        ctx,
        dispatch,
        ActionWireOptions::all(),
    )
}

/// Resolves a declarative [`SpringSpec`] into a native Rune [`Spring`], automatically collapsing
/// to [`Spring::NONE`] when `reduce_motion` is `true`.
#[must_use]
pub fn resolve_spring_spec(spec: &SpringSpec, reduce_motion: bool) -> Spring {
    if reduce_motion {
        return Spring::NONE;
    }
    match spec {
        SpringSpec::Preset(name) => match name.trim().to_ascii_lowercase().as_str() {
            "none" => Spring::NONE,
            "instant" => Spring::new(0.1, 0.0),
            "snap" | "snappy" | "quick" => Spring::new(0.25, 0.0),
            "settle" | "default" => Spring::new(0.3, 0.0),
            "reflow" | "calm" => Spring::new(0.4, 0.0),
            "glide" | "smooth" => Spring::new(0.32, 0.0),
            "morph" => Spring::new(0.3, 0.16),
            "pop" | "playful" => Spring::new(0.25, 0.15),
            "drift" | "slow" => Spring::new(0.85, 0.0),
            _ => Spring::new(0.3, 0.0),
        },
        SpringSpec::Custom { duration, bounce } => {
            if !duration.is_finite() || *duration <= 0.0 {
                return Spring::NONE;
            }
            let safe_duration = duration.clamp(1e-4, 9_999.0);
            let safe_bounce = if bounce.is_finite() {
                bounce.clamp(-0.999, 0.999)
            } else {
                0.0
            };
            Spring::new(safe_duration, safe_bounce)
        }
    }
}

fn build_transition(
    spec: &TransitionSpec,
    reduce_motion: bool,
) -> (Transition, Option<(Spring, Spring)>) {
    if reduce_motion {
        return (Transition::none(), None);
    }
    let mut eff = Effect::IDENTITY;
    if let Some(op) = spec.opacity
        && op.is_finite()
    {
        eff.opacity = op.clamp(0.0, 1.0);
    }
    if let Some(sc) = spec.scale
        && sc.is_finite()
        && sc > 0.0
    {
        eff.scale = sc;
        if sc < 0.9 {
            eff.small_scale = true;
        }
    }
    if spec.offset_x.is_some() || spec.offset_y.is_some() {
        let ox = spec.offset_x.filter(|v| v.is_finite()).unwrap_or(0.0);
        let oy = spec.offset_y.filter(|v| v.is_finite()).unwrap_or(0.0);
        eff.offset = Vec2::new(ox, oy);
    }
    if let Some(blur) = spec.blur
        && blur.is_finite()
        && blur >= 0.0
    {
        eff.blur = blur;
    }

    let enter_spring = spec
        .enter_spring
        .as_ref()
        .map(|s| resolve_spring_spec(s, false))
        .unwrap_or_else(|| Spring::new(0.3, 0.0));
    let exit_spring = spec
        .exit_spring
        .as_ref()
        .map(|s| resolve_spring_spec(s, false))
        .unwrap_or_else(|| {
            if spec.enter_spring.is_some() {
                if enter_spring == Spring::NONE {
                    Spring::NONE
                } else {
                    SpringPair::with_exit_ratio(enter_spring, 0.8).exit
                }
            } else {
                Spring::new(0.24, 0.0)
            }
        });
    let explicit_springs = (spec.enter_spring.is_some() || spec.exit_spring.is_some())
        .then_some((enter_spring, exit_spring));
    let transition = Transition {
        insertion: eff,
        removal: eff,
        pop_layout: true,
        springs: SpringPair::new(enter_spring, exit_spring),
    };
    (transition, explicit_springs)
}

#[expect(
    clippy::too_many_arguments,
    reason = "node styling lowers layout, paint, motion, transform, and host surface effects"
)]
fn apply_node_style(
    mut element: El,
    style: &NodeStyle,
    node_key: &str,
    ctx: &RenderViewCtx,
    look: &Look,
    apply_bg: bool,
    apply_border: bool,
    apply_radius: bool,
) -> El {
    if let Some(w) = style.width {
        element = element.w(w);
    }
    if let Some(h) = style.height {
        element = element.h(h);
    }
    if let Some(min_w) = style.min_width {
        element = element.min_w(min_w);
    }
    if let Some(max_w) = style.max_width {
        element = element.max_w(max_w);
    }
    if let Some(min_h) = style.min_height {
        element = element.min_h(min_h);
    }
    if let Some(max_h) = style.max_height {
        element = element.max_h(max_h);
    }
    if let Some(flex) = style.flex
        && flex > 0.0
    {
        element = element.grow(flex);
    }
    if let Some(pad) = style.padding {
        element = element
            .pt(pad.top)
            .pr(pad.right)
            .pb(pad.bottom)
            .pl(pad.left);
    }
    if let Some(margin) = style.margin {
        if margin.top != 0.0 {
            element = element.mt(margin.top);
        }
        if margin.right != 0.0 {
            element = element.mr(margin.right);
        }
        if margin.bottom != 0.0 {
            element = element.mb(margin.bottom);
        }
        if margin.left != 0.0 {
            element = element.ml(margin.left);
        }
    }
    if let Some(gap) = style.gap {
        element = element.gap(gap);
    }
    if let Some(align) = style.align {
        element = match align {
            NodeAlign::Start => element.items_start(),
            NodeAlign::Center => element.items_center(),
            NodeAlign::End => element.items_end(),
            NodeAlign::Stretch => element.items_stretch(),
        };
    }
    if let Some(justify) = style.justify {
        element = match justify {
            Justify::Start => element.justify_start(),
            Justify::Center => element.justify_center(),
            Justify::End => element.justify_end(),
            Justify::SpaceBetween => element.justify_between(),
            Justify::SpaceAround => element.justify_around(),
            Justify::SpaceEvenly => element.justify_evenly(),
        };
    }
    if style.x.is_some() || style.y.is_some() {
        let x = style.x.filter(|v| v.is_finite()).unwrap_or(0.0);
        let y = style.y.filter(|v| v.is_finite()).unwrap_or(0.0);
        element = element.absolute(x, y);
    }
    if style.translate_x.is_some() || style.translate_y.is_some() {
        let tx = style.translate_x.filter(|v| v.is_finite()).unwrap_or(0.0);
        let ty = style.translate_y.filter(|v| v.is_finite()).unwrap_or(0.0);
        element = element.offset(tx, ty);
    }
    if let Some(s) = style.scale
        && s.is_finite()
        && s > 0.0
    {
        element = element.scale(s);
    }
    if let Some(deg) = style.rotate_deg
        && deg.is_finite()
    {
        element = element.rotate(deg.to_radians());
    }
    if let Some([ox, oy]) = style.origin
        && ox.is_finite()
        && oy.is_finite()
    {
        element = element.origin(ox, oy);
    }
    if let Some(ps) = style.press_scale
        && ps.is_finite()
        && ps > 0.0
    {
        element = element.press_scale(ps);
    }
    if let Some(z) = style.z_index {
        let clamped = z.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
        element = element.paint_order(clamped);
    }
    if style.raise {
        element = element.raise();
    }
    if style.cache {
        element = element.cache();
    }
    if let Some(spec) = &style.motion {
        element = element.motion(resolve_spring_spec(spec, ctx.reduce_motion));
    }
    if let Some(spec) = &style.transition {
        let (transition, explicit_springs) = build_transition(spec, ctx.reduce_motion);
        element = element.transition(transition);
        if let Some((enter, exit)) = explicit_springs {
            element = element.transition_motion(enter, exit);
        }
        if spec.enter_in_instant {
            element = element.enter_in_instant();
        }
    }
    if let Some(matched_id) = style.matched_id.as_deref()
        && !matched_id.is_empty()
    {
        element = element.matched(matched_id);
        if style.matched_in_place {
            element = element.matched_in_place();
        }
        if ctx.reduce_motion {
            element = element.matched_motion(Spring::NONE);
        }
    }
    if !ctx.reduce_motion
        && let Some(delay) = style.enter_delay
        && delay.is_finite()
        && delay > 0.0
    {
        element = element.enter_delay(delay);
    }

    let effective_radius = ctx.effective_radius(style.radius.unwrap_or(0.0));
    if apply_radius && let Some(radius) = style.radius {
        element = element.radius(ctx.effective_radius(radius));
    }
    if style.clip {
        element = element.clip_rounded(effective_radius);
    }
    if let Some([l, t, r, b]) = style.clip_fade {
        let ok = |v: f32| if v.is_finite() { v.max(0.0) } else { 0.0 };
        element = element.clip_fade(ok(l), ok(t), ok(r), ok(b));
    }
    if let Some(sigma) = style.backdrop_blur
        && sigma.is_finite()
        && sigma > 0.0
    {
        element = element.backdrop_blur(sigma);
    }
    if let Some(opacity) = style.opacity {
        element = element.opacity(opacity.clamp(0.0, 1.0));
    }

    let anim_slots = usize::from(style.loop_opacity.is_some())
        + usize::from(style.loop_rotate.is_some())
        + usize::from(
            style
                .effect_sequence
                .is_some_and(|s| s.preset != EffectSequencePreset::None),
        );
    if anim_slots > 1 {
        tracing::warn!(
            "ViewNode specifies multiple mutually exclusive native animation slots \
             (loop_opacity / loop_rotate / effect_sequence); only the last one applies"
        );
    }

    if ctx.reduce_motion {
        // Under reduced motion, one-shot `PopUp` lands immediately at its terminal invisible
        // hold pose (`opacity = 0.0`) rather than remaining permanently stuck at `opacity = 1.0`.
        if matches!(
            style.effect_sequence,
            Some(EffectSequenceSpec {
                preset: EffectSequencePreset::PopUp,
                ..
            })
        ) {
            element = element.opacity(0.0);
        }
    } else {
        if !ctx.suppress_loops {
            if let Some(loop_op) = style.loop_opacity {
                let period = if loop_op.period.is_finite() {
                    loop_op.period.clamp(0.1, 3600.0)
                } else {
                    1.5
                };
                let lo = if loop_op.low.is_finite() {
                    loop_op.low.clamp(0.0, 1.0)
                } else {
                    0.5
                };
                let hi = if loop_op.high.is_finite() {
                    loop_op.high.clamp(0.0, 1.0)
                } else {
                    1.0
                };
                let (low, high) = (lo.min(hi), lo.max(hi));
                if let Some(fps) = loop_op.fps.filter(|f| f.is_finite()) {
                    let hz = fps.clamp(1.0, 60.0);
                    if high > 0.0 {
                        let ratio = (low / high).clamp(0.0, 1.0);
                        if high < 1.0 {
                            let base = style.opacity.unwrap_or(1.0).clamp(0.0, 1.0);
                            element = element.opacity(base * high);
                        }
                        element = element.cycle(Cycle {
                            period,
                            phase: 0.0,
                            stops: select_opacity_cycle_stops(ratio),
                            still: 1.0,
                            fps: hz,
                        });
                    } else {
                        element = element.opacity(0.0);
                    }
                } else {
                    element = element.looping(LoopSpec::opacity(f64::from(period), 0.0, low, high));
                }
            }
            if let Some(loop_rot) = style.loop_rotate {
                let period = if loop_rot.period.is_finite() {
                    loop_rot.period.clamp(0.1, 3600.0)
                } else {
                    1.0
                };
                let mut spec = LoopSpec::rotation(f64::from(period));
                if let Some(fps) = loop_rot.fps.filter(|f| f.is_finite()) {
                    spec = spec.fps(fps.clamp(1.0, 60.0));
                }
                element = element.looping(spec);
            }
        }
        if let Some(seq_spec) = style.effect_sequence {
            let suppressed_repeating =
                ctx.suppress_loops && seq_spec.preset == EffectSequencePreset::Jitter;
            if !suppressed_repeating && let Some(seq) = build_effect_sequence(seq_spec) {
                element = element.sequence(seq);
            }
        }
    }
    if apply_bg
        && let Some(bg_tok) = style.bg.as_deref()
        && let Some(bg) = resolve_color(bg_tok, look)
    {
        element = element.fill(bg);
    }
    if let Some(grad) = &style.gradient
        && grad.angle_deg.is_finite()
    {
        let stops: Vec<(f32, Color)> = grad
            .stops
            .iter()
            .filter_map(|stop| {
                if !stop.pos.is_finite() {
                    return None;
                }
                let color = resolve_color(&stop.color, look)?;
                Some((stop.pos.clamp(0.0, 1.0), color))
            })
            .collect();
        if !stops.is_empty() {
            element = element.linear_gradient(grad.angle_deg.to_radians(), &stops);
        }
    }
    if let Some(shadows) = &style.shadow {
        for sh in shadows {
            let Some(color) = resolve_color(&sh.color, look) else {
                continue;
            };
            let ok = |v: f32| if v.is_finite() { v } else { 0.0 };
            element = element.box_shadow(Shadow {
                x: ok(sh.x),
                y: ok(sh.y),
                blur: ok(sh.blur).max(0.0),
                spread: ok(sh.spread),
                color,
                inset: sh.inset,
            });
        }
    }
    if let Some(tok) = style.hover_bg.as_deref()
        && let Some(c) = resolve_color(tok, look)
    {
        element = element.hover_fill(c);
    }
    if let Some(tok) = style.hover_border.as_deref()
        && let Some(c) = resolve_color(tok, look)
    {
        element = element.hover_border(c);
    }

    let managed_by_surface_effects = matches!(
        style.surface_effects,
        Some(SurfaceEffectsRole::Panel | SurfaceEffectsRole::Card)
    );
    if managed_by_surface_effects {
        if let Some(effects) = ctx.effects {
            element = effects.apply_to(element);
            if apply_border && effects.panel_border {
                let explicit_dims = style
                    .width
                    .zip(style.height)
                    .filter(|(w, h)| w.is_finite() && h.is_finite() && *w > 0.0 && *h > 0.0);
                if let (Some(hb), Some((w, h))) = (ctx.hyprland_border.as_ref(), explicit_dims)
                    && hb.is_gradient()
                {
                    element = element.child(hyprland_border_overlay(
                        &format!("{node_key}-hypr-border"),
                        hb,
                        w,
                        h,
                        effective_radius,
                    ));
                } else {
                    let default_border = look
                        .kit
                        .alpha(look.kit.c.std_border, look.kit.c.std_border.a * 0.65);
                    let (bw, bc) = resolve_panel_card_border(1.0, default_border, Some(&effects));
                    if bw > 0.0 {
                        element = element.border(bw, bc);
                    }
                }
            }
            // When `effects.panel_border == false`, intentionally apply ZERO border.
        } else {
            if look.glow.on {
                element = element.shadow(
                    4.0,
                    look.glow.radius,
                    look.glow.color.alpha(look.glow.opacity),
                );
            }
            if apply_border {
                let explicit_dims = style
                    .width
                    .zip(style.height)
                    .filter(|(w, h)| w.is_finite() && h.is_finite() && *w > 0.0 && *h > 0.0);
                if let (Some(hb), Some((w, h))) = (ctx.hyprland_border.as_ref(), explicit_dims)
                    && hb.is_gradient()
                {
                    element = element.child(hyprland_border_overlay(
                        &format!("{node_key}-hypr-border"),
                        hb,
                        w,
                        h,
                        effective_radius,
                    ));
                } else if let Some(hb) = ctx.hyprland_border.as_ref() {
                    if hb.width.is_finite() && hb.width > 0.0 {
                        element = element.border(hb.width, hb.solid_color());
                    }
                } else {
                    let default_border = look
                        .kit
                        .alpha(look.kit.c.std_border, look.kit.c.std_border.a * 0.65);
                    element = element.border(1.0, default_border);
                }
            }
        }
    } else if apply_border
        && (style.border_width.is_some_and(|w| w > 0.0) || style.border_color.is_some())
    {
        let bw = style.border_width.unwrap_or(1.0).max(0.0);
        if bw > 0.0 {
            let bc = style
                .border_color
                .as_deref()
                .and_then(|tok| resolve_color(tok, look))
                .unwrap_or(look.kit.c.border_base);
            element = element.border(bw, bc);
        }
    }
    element
}

fn apply_action_binding(
    mut element: El,
    events: &ActionBinding,
    node_key: &str,
    ext_id: &str,
    ctx: &RenderViewCtx,
    dispatch: &Arc<dyn LuauActionSink>,
    opts: ActionWireOptions,
) -> El {
    element = element.key(node_key);

    if events.hit_region {
        element = element.hit();
    }

    if !opts.disabled
        && opts.wire_press
        && let Some(act) = &events.on_press
    {
        let sink = Arc::clone(dispatch);
        let ext = ext_id.to_owned();
        let handler = act.handler.clone();
        let payload = act.payload.clone().unwrap_or(serde_json::Value::Null);
        element = element
            .cursor(Cursor::Pointer)
            .on_press(move |_host: &mut SurfaceHost| {
                sink.dispatch_action(&ext, &handler, payload.clone());
            });
    }

    if !opts.disabled
        && let Some(act) = &events.on_secondary_press
    {
        let sink = Arc::clone(dispatch);
        let ext = ext_id.to_owned();
        let handler = act.handler.clone();
        let base_payload = act.payload.clone();
        element = element.on_secondary_press(
            move |_host: &mut SurfaceHost, press: PointerPress, _tx: &mut Tx| {
                let merged = merge_event_payload(
                    base_payload.as_ref(),
                    json!({ "x": press.x, "y": press.y }),
                );
                sink.dispatch_action(&ext, &handler, merged);
            },
        );
    }

    if !opts.disabled
        && let Some(act) = &events.on_middle_press
    {
        let sink = Arc::clone(dispatch);
        let ext = ext_id.to_owned();
        let handler = act.handler.clone();
        let payload = act.payload.clone().unwrap_or(serde_json::Value::Null);
        element = element.on_middle_press(move |_host: &mut SurfaceHost, _tx: &mut Tx| {
            sink.dispatch_action(&ext, &handler, payload.clone());
        });
    }

    if !opts.disabled
        && let Some(act) = &events.on_double_press
    {
        let sink = Arc::clone(dispatch);
        let ext = ext_id.to_owned();
        let handler = act.handler.clone();
        let payload = act.payload.clone().unwrap_or(serde_json::Value::Null);
        element = element.on_double_press(move |_host: &mut SurfaceHost| {
            sink.dispatch_action(&ext, &handler, payload.clone());
        });
    }

    if !opts.disabled
        && let Some(act) = &events.on_wheel
    {
        let sink = Arc::clone(dispatch);
        let ext = ext_id.to_owned();
        let handler = act.handler.clone();
        let base_payload = act.payload.clone();
        let accum_map = Arc::clone(&ctx.wheel_accum);
        let key_owned = node_key.to_owned();
        element = element.on_wheel(
            move |_host: &mut SurfaceHost, ev: WheelEvent, _tx: &mut Tx| -> bool {
                let (step_x, step_y) = {
                    let mut map = accum_map
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    map.entry(key_owned.clone()).or_default().push(&ev)
                };
                if step_x == 0 && step_y == 0 {
                    return true;
                }
                let direction = if step_y != 0 {
                    if step_y > 0 { "down" } else { "up" }
                } else if step_x > 0 {
                    "right"
                } else {
                    "left"
                };
                let merged = merge_event_payload(
                    base_payload.as_ref(),
                    json!({
                        "dx": ev.dx,
                        "dy": ev.dy,
                        "step_x": step_x,
                        "step_y": step_y,
                        "steps": if step_y != 0 { step_y } else { step_x },
                        "direction": direction,
                        "precise": ev.precise,
                        "notch": ev.notch,
                    }),
                );
                sink.dispatch_action(&ext, &handler, merged);
                true
            },
        );
    }

    if !opts.disabled
        && let Some(act) = &events.on_drag
    {
        let sink = Arc::clone(dispatch);
        let ext = ext_id.to_owned();
        let handler = act.handler.clone();
        let base_payload = act.payload.clone();
        element = element.on_drag(
            move |_host: &mut SurfaceHost, drag: &mut Drag, _tx: &mut Tx| {
                let merged = merge_event_payload(
                    base_payload.as_ref(),
                    json!({
                        "phase": drag_phase_str(drag.phase),
                        "x": drag.x,
                        "y": drag.y,
                        "w": drag.w,
                        "h": drag.h,
                        "start_x": drag.start_x,
                        "start_y": drag.start_y,
                        "dx": drag.dx,
                        "dy": drag.dy,
                        "cancelled": drag.cancelled(),
                    }),
                );
                sink.dispatch_action(&ext, &handler, merged);
            },
        );
    }

    if !opts.disabled
        && opts.wire_key
        && let Some(act) = &events.on_key
    {
        let sink = Arc::clone(dispatch);
        let ext = ext_id.to_owned();
        let handler = act.handler.clone();
        let base_payload = act.payload.clone();
        element = element.on_key(
            move |_host: &mut SurfaceHost, ev: &KeyEvent, tx: &mut Tx| -> bool {
                let merged = merge_event_payload(
                    base_payload.as_ref(),
                    key_event_to_json_with_repeat(ev, tx.key_repeat()),
                );
                sink.dispatch_action(&ext, &handler, merged);
                true
            },
        );
    }

    // Capture layout rects whenever a tooltip or hover handler is attached.
    if events.tooltip.is_some() {
        let rects = Arc::clone(&ctx.layout_rects);
        let sink = Arc::clone(dispatch);
        let ext = ext_id.to_owned();
        let key_owned = node_key.to_owned();
        element = element.on_layout(move |_host: &mut SurfaceHost, rect: [f32; 4]| {
            let logical = LogicalRect::from_array(rect);
            rects
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(key_owned.clone(), logical);
            sink.on_layout(&ext, &key_owned, logical);
        });
    }

    // Combine tooltip hover + explicit `on_hover_change` into a single Rune handler so neither
    // overwrites the other. Disabled controls still surface tooltips while suppressing hover actions.
    let active_hover_act = if opts.disabled {
        None
    } else {
        events.on_hover_change.clone()
    };
    if events.tooltip.is_some() || active_hover_act.is_some() {
        let tooltip_text = events.tooltip.clone();
        let hover_act = active_hover_act;
        let rects = Arc::clone(&ctx.layout_rects);
        let sink = Arc::clone(dispatch);
        let ext = ext_id.to_owned();
        let key_owned = node_key.to_owned();
        let monitor_global_id = ctx.monitor_global_id;

        element =
            element.on_hover_change(move |host: &mut SurfaceHost, hovered: bool, _tx: &mut Tx| {
                if let Some(tip) = &tooltip_text {
                    let captured = rects
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .get(&key_owned)
                        .copied();
                    sink.on_tooltip_hover(&ext, &key_owned, tip, hovered, captured);
                    if hovered {
                        let anchor = captured.unwrap_or_default().to_array();
                        host.dispatch(ShellAction::ShowTooltip {
                            owner_id: key_owned.clone(),
                            text: tip.clone(),
                            anchor_rect: anchor,
                            monitor_global_id: monitor_global_id.or(host.ctx.monitor_global_id),
                        });
                    } else {
                        host.dispatch(ShellAction::HideTooltip {
                            owner_id: Some(key_owned.clone()),
                        });
                    }
                }
                if let Some(act) = &hover_act {
                    let merged =
                        merge_event_payload(act.payload.as_ref(), json!({ "hovered": hovered }));
                    sink.dispatch_action(&ext, &act.handler, merged);
                }
            });
    }

    element
}

const fn drag_phase_str(phase: Phase) -> &'static str {
    match phase {
        Phase::Down => "down",
        Phase::Move => "move",
        Phase::Up => "up",
    }
}

/// Converts a Rune [`KeyEvent`] into a structured JSON payload forwarded to Luau extensions
/// (`repeat` defaults to `false`; prefer [`key_event_to_json_with_repeat`] when a Rune [`Tx`] is
/// available).
#[must_use]
pub fn key_event_to_json(ev: &KeyEvent) -> serde_json::Value {
    key_event_to_json_with_repeat(ev, false)
}

/// Converts a Rune [`KeyEvent`] and key-repeat flag (`tx.key_repeat()`) into a structured JSON
/// payload forwarded to Luau extensions.
#[must_use]
pub fn key_event_to_json_with_repeat(ev: &KeyEvent, repeat: bool) -> serde_json::Value {
    let (key_name, nav_hint, text_val) = describe_key(&ev.key);
    json!({
        "key": key_name,
        "nav": nav_hint,
        "text": text_val,
        "shift": ev.mods.shift,
        "ctrl": ev.mods.ctrl,
        "alt": ev.mods.alt,
        "meta": ev.mods.logo,
        "super": ev.mods.logo,
        "repeat": repeat,
    })
}

/// Maps a Rune [`Key`] into `(canonical_key_name, optional_nav_hint, optional_text)`.
#[must_use]
pub fn describe_key(key: &Key) -> (String, Option<&'static str>, Option<String>) {
    match key {
        Key::Escape => ("Escape".to_owned(), Some("dismiss"), None),
        Key::Enter => ("Enter".to_owned(), Some("activate"), None),
        Key::Tab => ("Tab".to_owned(), Some("cycle"), None),
        Key::Backspace => ("Backspace".to_owned(), None, None),
        Key::Delete => ("Delete".to_owned(), None, None),
        Key::Up => ("Up".to_owned(), Some("up"), None),
        Key::Down => ("Down".to_owned(), Some("down"), None),
        Key::Left => ("Left".to_owned(), Some("left"), None),
        Key::Right => ("Right".to_owned(), Some("right"), None),
        Key::Home => ("Home".to_owned(), Some("first"), None),
        Key::End => ("End".to_owned(), Some("last"), None),
        Key::PageUp => ("PageUp".to_owned(), Some("page_up"), None),
        Key::PageDown => ("PageDown".to_owned(), Some("page_down"), None),
        Key::Text(s) if s == " " => ("Space".to_owned(), Some("activate"), Some(s.clone())),
        Key::Text(s) if s == "j" => ("j".to_owned(), Some("down"), Some(s.clone())),
        Key::Text(s) if s == "k" => ("k".to_owned(), Some("up"), Some(s.clone())),
        Key::Text(s) if s == "h" => ("h".to_owned(), Some("left"), Some(s.clone())),
        Key::Text(s) if s == "l" => ("l".to_owned(), Some("right"), Some(s.clone())),
        Key::Text(s) => (s.clone(), None, Some(s.clone())),
        Key::Function(n) => (format!("F{n}"), None, None),
        Key::Command(c) => (format!("Command+{c}"), None, None),
        other => (format!("{other:?}"), None, None),
    }
}

/// Merges a static [`ActionRef`] payload with runtime event metadata.
///
/// If both are JSON objects, the event fields are merged on top of the static payload without
/// losing the static keys. Otherwise, if a static payload exists alongside event data, it is
/// preserved under `"context"`.
#[must_use]
pub fn merge_event_payload(
    static_payload: Option<&serde_json::Value>,
    event_data: serde_json::Value,
) -> serde_json::Value {
    match (static_payload, event_data) {
        (None | Some(serde_json::Value::Null), ev) => ev,
        (Some(serde_json::Value::Object(base)), serde_json::Value::Object(extra)) => {
            let mut merged = base.clone();
            for (k, v) in extra {
                merged.insert(k, v);
            }
            serde_json::Value::Object(merged)
        }
        (Some(base), serde_json::Value::Object(mut extra)) => {
            extra.insert("context".to_owned(), base.clone());
            serde_json::Value::Object(extra)
        }
        (Some(base), _) => base.clone(),
    }
}
