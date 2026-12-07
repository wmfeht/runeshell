//! Dedicated native Rune Wayland toast overlay surface ([`NotificationToastSurface`]) and
//! bounded [`NotificationImagePool`] for RuneShell's in-process Freedesktop notification daemon.
//!
//! Renders Hokum-grade two-band notification cards directly with Rune + Strata [`Look`],
//! [`SurfaceEffects`], [`HyprlandBorder`], and [`MarkupSpan`] rich text — zero KDL serialization,
//! strict `OverlayInput::Regions` click-through on empty screen space, and zero-idle surface
//! unmapping via [`NotificationToastSurface::should_be_visible`].

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use rune::el::PointerPress;
use rune::{
    Color, Cursor, Cx, Effect, El, Family, Icon, Image, ImageCache, ImageLimits, Key, KeyEvent,
    KeyPolicy, Link, LinkPaint, OverlayInput, OverlayLevel, Span, Spring, SpringPair, SurfaceFit,
    TextStyle, Transition, Tx, Vec2, col, el, icon, row, text,
};
use runeshell_core::{
    BarEdge, ShellAction, ShellComponent, ShellDispatcher, SurfaceContext, SurfaceHost,
    SurfacePlacement, SurfaceSpec,
};
use runeshell_services::notifications::{
    MAX_IMAGE_DATA_BYTES, is_safe_local_file_path, validate_url,
};
use runeshell_services::{
    ActiveToast, HyprlandBorder, MarkupSpan, NotificationAction, NotificationAnchor,
    NotificationImageData, NotificationService, NotificationUrgency, SurfaceEffects,
    hyprland_border_overlay, spawn_validated_argv,
};
use strata_kit::icons::IconName;
use strata_kit::look::Look;

use crate::bar_chrome::{BarMetrics, nerd_font_family};
use crate::luau_bar::bar_position_to_edge;
use crate::luau_renderer::{default_image_cache, waker_for_image_cache};
use crate::panel_ui::{
    readable_accent_ink, resolve_panel_card_border, resolve_panel_radius, resolve_pill_radius,
    scale_text_style,
};

/// Stable surface & IPC ID for the native notification toast overlay surface.
pub const NOTIFICATION_TOAST_SURFACE_ID: &str = "notifications-toast";
/// Wayland `zwlr_layer_shell_v1` namespace for the toast overlay surface.
pub const NOTIFICATION_TOAST_NAMESPACE: &str = "runeshell-notifications";
/// Canonical extension ID for the Notification Center popup panel.
pub const NOTIFICATION_CENTER_EXTENSION_ID: &str = "runeshell.notifications";
/// Strict LRU entry cap for [`NotificationImagePool`].
pub const NOTIFICATION_IMAGE_POOL_CAP: usize = 32;
/// Hard physical pixel decode cap for local `image-path` / XDG icon images (`<= 192px`).
pub const MAX_NOTIFICATION_DECODE_PX: u32 = 192;
/// Maximum cards rendered inline when a per-app deck is expanded (head + children); excess members
/// fold into `overflow_count` so `+N more notifications` routes them to Notification Center.
pub const MAX_EXPANDED_DECK_VISIBLE: usize = 5;

const DEFAULT_STACK_GAP: f32 = 8.0;
const HEADER_ICON_SIZE: f32 = 18.0;
const THUMBNAIL_SIZE: f32 = 44.0;
const CRITICAL_ACCENT_BAR_WIDTH: f32 = 3.0;
const ENTER_SPRING_SECS: f32 = 0.22;
const EXIT_SPRING_SECS: f32 = 0.18;
const SLIDE_OFFSET_PT: f32 = 24.0;
const MAX_NOTIF_IO_QUEUE: usize = 64;
const MAX_FAILED_NOTIF_IMAGES: usize = 128;

const NOTIFICATION_IMAGE_LIMITS: ImageLimits = ImageLimits::new()
    .with_max_side(4096)
    .with_max_pixels(16_000_000)
    .with_max_alloc(64 * 1024 * 1024);

/// Lucide `bell` SVG fallback icon matching `strata-kit`'s 24×24 stroke-2 icon grammar.
const LUCIDE_BELL_ICON: Icon = Icon::svg(
    "bell",
    r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M10.268 21a2 2 0 0 0 3.464 0"/><path d="M3.262 15.326A1 1 0 0 0 4 17h16a1 1 0 0 0 .74-1.673C19.41 13.956 18 12.499 18 8A6 6 0 0 0 6 8c0 4.499-1.411 5.956-2.738 7.326"/></svg>"#,
);

// ============================================================================
// Callbacks & ShellDispatcher / NotificationService Adapters
// ============================================================================

/// Interaction callback sink wired into [`NotificationToastSurface`].
pub trait NotificationToastCallbacks: Send + Sync + 'static {
    /// Dismisses a single active toast by notification ID.
    fn on_dismiss(&self, id: u32);
    /// Dismisses every active toast.
    fn on_dismiss_all(&self);
    /// Invokes the default action / window focus for toast `id`.
    fn on_invoke(&self, id: u32);
    /// Invokes a named action button `key` on toast `id`.
    fn on_invoke_action(&self, id: u32, key: &str);
    /// Opens a validated hyperlink URL clicked inside rich body markup.
    fn on_open_url(&self, url: &str);
    /// Opens the Notification Center popup panel (e.g. clicking `+N more notifications`).
    fn on_open_center(&self);
    /// Pauses (`true`) or resumes (`false`) expiry countdowns on hover or keyboard focus.
    fn on_hover_pause(&self, paused: bool);
    /// Mutes future toast notifications from `app_name`.
    fn on_mute_app(&self, app_name: &str);
}

/// No-op [`NotificationToastCallbacks`] implementation for headless previews and static views.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoopNotificationCallbacks;

impl NotificationToastCallbacks for NoopNotificationCallbacks {
    fn on_dismiss(&self, _id: u32) {}
    fn on_dismiss_all(&self) {}
    fn on_invoke(&self, _id: u32) {}
    fn on_invoke_action(&self, _id: u32, _key: &str) {}
    fn on_open_url(&self, _url: &str) {}
    fn on_open_center(&self) {}
    fn on_hover_pause(&self, _paused: bool) {}
    fn on_mute_app(&self, _app_name: &str) {}
}

type DismissFn = Arc<dyn Fn(u32) + Send + Sync>;
type UnitFn = Arc<dyn Fn() + Send + Sync>;
type InvokeActionFn = Arc<dyn Fn(u32, &str) + Send + Sync>;
type StrFn = Arc<dyn Fn(&str) + Send + Sync>;
type BoolFn = Arc<dyn Fn(bool) + Send + Sync>;

/// Fluent closure-based [`NotificationToastCallbacks`] implementation for custom host wiring
/// and tests.
#[derive(Clone, Default)]
pub struct NotificationToastHooks {
    dismiss: Option<DismissFn>,
    dismiss_all: Option<UnitFn>,
    invoke: Option<DismissFn>,
    invoke_action: Option<InvokeActionFn>,
    open_url: Option<StrFn>,
    open_center: Option<UnitFn>,
    hover_pause: Option<BoolFn>,
    mute_app: Option<StrFn>,
}

impl NotificationToastHooks {
    /// Creates an empty hook bundle (unset hooks are no-ops).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the `on_dismiss(id)` callback.
    #[must_use]
    pub fn on_dismiss(mut self, f: impl Fn(u32) + Send + Sync + 'static) -> Self {
        self.dismiss = Some(Arc::new(f));
        self
    }

    /// Sets the `on_dismiss_all()` callback.
    #[must_use]
    pub fn on_dismiss_all(mut self, f: impl Fn() + Send + Sync + 'static) -> Self {
        self.dismiss_all = Some(Arc::new(f));
        self
    }

    /// Sets the `on_invoke(id)` callback.
    #[must_use]
    pub fn on_invoke(mut self, f: impl Fn(u32) + Send + Sync + 'static) -> Self {
        self.invoke = Some(Arc::new(f));
        self
    }

    /// Sets the `on_invoke_action(id, key)` callback.
    #[must_use]
    pub fn on_invoke_action(mut self, f: impl Fn(u32, &str) + Send + Sync + 'static) -> Self {
        self.invoke_action = Some(Arc::new(f));
        self
    }

    /// Sets the `on_open_url(url)` callback.
    #[must_use]
    pub fn on_open_url(mut self, f: impl Fn(&str) + Send + Sync + 'static) -> Self {
        self.open_url = Some(Arc::new(f));
        self
    }

    /// Sets the `on_open_center()` callback.
    #[must_use]
    pub fn on_open_center(mut self, f: impl Fn() + Send + Sync + 'static) -> Self {
        self.open_center = Some(Arc::new(f));
        self
    }

    /// Sets the `on_hover_pause(paused)` callback.
    #[must_use]
    pub fn on_hover_pause(mut self, f: impl Fn(bool) + Send + Sync + 'static) -> Self {
        self.hover_pause = Some(Arc::new(f));
        self
    }

    /// Sets the `on_mute_app(app_name)` callback.
    #[must_use]
    pub fn on_mute_app(mut self, f: impl Fn(&str) + Send + Sync + 'static) -> Self {
        self.mute_app = Some(Arc::new(f));
        self
    }
}

impl NotificationToastCallbacks for NotificationToastHooks {
    fn on_dismiss(&self, id: u32) {
        if let Some(cb) = &self.dismiss {
            cb(id);
        }
    }

    fn on_dismiss_all(&self) {
        if let Some(cb) = &self.dismiss_all {
            cb();
        }
    }

    fn on_invoke(&self, id: u32) {
        if let Some(cb) = &self.invoke {
            cb(id);
        }
    }

    fn on_invoke_action(&self, id: u32, key: &str) {
        if let Some(cb) = &self.invoke_action {
            cb(id, key);
        }
    }

    fn on_open_url(&self, url: &str) {
        if let Some(cb) = &self.open_url {
            cb(url);
        }
    }

    fn on_open_center(&self) {
        if let Some(cb) = &self.open_center {
            cb();
        }
    }

    fn on_hover_pause(&self, paused: bool) {
        if let Some(cb) = &self.hover_pause {
            cb(paused);
        }
    }

    fn on_mute_app(&self, app_name: &str) {
        if let Some(cb) = &self.mute_app {
            cb(app_name);
        }
    }
}

/// Default [`ShellDispatcher`] adapter translating toast interactions into [`ShellAction`]s.
#[derive(Clone)]
pub struct DispatcherNotificationCallbacks {
    dispatcher: ShellDispatcher,
}

impl DispatcherNotificationCallbacks {
    /// Creates an adapter forwarding toast events onto `dispatcher`.
    #[must_use]
    pub const fn new(dispatcher: ShellDispatcher) -> Self {
        Self { dispatcher }
    }
}

impl NotificationToastCallbacks for DispatcherNotificationCallbacks {
    fn on_dismiss(&self, _id: u32) {
        self.dispatcher
            .dispatch(ShellAction::DismissNotification { all: false });
    }

    fn on_dismiss_all(&self) {
        self.dispatcher
            .dispatch(ShellAction::DismissNotification { all: true });
    }

    fn on_invoke(&self, _id: u32) {
        self.dispatcher.dispatch(ShellAction::InvokeNotification);
    }

    fn on_invoke_action(&self, _id: u32, _key: &str) {
        self.dispatcher.dispatch(ShellAction::InvokeNotification);
    }

    fn on_open_url(&self, url: &str) {
        open_validated_url_detached(url);
    }

    fn on_open_center(&self) {
        self.dispatcher.dispatch(ShellAction::RequestPopout {
            owner_id: NOTIFICATION_CENTER_EXTENSION_ID.to_owned(),
            anchor_rect: [0.0; 4],
            monitor_global_id: None,
        });
    }

    fn on_hover_pause(&self, _paused: bool) {}

    fn on_mute_app(&self, _app_name: &str) {}
}

/// Direct [`NotificationService`] + [`ShellDispatcher`] callback adapter for Wave 3A host wiring.
#[derive(Clone)]
pub struct ServiceNotificationCallbacks {
    service: NotificationService,
    dispatcher: ShellDispatcher,
}

impl ServiceNotificationCallbacks {
    /// Creates a live callback adapter backed directly by `service` and `dispatcher`.
    #[must_use]
    pub const fn new(service: NotificationService, dispatcher: ShellDispatcher) -> Self {
        Self {
            service,
            dispatcher,
        }
    }
}

impl NotificationToastCallbacks for ServiceNotificationCallbacks {
    fn on_dismiss(&self, id: u32) {
        let _ = self.service.dismiss(id);
    }

    fn on_dismiss_all(&self) {
        let _ = self.service.dismiss_all();
    }

    fn on_invoke(&self, id: u32) {
        if let Some(target) = self.service.invoke(Some(id), None) {
            self.dispatcher
                .dispatch(ShellAction::SetNotificationKeyboardMode(false));
            if let Some(argv) = target.omarchy_argv.as_deref() {
                if let Err(err) = spawn_validated_argv(argv) {
                    tracing::warn!(id, error = %err, "failed to spawn omarchy notification exec argv");
                }
            } else {
                self.dispatcher
                    .dispatch(ShellAction::FocusNotificationWindow {
                        sender_pid: target.sender_pid,
                        desktop_entry: target.desktop_entry,
                        app_name: target.app_name,
                    });
            }
        }
    }

    fn on_invoke_action(&self, id: u32, key: &str) {
        if let Some(target) = self.service.invoke_action(id, key, None) {
            self.dispatcher
                .dispatch(ShellAction::SetNotificationKeyboardMode(false));
            if let Some(argv) = target.omarchy_argv.as_deref() {
                if let Err(err) = spawn_validated_argv(argv) {
                    tracing::warn!(
                        id,
                        key,
                        error = %err,
                        "failed to spawn omarchy notification action argv"
                    );
                }
            } else {
                self.dispatcher
                    .dispatch(ShellAction::FocusNotificationWindow {
                        sender_pid: target.sender_pid,
                        desktop_entry: target.desktop_entry,
                        app_name: target.app_name,
                    });
            }
        }
    }

    fn on_open_url(&self, url: &str) {
        open_validated_url_detached(url);
    }

    fn on_open_center(&self) {
        self.dispatcher.dispatch(ShellAction::RequestPopout {
            owner_id: NOTIFICATION_CENTER_EXTENSION_ID.to_owned(),
            anchor_rect: [0.0; 4],
            monitor_global_id: None,
        });
    }

    fn on_hover_pause(&self, paused: bool) {
        if paused {
            self.service.pause_timers();
        } else {
            self.service.resume_timers();
        }
    }

    fn on_mute_app(&self, app_name: &str) {
        let _ = self.service.set_app_muted(app_name, true);
        self.dispatcher
            .dispatch(ShellAction::SetNotificationAppMuted {
                app_name: app_name.to_owned(),
                muted: true,
            });
    }
}

fn open_validated_url_detached(raw: &str) {
    let Some(valid_url) = validate_url(raw) else {
        tracing::warn!("rejected unsafe notification hyperlink URL");
        return;
    };
    match Command::new("xdg-open")
        .arg(&valid_url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(mut child) => {
            let _ = thread::Builder::new()
                .name("runeshell-notif-url".to_owned())
                .spawn(move || {
                    let _ = child.wait();
                });
        }
        Err(err) => {
            tracing::warn!(error = %err, "failed to open notification URL via xdg-open");
        }
    }
}

// ============================================================================
// Bounded NotificationImagePool (Cap = 32, <= 192px physical decode, Straight RGBA8888)
// ============================================================================

/// Converts premultiplied RGBA8888 bytes into straight-alpha RGBA8888 bytes suitable for
/// [`ImageCache::rgba`]. Transparent pixels (`a == 0`) clear RGB to `0`.
#[must_use]
pub fn unpremultiply_rgba_to_straight(premultiplied: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(premultiplied.len());
    for px in premultiplied.as_chunks::<4>().0 {
        let a = px[3];
        if a == 0 {
            out.extend_from_slice(&[0, 0, 0, 0]);
        } else if a == 255 {
            out.extend_from_slice(px);
        } else {
            let a_u16 = u16::from(a);
            let unpremul = |c: u8| -> u8 {
                let v = (u16::from(c) * 255 + a_u16 / 2) / a_u16;
                v.min(255) as u8
            };
            out.push(unpremul(px[0]));
            out.push(unpremul(px[1]));
            out.push(unpremul(px[2]));
            out.push(a);
        }
    }
    out
}

/// Content-addressed key for an entry stored in [`NotificationImagePool`].
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum NotificationImageKey {
    /// Inline straight-alpha RGBA8888 thumbnail (`<= 128px` from D-Bus `image-data`).
    InlineRgba { width: u32, height: u32, hash: u128 },
    /// Local validated raster or SVG file (`image-path` / resolved `app_icon_path`) decoded at
    /// `max_px <= MAX_NOTIFICATION_DECODE_PX`.
    LocalFile {
        canonical_path: PathBuf,
        len: u64,
        modified: Option<SystemTime>,
        max_px: u32,
    },
}

/// Lookup result returned by [`NotificationImagePool`].
#[derive(Clone, Debug)]
pub enum NotificationImageStatus {
    /// Handle is cached and ready to attach to a Rune [`El`].
    Ready(Image),
    /// File is currently being read and decoded on a background worker.
    Pending,
    /// Payload or file path was invalid, unreadable, or failed decoding.
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileFingerprint {
    len: u64,
    modified: Option<SystemTime>,
}

struct PoolLruEntry {
    image: Image,
    last_used_seq: u64,
}

struct NotificationImagePoolInner {
    capacity: usize,
    seq: u64,
    generation: u64,
    entries: HashMap<NotificationImageKey, PoolLruEntry>,
    in_flight: HashSet<NotificationImageKey>,
    failed_files: HashMap<PathBuf, FileFingerprint>,
}

type RedrawWaker = Arc<dyn Fn() + Send + Sync>;

struct NotifIoJob {
    pool: Weak<Mutex<NotificationImagePoolInner>>,
    cache: Arc<ImageCache>,
    waker: Option<RedrawWaker>,
    path: PathBuf,
    canonical_path: PathBuf,
    fp: FileFingerprint,
    key: NotificationImageKey,
    max_px: u32,
    generation: u64,
}

struct NotifIoQueue {
    pending: Mutex<VecDeque<NotifIoJob>>,
    condvar: Condvar,
}

fn notif_io_queue() -> &'static Arc<NotifIoQueue> {
    static QUEUE: OnceLock<Arc<NotifIoQueue>> = OnceLock::new();
    QUEUE.get_or_init(|| {
        let queue = Arc::new(NotifIoQueue {
            pending: Mutex::new(VecDeque::new()),
            condvar: Condvar::new(),
        });
        let q = Arc::clone(&queue);
        let _ = thread::Builder::new()
            .name("runeshell-notif-img".to_owned())
            .spawn(move || notif_io_worker_loop(&q));
        queue
    })
}

fn read_bounded_image_file(path: &Path) -> Option<Vec<u8>> {
    let file = File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_IMAGE_DATA_BYTES as u64 {
        return None;
    }
    let cap = usize::try_from(meta.len())
        .unwrap_or(MAX_IMAGE_DATA_BYTES)
        .min(MAX_IMAGE_DATA_BYTES);
    let mut bytes = Vec::with_capacity(cap);
    let limit = u64::try_from(MAX_IMAGE_DATA_BYTES.saturating_add(1)).ok()?;
    file.take(limit).read_to_end(&mut bytes).ok()?;
    if bytes.is_empty() || bytes.len() > MAX_IMAGE_DATA_BYTES {
        return None;
    }
    Some(bytes)
}

fn notif_io_worker_loop(queue: &NotifIoQueue) {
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
        let still_wanted = {
            let state = pool
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.generation == job.generation && state.in_flight.contains(&job.key)
        };
        if !still_wanted {
            continue;
        }

        let Some(bytes) = read_bounded_image_file(&job.path) else {
            let notify = {
                let mut state = pool
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if state.generation == job.generation && state.in_flight.remove(&job.key) {
                    record_failed_file(&mut state, job.canonical_path, job.fp);
                    true
                } else {
                    false
                }
            };
            if notify && let Some(waker) = &job.waker {
                waker();
            }
            continue;
        };

        let already_resolved = {
            let mut state = pool
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if state.generation != job.generation || !state.in_flight.remove(&job.key) {
                continue;
            }
            let img = job.cache.load_scaled_with_limits(
                bytes,
                job.max_px as f32,
                1.0,
                NOTIFICATION_IMAGE_LIMITS,
            );
            let resolved = img.size().is_some() || img.error().is_some();
            state.seq = state.seq.wrapping_add(1);
            let seq = state.seq;
            state.entries.insert(
                job.key.clone(),
                PoolLruEntry {
                    image: img,
                    last_used_seq: seq,
                },
            );
            evict_pool_lru(&mut state);
            resolved
        };

        if already_resolved && let Some(waker) = &job.waker {
            waker();
        }
    }
}

fn record_failed_file(state: &mut NotificationImagePoolInner, path: PathBuf, fp: FileFingerprint) {
    if !state.failed_files.contains_key(&path)
        && state.failed_files.len() >= MAX_FAILED_NOTIF_IMAGES
    {
        state.failed_files.clear();
    }
    state.failed_files.insert(path, fp);
}

fn evict_pool_lru(state: &mut NotificationImagePoolInner) {
    while state.entries.len() > state.capacity {
        let oldest = state
            .entries
            .iter()
            .min_by_key(|(_, entry)| entry.last_used_seq)
            .map(|(k, _)| k.clone());
        let Some(key) = oldest else {
            break;
        };
        state.entries.remove(&key);
    }
}

fn fnv1a_128_rgba(width: u32, height: u32, rgba: &[u8]) -> u128 {
    const OFFSET_BASIS: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    const PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;
    let mut hash = OFFSET_BASIS;
    for b in width.to_le_bytes().into_iter().chain(height.to_le_bytes()) {
        hash ^= u128::from(b);
        hash = hash.wrapping_mul(PRIME);
    }
    for &b in rgba {
        hash ^= u128::from(b);
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

fn validate_local_file_fingerprint(path: &Path) -> Option<(PathBuf, FileFingerprint)> {
    if !is_safe_local_file_path(path) {
        return None;
    }
    let canonical = std::fs::canonicalize(path).ok()?;
    if !is_safe_local_file_path(&canonical) {
        return None;
    }
    let meta = std::fs::metadata(&canonical).ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_IMAGE_DATA_BYTES as u64 {
        return None;
    }
    Some((
        canonical,
        FileFingerprint {
            len: meta.len(),
            modified: meta.modified().ok(),
        },
    ))
}

/// Dedicated bounded LRU cache (default cap **32 entries**) turning inline straight-alpha RGBA8888
/// [`NotificationImageData`] and validated local `image-path` / XDG icon files (downscaled to
/// `<= 192px` physical pixels) into Rune [`Image`] handles.
///
/// Dropping unreferenced entries via [`Self::retain_keys`] or [`Self::clear`] releases Rune's
/// `Weak` [`ImageCache`] backing buffers promptly.
pub struct NotificationImagePool {
    inner: Arc<Mutex<NotificationImagePoolInner>>,
    waker: Option<RedrawWaker>,
}

impl Default for NotificationImagePool {
    fn default() -> Self {
        Self::new()
    }
}

impl NotificationImagePool {
    /// Creates a pool with the approved default capacity ([`NOTIFICATION_IMAGE_POOL_CAP`] = 32).
    #[must_use]
    pub fn new() -> Self {
        Self::with_capacity(NOTIFICATION_IMAGE_POOL_CAP)
    }

    /// Creates a pool with an explicit LRU entry cap (minimum `1`).
    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            inner: Arc::new(Mutex::new(NotificationImagePoolInner {
                capacity: capacity.max(1),
                seq: 0,
                generation: 0,
                entries: HashMap::new(),
                in_flight: HashSet::new(),
                failed_files: HashMap::new(),
            })),
            waker: None,
        }
    }

    /// Attaches an optional redraw callback invoked when background file reads resolve or fail.
    #[must_use]
    pub fn with_waker(mut self, waker: impl Fn() + Send + Sync + 'static) -> Self {
        self.waker = Some(Arc::new(waker));
        self
    }

    pub(crate) fn effective_waker(&self, cache: &Arc<ImageCache>) -> Option<RedrawWaker> {
        self.waker.clone().or_else(|| waker_for_image_cache(cache))
    }

    /// Returns the configured LRU entry cap.
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .capacity
    }

    /// Returns the number of currently retained [`Image`] entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entries
            .len()
    }

    /// Returns `true` when no [`Image`] entries are retained.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Drops every cached [`Image`] handle immediately and invalidates in-flight background jobs.
    pub fn clear(&self) {
        let mut state = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.generation = state.generation.wrapping_add(1);
        state.entries.clear();
        state.in_flight.clear();
    }

    /// Prunes every cached entry whose key is not present in `referenced`, releasing GPU/CPU
    /// memory immediately when notifications are dismissed or replaced.
    pub fn retain_keys(&self, referenced: &HashSet<NotificationImageKey>) {
        let mut state = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.entries.retain(|k, _| referenced.contains(k));
        state.in_flight.retain(|k| referenced.contains(k));
    }

    /// Looks up or uploads an inline straight-alpha RGBA8888 [`NotificationImageData`] thumbnail
    /// into `cache`, enforcing the LRU cap.
    #[must_use]
    pub fn request_inline_rgba(
        &self,
        cache: &Arc<ImageCache>,
        data: &NotificationImageData,
    ) -> (Option<NotificationImageKey>, NotificationImageStatus) {
        if data.width == 0
            || data.height == 0
            || data.width > MAX_NOTIFICATION_DECODE_PX
            || data.height > MAX_NOTIFICATION_DECODE_PX
        {
            return (None, NotificationImageStatus::Failed);
        }
        let expected_len = (data.width as usize)
            .checked_mul(data.height as usize)
            .and_then(|px| px.checked_mul(4));
        if expected_len != Some(data.rgba.len()) {
            return (None, NotificationImageStatus::Failed);
        }

        let key = NotificationImageKey::InlineRgba {
            width: data.width,
            height: data.height,
            hash: fnv1a_128_rgba(data.width, data.height, &data.rgba),
        };

        {
            let mut state = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(entry) = state.entries.get(&key) {
                if entry.image.error().is_some() {
                    state.entries.remove(&key);
                    return (None, NotificationImageStatus::Failed);
                }
                let img = entry.image.clone();
                state.seq = state.seq.wrapping_add(1);
                let seq = state.seq;
                if let Some(slot) = state.entries.get_mut(&key) {
                    slot.last_used_seq = seq;
                }
                return (Some(key), NotificationImageStatus::Ready(img));
            }
        }

        // Upload straight-alpha RGBA8888 outside the pool lock (`ImageCache::rgba` may invoke its
        // waker inline for small `<= 64x64` thumbnails).
        let img = cache.rgba(data.width, data.height, Arc::clone(&data.rgba));
        if img.error().is_some() {
            return (None, NotificationImageStatus::Failed);
        }

        let mut state = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.seq = state.seq.wrapping_add(1);
        let seq = state.seq;
        state.entries.insert(
            key.clone(),
            PoolLruEntry {
                image: img.clone(),
                last_used_seq: seq,
            },
        );
        evict_pool_lru(&mut state);
        (Some(key), NotificationImageStatus::Ready(img))
    }

    /// Looks up or enqueues a non-blocking bounded decode (`<= 192px` physical pixels) for a local
    /// `image-path` or resolved XDG icon file.
    #[must_use]
    pub fn request_file(
        &self,
        cache: &Arc<ImageCache>,
        path: &Path,
        size_pt: f32,
        scale: f32,
    ) -> (Option<NotificationImageKey>, NotificationImageStatus) {
        let Some((canonical_path, fp)) = validate_local_file_fingerprint(path) else {
            return (None, NotificationImageStatus::Failed);
        };
        let safe_pt = if size_pt.is_finite() && size_pt > 0.0 {
            size_pt.clamp(1.0, MAX_NOTIFICATION_DECODE_PX as f32)
        } else {
            THUMBNAIL_SIZE
        };
        let safe_scale = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
        let max_px = (safe_pt * safe_scale)
            .ceil()
            .clamp(1.0, MAX_NOTIFICATION_DECODE_PX as f32) as u32;

        let key = NotificationImageKey::LocalFile {
            canonical_path: canonical_path.clone(),
            len: fp.len,
            modified: fp.modified,
            max_px,
        };

        let generation = {
            let mut state = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if state.failed_files.get(&canonical_path).copied() == Some(fp) {
                return (None, NotificationImageStatus::Failed);
            }
            if let Some(entry) = state.entries.get(&key) {
                if entry.image.error().is_some() {
                    state.entries.remove(&key);
                    record_failed_file(&mut state, canonical_path, fp);
                    return (None, NotificationImageStatus::Failed);
                }
                let img = entry.image.clone();
                state.seq = state.seq.wrapping_add(1);
                let seq = state.seq;
                if let Some(slot) = state.entries.get_mut(&key) {
                    slot.last_used_seq = seq;
                }
                return (Some(key), NotificationImageStatus::Ready(img));
            }
            if state.in_flight.contains(&key) {
                return (Some(key), NotificationImageStatus::Pending);
            }
            state.in_flight.insert(key.clone());
            state.generation
        };

        let queue = notif_io_queue();
        let mut pending = queue
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if pending.len() >= MAX_NOTIF_IO_QUEUE
            && let Some(dropped) = pending.pop_front()
            && let Some(old_pool) = dropped.pool.upgrade()
        {
            let mut old_state = old_pool
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if old_state.generation == dropped.generation {
                old_state.in_flight.remove(&dropped.key);
            }
        }
        pending.push_back(NotifIoJob {
            pool: Arc::downgrade(&self.inner),
            cache: Arc::clone(cache),
            waker: self.effective_waker(cache),
            path: canonical_path.clone(),
            canonical_path,
            fp,
            key: key.clone(),
            max_px,
            generation,
        });
        queue.condvar.notify_one();

        (Some(key), NotificationImageStatus::Pending)
    }
}

// ============================================================================
// Pure Layout, Grouping, Relative Time, & Anchor Margin Helpers
// ============================================================================

/// Outer margins around the toast stack inside the fullscreen overlay surface, incorporating
/// Hyprland `gaps_out` and active bar clearance on the bar's anchored edge.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NotificationToastMargins {
    pub top: f32,
    pub bottom: f32,
    pub left: f32,
    pub right: f32,
}

/// Computes toast stack outer margins from `ctx.snapshot.geometry.gaps_out` and active bar
/// thickness clearance on the bar's docked/floating edge (when `!ctx.bar_hidden`).
#[must_use]
pub fn compute_toast_margins(ctx: &SurfaceContext) -> NotificationToastMargins {
    let gaps = if ctx.snapshot.geometry.gaps_out.is_finite() {
        ctx.snapshot.geometry.gaps_out.max(0.0)
    } else {
        8.0
    };
    let mut margins = NotificationToastMargins {
        top: gaps,
        bottom: gaps,
        left: gaps,
        right: gaps,
    };

    if ctx.bar_hidden {
        return margins;
    }

    let bar_edge = bar_position_to_edge(ctx.snapshot.config.bar.position);
    let metrics = BarMetrics::from_base_size(ctx.snapshot.style.font.base_size);
    let bar_thickness = metrics.bar_thickness(bar_edge);
    let floating_extra = if ctx.prefs.floating_bar {
        if bar_edge.is_horizontal() {
            ctx.floating_margins.1.max(0.0)
        } else {
            ctx.floating_margins.0.max(0.0)
        }
    } else {
        0.0
    };
    let clearance = bar_thickness + floating_extra;

    match bar_edge {
        BarEdge::Top => margins.top += clearance,
        BarEdge::Bottom => margins.bottom += clearance,
        BarEdge::Left => margins.left += clearance,
        BarEdge::Right => margins.right += clearance,
    }

    margins
}

/// Formats a compact relative timestamp badge (`"now"`, `"1m ago"`, `"2h ago"`, `"3d ago"`).
#[must_use]
pub fn format_relative_time(created_at_ms: i64, now_ms: i64) -> String {
    let elapsed_secs = now_ms.saturating_sub(created_at_ms).max(0) / 1000;
    if elapsed_secs < 45 {
        "now".to_owned()
    } else if elapsed_secs < 90 {
        "1m ago".to_owned()
    } else if elapsed_secs < 3600 {
        let mins = (elapsed_secs + 30) / 60;
        format!("{mins}m ago")
    } else if elapsed_secs < 86_400 {
        let hours = elapsed_secs / 3600;
        format!("{hours}h ago")
    } else {
        let days = elapsed_secs / 86_400;
        format!("{days}d ago")
    }
}

/// Canonical case-insensitive per-app grouping key for collapsible toast decks.
#[must_use]
pub fn deck_key_for_toast(toast: &ActiveToast) -> String {
    toast.record.display_source().trim().to_ascii_lowercase()
}

/// Returns the non-`"default"` action buttons rendered on a toast card (matching
/// `NotificationStore::invoke_action`).
#[must_use]
pub fn visible_actions_for_toast(toast: &ActiveToast) -> Vec<&NotificationAction> {
    toast
        .record
        .actions
        .iter()
        .filter(|a| a.key != "default")
        .collect()
}

/// A single visible toast card planned for rendering in either flat or per-app deck mode.
#[derive(Clone, Debug)]
pub struct ToastDeckEntry<'a> {
    pub toast: &'a ActiveToast,
    pub deck_key: String,
    /// Number of active toasts currently grouped in this app's deck (`1` in flat mode or singletons).
    pub deck_count: usize,
    /// IDs of all active toasts belonging to this app's deck (newest first).
    pub deck_member_ids: Vec<u32>,
    /// `true` when this app's deck has `> 1` notifications and is currently expanded inline.
    pub deck_expanded: bool,
    /// `true` for 2nd+ member cards displayed inline inside an expanded app deck.
    pub is_deck_child: bool,
}

/// Planned visible toast list and overflow count for the overlay stack.
#[derive(Clone, Debug)]
pub struct ToastDisplayPlan<'a> {
    /// Visible cards in logical newest-first order.
    pub entries: Vec<ToastDeckEntry<'a>>,
    /// Number of active toasts hidden beyond `max_visible`.
    pub overflow_count: usize,
}

/// Plans visible cards for either per-app collapsible decks (`group_by_app == true`) or a flat
/// chronological stack (`group_by_app == false`), bounded by `max_visible`.
#[must_use]
pub fn plan_toast_display<'a>(
    toasts: &'a [ActiveToast],
    group_by_app: bool,
    max_visible: usize,
    expanded_decks: &HashSet<String>,
) -> ToastDisplayPlan<'a> {
    let limit = max_visible.max(1);
    if toasts.is_empty() {
        return ToastDisplayPlan {
            entries: Vec::new(),
            overflow_count: 0,
        };
    }

    if !group_by_app {
        let entries = toasts
            .iter()
            .take(limit)
            .map(|toast| ToastDeckEntry {
                toast,
                deck_key: deck_key_for_toast(toast),
                deck_count: 1,
                deck_member_ids: vec![toast.id()],
                deck_expanded: false,
                is_deck_child: false,
            })
            .collect();
        return ToastDisplayPlan {
            entries,
            overflow_count: toasts.len().saturating_sub(limit),
        };
    }

    // Group active toasts by app/source in order of first (newest) appearance.
    let mut group_order: Vec<String> = Vec::new();
    let mut groups: HashMap<String, Vec<&'a ActiveToast>> = HashMap::new();
    for toast in toasts {
        let key = deck_key_for_toast(toast);
        if !groups.contains_key(&key) {
            group_order.push(key.clone());
        }
        groups.entry(key).or_default().push(toast);
    }

    let mut entries = Vec::new();
    let mut overflow_count = 0usize;

    for (group_idx, key) in group_order.into_iter().enumerate() {
        let Some(members) = groups.remove(&key) else {
            continue;
        };
        if group_idx >= limit {
            overflow_count = overflow_count.saturating_add(members.len());
            continue;
        }
        let deck_count = members.len();
        let member_ids: Vec<u32> = members.iter().map(|t| t.id()).collect();
        let is_expanded = deck_count > 1 && expanded_decks.contains(&key);

        if let Some((&head, tail)) = members.split_first() {
            entries.push(ToastDeckEntry {
                toast: head,
                deck_key: key.clone(),
                deck_count,
                deck_member_ids: member_ids.clone(),
                deck_expanded: is_expanded,
                is_deck_child: false,
            });
            if is_expanded {
                let max_inline_children = MAX_EXPANDED_DECK_VISIBLE.saturating_sub(1);
                let shown_tail = tail.len().min(max_inline_children);
                for &child in &tail[..shown_tail] {
                    entries.push(ToastDeckEntry {
                        toast: child,
                        deck_key: key.clone(),
                        deck_count,
                        deck_member_ids: member_ids.clone(),
                        deck_expanded: true,
                        is_deck_child: true,
                    });
                }
                overflow_count =
                    overflow_count.saturating_add(tail.len().saturating_sub(shown_tail));
            }
        }
    }

    ToastDisplayPlan {
        entries,
        overflow_count,
    }
}

fn current_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

fn toast_transition(anchor: NotificationAnchor, animations_enabled: bool) -> Transition {
    if !animations_enabled {
        return Transition::none();
    }
    let (dx, dy) = match anchor {
        NotificationAnchor::TopRight | NotificationAnchor::BottomRight => (SLIDE_OFFSET_PT, 0.0),
        NotificationAnchor::TopLeft | NotificationAnchor::BottomLeft => (-SLIDE_OFFSET_PT, 0.0),
        NotificationAnchor::TopCenter => (0.0, -SLIDE_OFFSET_PT),
        NotificationAnchor::BottomCenter => (0.0, SLIDE_OFFSET_PT),
    };
    let eff = Effect {
        opacity: 0.0,
        offset: Vec2::new(dx, dy),
        ..Effect::IDENTITY
    };
    Transition {
        insertion: eff,
        removal: eff,
        pop_layout: true,
        springs: SpringPair {
            enter: Spring::new(ENTER_SPRING_SECS, 0.0),
            exit: Spring::new(EXIT_SPRING_SECS, 0.0),
        },
    }
}

// ============================================================================
// NotificationToastSurface (ShellComponent)
// ============================================================================

#[derive(Default)]
struct ToastOverlayState {
    keyboard_mode: bool,
    expand_all: bool,
    selected_toast_id: Option<u32>,
    hovered_cards: HashSet<u32>,
    reported_paused: bool,
    expanded_toasts: HashSet<u32>,
    expanded_decks: HashSet<String>,
    card_heights: HashMap<u32, f32>,
    now_override_ms: Option<i64>,
}

/// Native fullscreen Wayland toast overlay [`ShellComponent`] with strict `OverlayInput::Regions`
/// click-through, per-app collapsible decks, flat stack mode, hover-to-pause, keyboard navigation,
/// rich `MarkupSpan` body rendering, and bounded [`NotificationImagePool`].
pub struct NotificationToastSurface {
    surface_id: &'static str,
    callbacks: Arc<dyn NotificationToastCallbacks>,
    state: Arc<Mutex<ToastOverlayState>>,
    image_cache: Arc<ImageCache>,
    image_pool: Arc<NotificationImagePool>,
}

impl Drop for NotificationToastSurface {
    fn drop(&mut self) {
        self.image_pool.clear();
    }
}

impl NotificationToastSurface {
    /// Creates a [`NotificationToastSurface`] wired to a custom [`NotificationToastCallbacks`] sink.
    #[must_use]
    pub fn new(callbacks: Arc<dyn NotificationToastCallbacks>) -> Self {
        Self {
            surface_id: NOTIFICATION_TOAST_SURFACE_ID,
            callbacks,
            state: Arc::new(Mutex::new(ToastOverlayState::default())),
            image_cache: default_image_cache(),
            image_pool: Arc::new(NotificationImagePool::new()),
        }
    }

    /// Creates a [`NotificationToastSurface`] backed by a [`ShellDispatcher`] adapter.
    #[must_use]
    pub fn from_dispatcher(dispatcher: ShellDispatcher) -> Self {
        Self::new(Arc::new(DispatcherNotificationCallbacks::new(dispatcher)))
    }

    /// Creates a [`NotificationToastSurface`] wired directly to a [`NotificationService`] and
    /// [`ShellDispatcher`] (convenient 1-line host wiring for Wave 3A).
    #[must_use]
    pub fn with_service(service: NotificationService, dispatcher: ShellDispatcher) -> Self {
        Self::new(Arc::new(ServiceNotificationCallbacks::new(
            service, dispatcher,
        )))
    }

    /// Creates a no-op [`NotificationToastSurface`] suitable for static previews and tests.
    #[must_use]
    pub fn noop() -> Self {
        Self::new(Arc::new(NoopNotificationCallbacks))
    }

    /// Overrides the surface ID (default: [`NOTIFICATION_TOAST_SURFACE_ID`]).
    #[must_use]
    pub const fn with_surface_id(mut self, id: &'static str) -> Self {
        self.surface_id = id;
        self
    }

    /// Replaces the [`ImageCache`] used to decode notification icons and thumbnails.
    #[must_use]
    pub fn with_image_cache(mut self, image_cache: Arc<ImageCache>) -> Self {
        self.image_cache = image_cache;
        self
    }

    /// Replaces the bounded [`NotificationImagePool`] backing notification images.
    #[must_use]
    pub fn with_image_pool(mut self, pool: Arc<NotificationImagePool>) -> Self {
        self.image_pool = pool;
        self
    }

    /// Pins the reference clock (Unix epoch ms) used for relative time badges (for deterministic
    /// tests and previews).
    #[must_use]
    pub fn with_now_ms_override(self, now_ms: i64) -> Self {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .now_override_ms = Some(now_ms);
        self
    }

    /// Returns a shared handle to this surface's [`ImageCache`].
    #[must_use]
    pub fn image_cache(&self) -> Arc<ImageCache> {
        Arc::clone(&self.image_cache)
    }

    /// Returns a shared handle to this surface's bounded [`NotificationImagePool`].
    #[must_use]
    pub fn image_pool(&self) -> Arc<NotificationImagePool> {
        Arc::clone(&self.image_pool)
    }

    /// Returns `true` when at least one active toast is live and the overlay surface should be
    /// mapped; returns `false` when 0 toasts are active so `ShellHost` calls `handle.hide()`.
    #[must_use]
    pub fn should_be_visible(&self, ctx: &SurfaceContext) -> bool {
        !ctx.snapshot.notifications.active_toasts.is_empty()
    }

    /// Returns `true` while interactive keyboard navigation mode is active.
    #[must_use]
    pub fn is_keyboard_mode(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .keyboard_mode
    }

    /// Enables or disables interactive keyboard navigation mode (`KeyPolicy::Exclusive`), pausing
    /// expiry timers while keyboard navigation is active.
    pub fn set_keyboard_mode(&self, enabled: bool) {
        let pause_transition = {
            let mut st = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.keyboard_mode = enabled;
            if !enabled {
                st.selected_toast_id = None;
            }
            let next_paused = !st.hovered_cards.is_empty() || st.keyboard_mode;
            if next_paused != st.reported_paused {
                st.reported_paused = next_paused;
                Some(next_paused)
            } else {
                None
            }
        };
        if let Some(paused) = pause_transition {
            self.callbacks.on_hover_pause(paused);
        }
    }

    /// Toggles interactive keyboard navigation mode and returns the new state.
    pub fn toggle_keyboard_mode(&self) -> bool {
        let next = !self.is_keyboard_mode();
        self.set_keyboard_mode(next);
        next
    }

    /// Returns whether `deck_key` is currently expanded inline.
    #[must_use]
    pub fn is_deck_expanded(&self, deck_key: &str) -> bool {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .expanded_decks
            .contains(&deck_key.trim().to_ascii_lowercase())
    }

    /// Toggles inline expansion for an app deck and returns the new expanded state.
    pub fn toggle_deck_expanded(&self, deck_key: &str) -> bool {
        let norm = deck_key.trim().to_ascii_lowercase();
        let mut st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if st.expanded_decks.contains(&norm) {
            st.expanded_decks.remove(&norm);
            false
        } else {
            st.expanded_decks.insert(norm);
            true
        }
    }

    /// Returns whether body text for toast `id` is explicitly expanded.
    #[must_use]
    pub fn is_toast_expanded(&self, id: u32) -> bool {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .expanded_toasts
            .contains(&id)
    }

    /// Toggles explicit body text expansion for toast `id` and returns the new state.
    pub fn toggle_toast_expanded(&self, id: u32) -> bool {
        let mut st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if st.expanded_toasts.contains(&id) {
            st.expanded_toasts.remove(&id);
            false
        } else {
            st.expanded_toasts.insert(id);
            true
        }
    }

    /// Resolves the currently selected toast ID in visual order (only meaningful when
    /// [`Self::is_keyboard_mode`] is `true`, returning `None` when disabled or empty).
    #[must_use]
    pub fn selected_toast_id(&self, ctx: &SurfaceContext) -> Option<u32> {
        let cfg = ctx.snapshot.notifications.config.clamped();
        let (keyboard_mode, selected_id, expanded_decks) = {
            let st = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (
                st.keyboard_mode,
                st.selected_toast_id,
                st.expanded_decks.clone(),
            )
        };
        if !keyboard_mode {
            return None;
        }
        let ordered = visual_ordered_entries(
            &ctx.snapshot.notifications.active_toasts,
            cfg.group_by_app,
            cfg.max_visible,
            cfg.anchor,
            &expanded_decks,
        );
        if ordered.is_empty() {
            return None;
        }
        if let Some(sel) = selected_id
            && ordered.iter().any(|e| e.toast.id() == sel)
        {
            return Some(sel);
        }
        Some(ordered[0].toast.id())
    }

    /// Processes a keyboard event while keyboard navigation mode is active.
    ///
    /// Bindings:
    /// - `Up` / `k`: move selection up
    /// - `Down` / `j`: move selection down
    /// - `Enter`: invoke selected toast
    /// - `1`–`9`: invoke Nth visible action button on selected toast
    /// - `Delete` / `Backspace`: dismiss selected toast
    /// - `e` / `Space`: toggle app deck expand/collapse (or body expand on single toast)
    /// - `m`: mute selected toast's app
    /// - `Escape`: exit keyboard mode
    pub fn handle_key(&self, ctx: &SurfaceContext, key: &KeyEvent) -> bool {
        let cfg = ctx.snapshot.notifications.config.clamped();
        let (keyboard_mode, current_selected, expanded_decks) = {
            let st = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (
                st.keyboard_mode,
                st.selected_toast_id,
                st.expanded_decks.clone(),
            )
        };
        if !keyboard_mode {
            return false;
        }

        if key.key == Key::Escape {
            self.set_keyboard_mode(false);
            return true;
        }

        let ordered = visual_ordered_entries(
            &ctx.snapshot.notifications.active_toasts,
            cfg.group_by_app,
            cfg.max_visible,
            cfg.anchor,
            &expanded_decks,
        );
        if ordered.is_empty() {
            self.set_keyboard_mode(false);
            return true;
        }

        let cur_idx = current_selected
            .and_then(|sel| ordered.iter().position(|e| e.toast.id() == sel))
            .unwrap_or(0);
        let selected_entry = &ordered[cur_idx];
        let selected_id = selected_entry.toast.id();

        // Keep selected_toast_id synced if it had defaulted to index 0.
        if current_selected != Some(selected_id) {
            self.state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .selected_toast_id = Some(selected_id);
        }

        match &key.key {
            Key::Up => {
                let next_idx = cur_idx.saturating_sub(1);
                self.state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .selected_toast_id = Some(ordered[next_idx].toast.id());
                true
            }
            Key::Down => {
                let next_idx = (cur_idx + 1).min(ordered.len() - 1);
                self.state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .selected_toast_id = Some(ordered[next_idx].toast.id());
                true
            }
            Key::Enter => {
                self.set_keyboard_mode(false);
                self.callbacks.on_invoke(selected_id);
                true
            }
            Key::Delete | Key::Backspace => {
                // Pre-advance selection to a surviving neighbor if available.
                let neighbor_id = if ordered.len() > 1 {
                    let next_idx = if cur_idx + 1 < ordered.len() {
                        cur_idx + 1
                    } else {
                        cur_idx.saturating_sub(1)
                    };
                    Some(ordered[next_idx].toast.id())
                } else {
                    None
                };
                self.state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .selected_toast_id = neighbor_id;
                self.callbacks.on_dismiss(selected_id);
                true
            }
            Key::Text(txt) => match txt.as_str() {
                "k" | "K" => {
                    let next_idx = cur_idx.saturating_sub(1);
                    self.state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .selected_toast_id = Some(ordered[next_idx].toast.id());
                    true
                }
                "j" | "J" => {
                    let next_idx = (cur_idx + 1).min(ordered.len() - 1);
                    self.state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .selected_toast_id = Some(ordered[next_idx].toast.id());
                    true
                }
                "e" | "E" | " " => {
                    if cfg.group_by_app && selected_entry.deck_count > 1 {
                        self.toggle_deck_expanded(&selected_entry.deck_key);
                    } else {
                        self.toggle_toast_expanded(selected_id);
                    }
                    true
                }
                "m" | "M" => {
                    let app = selected_entry.toast.app_name();
                    if !app.is_empty() {
                        self.callbacks.on_mute_app(app);
                    }
                    true
                }
                s if s.len() == 1
                    && s.as_bytes()
                        .first()
                        .is_some_and(|b| (b'1'..=b'9').contains(b)) =>
                {
                    let digit = usize::from(s.as_bytes()[0] - b'1');
                    let actions = visible_actions_for_toast(selected_entry.toast);
                    if let Some(action) = actions.get(digit) {
                        self.set_keyboard_mode(false);
                        self.callbacks.on_invoke_action(selected_id, &action.key);
                    }
                    true
                }
                _ => false,
            },
            _ => false,
        }
    }

    /// Composes the fullscreen transparent Rune element tree for active notification toasts.
    ///
    /// Guarantees strict `OverlayInput::Regions` click-through: only individual toast cards,
    /// collapsed deck peek strips, and the `+N more notifications` overflow pill emit `.hit()`.
    /// When `active_toasts.is_empty()`, returns an empty non-hit root and prunes retained images.
    #[must_use]
    pub fn compose_overlay_el(&self, ctx: &SurfaceContext) -> El {
        let active_toasts = &ctx.snapshot.notifications.active_toasts;
        if active_toasts.is_empty() {
            self.image_pool.retain_keys(&HashSet::new());
            let pause_to_clear = {
                let mut st = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                st.hovered_cards.clear();
                st.expanded_toasts.clear();
                st.expanded_decks.clear();
                st.card_heights.clear();
                st.selected_toast_id = None;
                st.keyboard_mode = false;
                st.expand_all = false;
                if st.reported_paused {
                    st.reported_paused = false;
                    true
                } else {
                    false
                }
            };
            if pause_to_clear {
                self.callbacks.on_hover_pause(false);
            }
            return el().key("notifications-toast-empty").w_full().h_full();
        }

        let cfg = ctx.snapshot.notifications.config.clamped();
        let active_ids: HashSet<u32> = active_toasts.iter().map(ActiveToast::id).collect();
        let active_deck_keys: HashSet<String> =
            active_toasts.iter().map(deck_key_for_toast).collect();

        // Prune stale expanded deck keys first so display planning reflects only live decks.
        let expanded_decks = {
            let mut st = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.expanded_decks.retain(|k| active_deck_keys.contains(k));
            st.expanded_decks.clone()
        };

        let plan = plan_toast_display(
            active_toasts,
            cfg.group_by_app,
            cfg.max_visible,
            &expanded_decks,
        );
        let mut visual_entries = plan.entries;
        if cfg.anchor.is_bottom() {
            visual_entries.reverse();
        }
        let visible_ids: HashSet<u32> = visual_entries.iter().map(|e| e.toast.id()).collect();

        // Snapshot interaction state, prune hover strictly against currently visible cards, and
        // reconcile pause state immediately when a hovered card is dismissed, collapsed, or
        // pushed into overflow while other toasts remain live.
        let (
            keyboard_mode,
            expand_all,
            raw_selected_id,
            hovered_cards,
            expanded_toasts,
            card_heights,
            now_ms,
            pause_transition,
        ) = {
            let mut st = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.hovered_cards.retain(|id| visible_ids.contains(id));
            st.expanded_toasts.retain(|id| active_ids.contains(id));
            st.card_heights.retain(|id, _| active_ids.contains(id));
            let next_paused = !st.hovered_cards.is_empty() || st.keyboard_mode;
            let pause_transition = if next_paused != st.reported_paused {
                st.reported_paused = next_paused;
                Some(next_paused)
            } else {
                None
            };
            (
                st.keyboard_mode,
                st.expand_all,
                st.selected_toast_id,
                st.hovered_cards.clone(),
                st.expanded_toasts.clone(),
                st.card_heights.clone(),
                st.now_override_ms.unwrap_or_else(current_unix_ms),
                pause_transition,
            )
        };
        if let Some(paused) = pause_transition {
            self.callbacks.on_hover_pause(paused);
        }

        let effective_selected_id = if keyboard_mode && !visual_entries.is_empty() {
            raw_selected_id
                .filter(|sel| visual_entries.iter().any(|e| e.toast.id() == *sel))
                .or_else(|| Some(visual_entries[0].toast.id()))
        } else {
            None
        };

        let margins = compute_toast_margins(ctx);
        let card_width = cfg.width as f32;
        let monitor_scale = resolve_monitor_scale(ctx);
        let transition = toast_transition(cfg.anchor, ctx.snapshot.geometry.animations_enabled);
        let look = &ctx.snapshot.theme.look;
        let font_scale = ctx.snapshot.style.font_scale();
        let corner_radius = if ctx.snapshot.geometry.corner_radius.is_finite() {
            ctx.snapshot.geometry.corner_radius.max(0.0)
        } else {
            0.0
        };

        let mut referenced_images = HashSet::new();
        let mut stack_children: Vec<El> = Vec::with_capacity(visual_entries.len() + 1);

        let overflow_pill = (plan.overflow_count > 0).then(|| {
            build_overflow_pill(
                plan.overflow_count,
                look,
                &ctx.snapshot.theme.effects,
                corner_radius,
                font_scale,
                transition,
                Arc::clone(&self.callbacks),
            )
        });

        // Bottom anchors place the overflow pill ABOVE the stack so the newest toast stays closest
        // to the bottom anchor edge; top anchors place it BELOW the stack.
        if cfg.anchor.is_bottom()
            && let Some(pill) = overflow_pill.clone()
        {
            stack_children.push(pill);
        }

        for entry in &visual_entries {
            let id = entry.toast.id();
            let is_hovered = hovered_cards.contains(&id);
            let is_expanded_body = is_hovered || expand_all || expanded_toasts.contains(&id);
            let is_selected = effective_selected_id == Some(id);
            let measured_h = card_heights.get(&id).copied();

            let card = self.build_toast_card(
                ctx,
                entry,
                card_width,
                corner_radius,
                font_scale,
                monitor_scale,
                now_ms,
                is_expanded_body,
                is_selected,
                keyboard_mode,
                measured_h,
                transition,
                &mut referenced_images,
            );
            stack_children.push(card);
        }

        if cfg.anchor.is_top()
            && let Some(pill) = overflow_pill
        {
            stack_children.push(pill);
        }

        // Automatically prune cached image handles no longer referenced by any live card.
        self.image_pool.retain_keys(&referenced_images);

        let stack = col()
            .key("notifications-toast-stack")
            .w(card_width)
            .gap(DEFAULT_STACK_GAP)
            .children(stack_children);

        let mut root = col()
            .key("notifications-toast-root")
            .w_full()
            .h_full()
            .pt(margins.top)
            .pb(margins.bottom)
            .pl(margins.left)
            .pr(margins.right);

        root = match cfg.anchor {
            NotificationAnchor::TopRight => root.justify_start().items_end(),
            NotificationAnchor::TopCenter => root.justify_start().items_center(),
            NotificationAnchor::TopLeft => root.justify_start().items_start(),
            NotificationAnchor::BottomRight => root.justify_end().items_end(),
            NotificationAnchor::BottomCenter => root.justify_end().items_center(),
            NotificationAnchor::BottomLeft => root.justify_end().items_start(),
        };

        root.child(stack)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "card builder passes explicit theme, layout, interaction, and image-tracking parameters"
    )]
    fn build_toast_card(
        &self,
        ctx: &SurfaceContext,
        entry: &ToastDeckEntry<'_>,
        card_width: f32,
        corner_radius: f32,
        font_scale: f32,
        monitor_scale: f32,
        now_ms: i64,
        expanded_body: bool,
        is_selected: bool,
        keyboard_mode: bool,
        measured_height: Option<f32>,
        transition: Transition,
        referenced_images: &mut HashSet<NotificationImageKey>,
    ) -> El {
        let toast = entry.toast;
        let record = &toast.record;
        let id = toast.id();
        let look = &ctx.snapshot.theme.look;
        let kit = &look.kit;
        let c = &kit.c;
        let effects = &ctx.snapshot.theme.effects;
        let is_critical = record.urgency == NotificationUrgency::Critical;

        let effective_w = if entry.is_deck_child {
            (card_width - 10.0).max(260.0)
        } else {
            card_width
        };
        let card_radius = resolve_panel_radius(look.round(10.0), corner_radius);

        let card_fill = if look.transparency.enabled {
            look.transparency.overlay_color(c.bg_base)
        } else {
            kit.alpha(c.bg_base, 0.98)
        };

        let header_fill = if is_critical {
            kit.alpha(c.danger.bg, 0.28)
        } else {
            kit.alpha(c.layer_01, 0.72)
        };

        let source_ink = if is_critical {
            c.danger.fg
        } else {
            let ink = readable_accent_ink(look, card_fill, header_fill, header_fill, header_fill);
            if record.urgency == NotificationUrgency::Low {
                kit.alpha(ink, 0.82)
            } else {
                ink
            }
        };

        // 1. Header icon/glyph slot (18x18): omarchy-glyph > app_icon/desktop-entry > Lucide Bell.
        let header_icon = self.resolve_header_badge_icon(
            record,
            look,
            source_ink,
            corner_radius,
            font_scale,
            monitor_scale,
            referenced_images,
        );

        let source_label = text(record.display_source().to_ascii_uppercase())
            .key(format!("notif-source-{id}"))
            .font(scale_text_style(
                TextStyle::new(10.5, 600.0)
                    .family(look.kit.ty.ui.family)
                    .tracking(0.6),
                font_scale,
            ))
            .color(source_ink)
            .truncate()
            .grow(1.0)
            .min_w(0.0);

        let time_str = format_relative_time(record.created_at_ms, now_ms);
        let time_badge = el()
            .key(format!("notif-time-{id}"))
            .px(5.0)
            .py(1.5)
            .radius(resolve_panel_radius(look.round(4.0), corner_radius))
            .fill(kit.alpha(c.bg_base, 0.48))
            .child(
                text(time_str)
                    .font(scale_text_style(
                        TextStyle::new(10.0, 500.0).family(look.kit.ty.ui.family),
                        font_scale,
                    ))
                    .color(c.text_muted),
            );

        let dismiss_cb = Arc::clone(&self.callbacks);
        let dismiss_btn = el()
            .key(format!("notif-dismiss-{id}"))
            .role("button")
            .label("Dismiss notification")
            .size(20.0, 20.0)
            .center()
            .radius(resolve_panel_radius(look.round(5.0), corner_radius))
            .hover_fill(c.hover)
            .press_fill(c.pressed)
            .cursor(Cursor::Pointer)
            .on_press(move |_host: &mut SurfaceHost| {
                dismiss_cb.on_dismiss(id);
            })
            .child(icon(look.icon(IconName::Close), 11.5).color(c.text_muted));

        let mut header_row = row()
            .key(format!("notif-header-{id}"))
            .w_full()
            .min_w(0.0)
            .px(12.0)
            .py(6.0)
            .gap(7.0)
            .items_center()
            .fill(header_fill)
            .child(header_icon)
            .child(source_label);

        // Per-app collapsible deck controls on the head card of a multi-toast app deck.
        if !entry.is_deck_child && entry.deck_count > 1 {
            let deck_key = entry.deck_key.clone();
            let state_toggle = Arc::clone(&self.state);
            let cb_deck_dismiss = Arc::clone(&self.callbacks);
            let member_ids_for_sec = entry.deck_member_ids.clone();
            let deck_key_sec = entry.deck_key.clone();
            let state_sec = Arc::clone(&self.state);

            let badge_fill = kit.alpha(c.bg_accent, 0.18);
            let badge_hover = kit.alpha(c.bg_accent, 0.28);
            let badge_press = kit.alpha(c.bg_accent, 0.36);
            let badge_ink =
                readable_accent_ink(look, header_fill, badge_fill, badge_hover, badge_press);
            let badge_label = if entry.deck_expanded {
                format!("{}", entry.deck_count)
            } else {
                format!("+{}", entry.deck_count - 1)
            };
            let chevron = if entry.deck_expanded {
                IconName::ChevronUp
            } else {
                IconName::ChevronDown
            };

            let deck_pill = row()
                .key(format!("notif-deck-toggle-{}", entry.deck_key))
                .role("button")
                .label(if entry.deck_expanded {
                    format!("Collapse {} notifications", entry.deck_count)
                } else {
                    format!("Expand {} notifications", entry.deck_count)
                })
                .px(6.0)
                .py(2.0)
                .gap(3.0)
                .items_center()
                .radius(resolve_pill_radius(999.0, corner_radius))
                .fill(badge_fill)
                .hover_fill(badge_hover)
                .press_fill(badge_press)
                .border(1.0, kit.alpha(c.bg_accent, 0.38))
                .cursor(Cursor::Pointer)
                .on_press(move |_host: &mut SurfaceHost| {
                    let mut st = state_toggle
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if st.expanded_decks.contains(&deck_key) {
                        st.expanded_decks.remove(&deck_key);
                    } else {
                        st.expanded_decks.insert(deck_key.clone());
                    }
                })
                .on_secondary_press(
                    move |_host: &mut SurfaceHost, _press: PointerPress, _tx: &mut Tx| {
                        state_sec
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .expanded_decks
                            .remove(&deck_key_sec);
                        for member_id in &member_ids_for_sec {
                            cb_deck_dismiss.on_dismiss(*member_id);
                        }
                    },
                )
                .child(
                    text(badge_label)
                        .font(scale_text_style(
                            TextStyle::new(10.0, 650.0).family(look.kit.ty.ui.family),
                            font_scale,
                        ))
                        .color(badge_ink),
                )
                .child(icon(look.icon(chevron), 10.0).color(badge_ink));

            header_row = header_row.child(deck_pill);

            if entry.deck_expanded {
                let clear_cb = Arc::clone(&self.callbacks);
                let member_ids = entry.deck_member_ids.clone();
                let clear_key = entry.deck_key.clone();
                let state_clear = Arc::clone(&self.state);
                let clear_deck_btn = el()
                    .key(format!("notif-deck-dismiss-{}", entry.deck_key))
                    .role("button")
                    .label(format!("Dismiss all {} notifications", entry.deck_count))
                    .px(6.0)
                    .py(2.0)
                    .radius(resolve_panel_radius(look.round(4.0), corner_radius))
                    .fill(kit.alpha(c.bg_base, 0.45))
                    .hover_fill(c.hover)
                    .press_fill(c.pressed)
                    .cursor(Cursor::Pointer)
                    .on_press(move |_host: &mut SurfaceHost| {
                        state_clear
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .expanded_decks
                            .remove(&clear_key);
                        for member_id in &member_ids {
                            clear_cb.on_dismiss(*member_id);
                        }
                    })
                    .child(
                        text("Clear")
                            .font(scale_text_style(
                                TextStyle::new(10.0, 600.0).family(look.kit.ty.ui.family),
                                font_scale,
                            ))
                            .color(c.text_muted),
                    );
                header_row = header_row.child(clear_deck_btn);
            }
        }

        header_row = header_row.child(time_badge).child(dismiss_btn);

        // 2. Hairline divider (`1px c.border_muted`).
        let hairline = el().w_full().h(1.0).fill(c.border_muted);

        // 3. Body band: bold summary (up to 2 lines), rich MarkupSpan body (up to 5 lines, expands
        // on hover or expanded toggle), optional 44x44 right-side thumbnail, optional value progress
        // bar, and optional action pill strip.
        let mut text_col = col().grow(1.0).min_w(0.0).gap(4.0);
        if !record.summary.is_empty() {
            text_col = text_col.child(
                text(&record.summary)
                    .key(format!("notif-summary-{id}"))
                    .font(scale_text_style(
                        TextStyle::new(13.0, 650.0).family(look.kit.ty.ui.family),
                        font_scale,
                    ))
                    .color(c.text_strong)
                    .max_lines(2),
            );
        }

        if let Some(body_el) = build_rich_body_el(
            id,
            &record.body_spans,
            &record.body_plain,
            expanded_body,
            look,
            card_fill,
            font_scale,
            Arc::clone(&self.callbacks),
        ) {
            text_col = text_col.child(body_el);
        }

        let mut content_row = row()
            .w_full()
            .min_w(0.0)
            .gap(10.0)
            .items_start()
            .child(text_col);

        if let Some(thumb_el) =
            self.resolve_thumbnail_el(toast, look, corner_radius, monitor_scale, referenced_images)
        {
            content_row = content_row.child(thumb_el);
        }

        let mut body_col = col()
            .key(format!("notif-body-band-{id}"))
            .w_full()
            .min_w(0.0)
            .px(12.0)
            .py(10.0)
            .gap(8.0)
            .child(content_row);

        // Optional `value` progress bar (`0..=100`, 4px height, Strata accent fill + percentage).
        if let Some(raw_val) = record.overlay.value {
            body_col = body_col.child(build_progress_bar(
                id,
                raw_val,
                is_critical,
                look,
                corner_radius,
                font_scale,
            ));
        }

        // Optional action pill strip (intrinsic content-width pills bounded to card inner width,
        // wrapping with 6px gap).
        let actions = visible_actions_for_toast(toast);
        if !actions.is_empty() {
            let max_pill_w = (effective_w
                - 24.0
                - if is_critical {
                    CRITICAL_ACCENT_BAR_WIDTH
                } else {
                    0.0
                })
            .max(80.0);
            body_col = body_col.child(build_action_pills(
                id,
                &actions,
                is_critical,
                keyboard_mode && is_selected,
                max_pill_w,
                look,
                card_fill,
                corner_radius,
                font_scale,
                Arc::clone(&self.callbacks),
            ));
        }

        let card_sections = col()
            .grow(1.0)
            .min_w(0.0)
            .child(header_row)
            .child(hairline)
            .child(body_col);

        let mut inner_row = row()
            .w_full()
            .min_w(0.0)
            .items_stretch()
            .clip_rounded(card_radius);

        if is_critical {
            inner_row = inner_row.child(
                el().key(format!("notif-critical-bar-{id}"))
                    .w(CRITICAL_ACCENT_BAR_WIDTH)
                    .fill(c.danger.fg),
            );
        }
        inner_row = inner_row.child(card_sections);

        // Outer card border & SurfaceEffects (drop shadow + theme glow + optional Hyprland border).
        let default_border_w = ctx
            .snapshot
            .style
            .notifications
            .border_width
            .map_or(1.0, |w| w as f32);
        let default_border_color = kit.alpha(c.border_base, c.border_base.a.max(0.75));
        let wants_gradient_border = !is_critical
            && !is_selected
            && effects.panel_border
            && ctx
                .snapshot
                .theme
                .hyprland_border
                .as_ref()
                .is_some_and(HyprlandBorder::is_gradient);
        let use_gradient_overlay =
            wants_gradient_border && measured_height.is_some_and(|h| h.is_finite() && h > 0.0);
        let layout_waker = wants_gradient_border
            .then(|| self.image_pool.effective_waker(&self.image_cache))
            .flatten();

        let (border_w, border_color) = if is_critical {
            (2.0, c.danger.fg)
        } else if is_selected {
            (2.0, c.bg_accent)
        } else if use_gradient_overlay {
            (0.0, Color::TRANSPARENT)
        } else {
            resolve_panel_card_border(default_border_w, default_border_color, Some(effects))
        };

        let invoke_cb = Arc::clone(&self.callbacks);
        let dismiss_sec_cb = Arc::clone(&self.callbacks);
        let dismiss_mid_cb = Arc::clone(&self.callbacks);
        let hover_state = Arc::clone(&self.state);
        let hover_cb = Arc::clone(&self.callbacks);
        let layout_state = Arc::clone(&self.state);

        let mut card = el()
            .key(format!("notif-card-{id}"))
            .role("alert")
            .label(format!("{}: {}", record.display_source(), record.summary))
            .w(effective_w)
            .radius(card_radius)
            .fill(card_fill)
            .hit()
            .cursor(Cursor::Pointer)
            .on_press(move |_host: &mut SurfaceHost| {
                invoke_cb.on_invoke(id);
            })
            .on_secondary_press(
                move |_host: &mut SurfaceHost, _press: PointerPress, _tx: &mut Tx| {
                    dismiss_sec_cb.on_dismiss(id);
                },
            )
            .on_middle_press(move |_host: &mut SurfaceHost, _tx: &mut Tx| {
                dismiss_mid_cb.on_dismiss(id);
            })
            .on_hover_change(
                move |_host: &mut SurfaceHost, hovered: bool, _tx: &mut Tx| {
                    let pause_transition = {
                        let mut st = hover_state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        if hovered {
                            st.hovered_cards.insert(id);
                        } else {
                            st.hovered_cards.remove(&id);
                        }
                        let next_paused = !st.hovered_cards.is_empty() || st.keyboard_mode;
                        if next_paused != st.reported_paused {
                            st.reported_paused = next_paused;
                            Some(next_paused)
                        } else {
                            None
                        }
                    };
                    if let Some(paused) = pause_transition {
                        hover_cb.on_hover_pause(paused);
                    }
                },
            )
            .on_layout(move |_host: &mut SurfaceHost, rect: [f32; 4]| {
                let h = rect[3];
                if h.is_finite() && h > 0.0 {
                    let changed = {
                        let mut st = layout_state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        let prev = st.card_heights.get(&id).copied().unwrap_or(0.0);
                        if (prev - h).abs() > 0.5 {
                            st.card_heights.insert(id, h);
                            true
                        } else {
                            false
                        }
                    };
                    if changed && let Some(ref waker) = layout_waker {
                        waker();
                    }
                }
            })
            .child(inner_row);

        if border_w > 0.0 {
            card = card.border(border_w, border_color);
        }

        if use_gradient_overlay
            && let (Some(hb), Some(ch)) =
                (ctx.snapshot.theme.hyprland_border.as_ref(), measured_height)
        {
            card = card.child(hyprland_border_overlay(
                &format!("notif-card-{id}-hypr-border"),
                hb,
                effective_w,
                ch,
                card_radius,
            ));
        }

        // Apply exact Start Menu / Panel drop shadows & theme glow via `SurfaceEffects`.
        card = effects.apply_to(card);

        // Apply slide + fade enter/exit transition unless reduced motion is enabled.
        card = card.transition(transition);
        if ctx.snapshot.geometry.animations_enabled {
            card = card.enter_in_instant();
        }

        // For collapsed multi-toast app decks, render a subtle stacked-card peek strip directly
        // underneath the card (click toggles deck expansion).
        if !entry.is_deck_child && entry.deck_count > 1 && !entry.deck_expanded {
            let peek_w = (effective_w - 16.0).max(220.0);
            let peek_r = resolve_panel_radius(look.round(6.0), corner_radius);
            let deck_key = entry.deck_key.clone();
            let state_peek = Arc::clone(&self.state);
            let peek_strip = el()
                .key(format!("notif-deck-peek-{}", entry.deck_key))
                .role("button")
                .label(format!("Expand {} notifications", entry.deck_count))
                .w(peek_w)
                .h(6.0)
                .corners([0.0, 0.0, peek_r, peek_r])
                .fill(kit.alpha(c.layer_01, 0.84))
                .border(1.0, kit.alpha(c.border_base, 0.55))
                .hit()
                .cursor(Cursor::Pointer)
                .on_press(move |_host: &mut SurfaceHost| {
                    state_peek
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .expanded_decks
                        .insert(deck_key.clone());
                });

            return col()
                .key(format!("notif-deck-wrap-{id}"))
                .w(card_width)
                .items_center()
                .child(card)
                .child(peek_strip);
        }

        if entry.is_deck_child {
            return row()
                .key(format!("notif-deck-child-wrap-{id}"))
                .w(card_width)
                .justify_end()
                .child(card);
        }

        card
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "icon resolver uses record, theme, sizing, scale, and active key tracking"
    )]
    fn resolve_header_badge_icon(
        &self,
        record: &runeshell_services::NotificationRecord,
        look: &Look,
        tint: Color,
        corner_radius: f32,
        font_scale: f32,
        monitor_scale: f32,
        referenced_images: &mut HashSet<NotificationImageKey>,
    ) -> El {
        let icon_box_r = resolve_panel_radius(look.round(4.0), corner_radius);
        // Priority 1: `omarchy-glyph` Nerd Font / custom badge glyph.
        if let Some(glyph) = record.overlay.omarchy_glyph.as_deref()
            && !glyph.is_empty()
        {
            return el()
                .key(format!("notif-icon-glyph-{}", record.id))
                .size(HEADER_ICON_SIZE, HEADER_ICON_SIZE)
                .center()
                .child(
                    text(glyph)
                        .font(scale_text_style(
                            TextStyle::new(13.5, 400.0).family(Family::Named(nerd_font_family())),
                            font_scale,
                        ))
                        .color(tint),
                );
        }

        // Priority 2: Resolved `app_icon` or `desktop-entry` icon file (`app_icon_path`).
        if let Some(path_str) = record.app_icon_path.as_deref()
            && !path_str.is_empty()
        {
            let (key_opt, status) = self.image_pool.request_file(
                &self.image_cache,
                Path::new(path_str),
                HEADER_ICON_SIZE,
                monitor_scale,
            );
            if let Some(k) = key_opt {
                referenced_images.insert(k);
            }
            if let NotificationImageStatus::Ready(img) = status {
                let mut badge = el()
                    .key(format!("notif-icon-img-{}", record.id))
                    .size(HEADER_ICON_SIZE, HEADER_ICON_SIZE)
                    .radius(icon_box_r)
                    .clip_rounded(icon_box_r)
                    .pixels_fit(img.pixels(), SurfaceFit::Fit);
                if record.app_icon_symbolic {
                    badge = badge.pixels_tint(tint);
                }
                return badge;
            }
        }

        // Priority 3: Crisp Lucide `Bell` vector fallback.
        el().key(format!("notif-icon-bell-{}", record.id))
            .size(HEADER_ICON_SIZE, HEADER_ICON_SIZE)
            .center()
            .child(icon(&LUCIDE_BELL_ICON, 13.5).color(tint))
    }

    fn resolve_thumbnail_el(
        &self,
        toast: &ActiveToast,
        look: &Look,
        corner_radius: f32,
        monitor_scale: f32,
        referenced_images: &mut HashSet<NotificationImageKey>,
    ) -> Option<El> {
        let img = if let Some(ref inline_data) = toast.image_data {
            let (key_opt, status) = self
                .image_pool
                .request_inline_rgba(&self.image_cache, inline_data);
            if let Some(k) = key_opt {
                referenced_images.insert(k);
            }
            match status {
                NotificationImageStatus::Ready(img) => Some(img),
                NotificationImageStatus::Pending | NotificationImageStatus::Failed => None,
            }
        } else if let Some(path_str) = toast.record.image_path.as_deref()
            && !path_str.is_empty()
        {
            let (key_opt, status) = self.image_pool.request_file(
                &self.image_cache,
                Path::new(path_str),
                THUMBNAIL_SIZE,
                monitor_scale,
            );
            if let Some(k) = key_opt {
                referenced_images.insert(k);
            }
            match status {
                NotificationImageStatus::Ready(img) => Some(img),
                NotificationImageStatus::Pending | NotificationImageStatus::Failed => None,
            }
        } else {
            None
        }?;

        let thumb_r = resolve_panel_radius(look.round(8.0), corner_radius);
        Some(
            el().key(format!("notif-thumb-{}", toast.id()))
                .size(THUMBNAIL_SIZE, THUMBNAIL_SIZE)
                .radius(thumb_r)
                .clip_rounded(thumb_r)
                .fill(look.kit.c.layer_01)
                .border(1.0, look.kit.c.border_muted)
                .pixels_fit(img.pixels(), SurfaceFit::Fill),
        )
    }
    fn handle_key_with_dispatcher(
        &self,
        ctx: &SurfaceContext,
        key: &KeyEvent,
        dispatcher: &ShellDispatcher,
    ) -> bool {
        let was_kbd = self.is_keyboard_mode();
        let handled = self.handle_key(ctx, key);
        if was_kbd && !self.is_keyboard_mode() {
            dispatcher.dispatch(ShellAction::SetNotificationKeyboardMode(false));
        }
        handled
    }
}

impl ShellComponent for NotificationToastSurface {
    fn spec(&self) -> SurfaceSpec {
        SurfaceSpec {
            id: self.surface_id,
            namespace: NOTIFICATION_TOAST_NAMESPACE,
            placement: SurfacePlacement::FullScreen,
            level: OverlayLevel::AboveStatus,
            keys: if self.is_keyboard_mode() {
                KeyPolicy::Exclusive
            } else {
                KeyPolicy::None
            },
            input: OverlayInput::Regions,
            visible_on_start: false,
            fit_height: false,
        }
    }

    fn view(&self, ctx: &SurfaceContext, _cx: &mut Cx<SurfaceHost>) -> El {
        self.compose_overlay_el(ctx)
    }

    fn on_hide(&mut self) {
        self.image_pool.clear();
        let pause_to_clear = {
            let mut st = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.hovered_cards.clear();
            st.expanded_toasts.clear();
            st.expanded_decks.clear();
            st.card_heights.clear();
            st.selected_toast_id = None;
            st.keyboard_mode = false;
            st.expand_all = false;
            if st.reported_paused {
                st.reported_paused = false;
                true
            } else {
                false
            }
        };
        if pause_to_clear {
            self.callbacks.on_hover_pause(false);
        }
    }

    fn on_key(
        &mut self,
        ctx: &SurfaceContext,
        key: &KeyEvent,
        _tx: &mut Tx,
        dispatcher: &ShellDispatcher,
    ) -> bool {
        self.handle_key_with_dispatcher(ctx, key, dispatcher)
    }

    fn on_ipc(
        &self,
        action: &str,
        _args: &[String],
        _dispatcher: &ShellDispatcher,
    ) -> Result<String, String> {
        match action {
            "keyboard" | "keyboard-on" => {
                self.set_keyboard_mode(true);
                Ok("on".to_owned())
            }
            "keyboard-off" => {
                self.set_keyboard_mode(false);
                Ok("off".to_owned())
            }
            "toggle-keyboard" => {
                let on = self.toggle_keyboard_mode();
                Ok(if on { "on" } else { "off" }.to_owned())
            }
            "expand" => {
                let mut st = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                st.expand_all = !st.expand_all;
                Ok(if st.expand_all {
                    "expanded"
                } else {
                    "collapsed"
                }
                .to_owned())
            }
            "expand-on" => {
                self.state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .expand_all = true;
                Ok("expanded".to_owned())
            }
            "expand-off" => {
                self.state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .expand_all = false;
                Ok("collapsed".to_owned())
            }
            "dismiss-all" => {
                self.callbacks.on_dismiss_all();
                Ok("ok".to_owned())
            }
            "open-center" => {
                self.callbacks.on_open_center();
                Ok("ok".to_owned())
            }
            other => Err(format!(
                "{} does not handle IPC action `{other}`",
                self.surface_id
            )),
        }
    }
}

// ============================================================================
// Card Sub-Builders (Rich Markup Body, Progress Bar, Action Pills, Overflow Pill)
// ============================================================================

fn visual_ordered_entries<'a>(
    active_toasts: &'a [ActiveToast],
    group_by_app: bool,
    max_visible: usize,
    anchor: NotificationAnchor,
    expanded_decks: &HashSet<String>,
) -> Vec<ToastDeckEntry<'a>> {
    let mut entries =
        plan_toast_display(active_toasts, group_by_app, max_visible, expanded_decks).entries;
    if anchor.is_bottom() {
        entries.reverse();
    }
    entries
}

fn resolve_monitor_scale(ctx: &SurfaceContext) -> f32 {
    ctx.monitor_name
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
        .unwrap_or(1.0)
}

#[expect(
    clippy::too_many_arguments,
    reason = "rich text builder receives notification ID, spans, fallback, theme, and URL callback"
)]
fn build_rich_body_el(
    id: u32,
    spans: &[MarkupSpan],
    body_plain: &str,
    expanded: bool,
    look: &Look,
    card_fill: Color,
    font_scale: f32,
    callbacks: Arc<dyn NotificationToastCallbacks>,
) -> Option<El> {
    let c = &look.kit.c;
    let body_font = scale_text_style(
        TextStyle::new(12.0, 400.0).family(look.kit.ty.ui.family),
        font_scale,
    );

    if spans.is_empty() {
        if body_plain.is_empty() {
            return None;
        }
        let mut t = text(body_plain)
            .key(format!("notif-body-{id}"))
            .font(body_font)
            .color(c.text_muted);
        t = if expanded { t.wrap() } else { t.max_lines(5) };
        return Some(t);
    }

    let link_ink = readable_accent_ink(look, card_fill, card_fill, card_fill, card_fill);
    let mut full_text = String::new();
    let mut rune_spans: Vec<Span> = Vec::new();
    let mut strikes: Vec<(usize, usize, Option<Color>)> = Vec::new();
    let mut links: Vec<Link> = Vec::new();

    for span in spans {
        if span.text.is_empty() {
            continue;
        }
        let start = full_text.len();
        full_text.push_str(&span.text);
        let end = full_text.len();

        let valid_link = span.link.as_deref().and_then(validate_url);
        let has_link = valid_link.is_some();
        if span.bold || span.italic || span.underline || has_link {
            let mut rs = Span::new(start, end);
            if span.bold {
                rs = rs.weight(650.0);
            }
            if span.italic {
                rs = rs.italic();
            }
            if let Some(url) = valid_link {
                rs = rs.color(link_ink).underline(link_ink);
                links.push(
                    Link::new(start..end, url.clone())
                        .href(url)
                        .hover(LinkPaint::new().color(c.text_strong).underline(link_ink)),
                );
            } else if span.underline {
                rs = rs.underline(c.text_muted);
            }
            rune_spans.push(rs);
        }

        if span.strikethrough {
            strikes.push((start, end, Some(c.text_muted)));
        }
    }

    if full_text.is_empty() {
        return None;
    }

    let mut t = text(full_text)
        .key(format!("notif-body-{id}"))
        .font(body_font)
        .color(c.text_muted);

    if !rune_spans.is_empty() {
        t = t.spans(rune_spans);
    }
    if !strikes.is_empty() {
        t = t.strikes(strikes);
    }
    let has_links = !links.is_empty();
    for link in links {
        t = t.link(link);
    }
    if has_links {
        t = t.on_link(move |_host: &mut SurfaceHost, url: &str, _tx: &mut Tx| {
            if let Some(valid) = validate_url(url) {
                callbacks.on_open_url(&valid);
            }
        });
    }

    t = if expanded { t.wrap() } else { t.max_lines(5) };
    Some(t)
}

fn build_progress_bar(
    id: u32,
    raw_value: u8,
    is_critical: bool,
    look: &Look,
    corner_radius: f32,
    font_scale: f32,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let pct = raw_value.min(100);
    let frac = f32::from(pct) / 100.0;
    let bar_h = 4.0;
    let bar_r = resolve_pill_radius(bar_h * 0.5, corner_radius);
    let fill_color = if is_critical {
        c.danger.fg
    } else {
        c.bg_accent
    };

    let mut track = row()
        .key(format!("notif-progress-track-{id}"))
        .grow(1.0)
        .min_w(0.0)
        .h(bar_h)
        .radius(bar_r)
        .clip_rounded(bar_r)
        .fill(kit.alpha(look.fill.muted, 0.85));

    if frac > 0.0 {
        track = track.child(
            el().key(format!("notif-progress-fill-{id}"))
                .grow(frac)
                .min_w(0.0)
                .h(bar_h)
                .fill(fill_color),
        );
    }
    if frac < 1.0 {
        track = track.child(el().grow(1.0 - frac).min_w(0.0).h(bar_h));
    }

    row()
        .key(format!("notif-progress-{id}"))
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .items_center()
        .child(track)
        .child(
            text(format!("{pct}%"))
                .key(format!("notif-progress-pct-{id}"))
                .font(scale_text_style(
                    TextStyle::new(10.5, 600.0).family(look.kit.ty.ui.family),
                    font_scale,
                ))
                .color(c.text_muted),
        )
}

#[expect(
    clippy::too_many_arguments,
    reason = "action pill builder requires notification ID, actions, urgency, keyboard hint flag, max width, theme, and callback"
)]
fn build_action_pills(
    id: u32,
    actions: &[&NotificationAction],
    is_critical: bool,
    show_key_hints: bool,
    max_pill_w: f32,
    look: &Look,
    card_fill: Color,
    corner_radius: f32,
    font_scale: f32,
    callbacks: Arc<dyn NotificationToastCallbacks>,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let pill_r = resolve_panel_radius(look.round(6.0), corner_radius);
    let pill_font = scale_text_style(
        TextStyle::new(11.5, 600.0).family(look.kit.ty.ui.family),
        font_scale,
    );

    let mut strip = row()
        .key(format!("notif-actions-{id}"))
        .w_full()
        .min_w(0.0)
        .flex_wrap()
        .gap(6.0);

    for (idx, action) in actions.iter().enumerate() {
        let label_text = if action.label.is_empty() {
            action.key.as_str()
        } else {
            action.label.as_str()
        };
        let display_label = if show_key_hints && idx < 9 {
            format!("[{}] {}", idx + 1, label_text)
        } else {
            label_text.to_owned()
        };

        let is_primary = idx == 0;
        let (rest_fill, hover_fill, press_fill, border_col, ink) = if is_primary && is_critical {
            let rf = kit.alpha(c.danger.bg, 0.28);
            let hf = kit.alpha(c.danger.bg, 0.38);
            let pf = kit.alpha(c.danger.bg, 0.48);
            (rf, hf, pf, kit.alpha(c.danger.fg, 0.65), c.danger.fg)
        } else if is_primary {
            let rf = kit.alpha(c.bg_accent, 0.16);
            let hf = kit.alpha(c.bg_accent, 0.25);
            let pf = kit.alpha(c.bg_accent, 0.34);
            let ink = readable_accent_ink(look, card_fill, rf, hf, pf);
            (rf, hf, pf, kit.alpha(c.bg_accent, 0.38), ink)
        } else {
            (
                look.fill.muted,
                c.hover,
                c.pressed,
                c.border_muted,
                c.text_base,
            )
        };

        let cb = Arc::clone(&callbacks);
        let action_key = action.key.clone();
        let pill = el()
            .key(format!("notif-action-{id}-{}", action.key))
            .role("button")
            .label(label_text)
            .max_w(max_pill_w)
            .min_w(0.0)
            .px(10.0)
            .py(5.0)
            .radius(pill_r)
            .fill(rest_fill)
            .hover_fill(hover_fill)
            .press_fill(press_fill)
            .border(1.0, border_col)
            .cursor(Cursor::Pointer)
            .on_press(move |_host: &mut SurfaceHost| {
                cb.on_invoke_action(id, &action_key);
            })
            .child(text(display_label).font(pill_font).color(ink).truncate());

        strip = strip.child(pill);
    }

    strip
}

fn build_overflow_pill(
    overflow_count: usize,
    look: &Look,
    effects: &SurfaceEffects,
    corner_radius: f32,
    font_scale: f32,
    transition: Transition,
    callbacks: Arc<dyn NotificationToastCallbacks>,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let pill_r = resolve_pill_radius(999.0, corner_radius);
    let pill_fill = if look.transparency.enabled {
        look.transparency.overlay_color(c.bg_base)
    } else {
        kit.alpha(c.bg_base, 0.96)
    };
    let label = if overflow_count == 1 {
        "+1 more notification".to_owned()
    } else {
        format!("+{overflow_count} more notifications")
    };
    let accent_ink = readable_accent_ink(look, pill_fill, pill_fill, c.hover, c.pressed);

    let (border_w, border_color) =
        resolve_panel_card_border(1.0, kit.alpha(c.border_base, 0.8), Some(effects));

    let mut pill = row()
        .key("notifications-overflow-pill")
        .role("button")
        .label(&label)
        .px(12.0)
        .py(6.0)
        .gap(6.0)
        .items_center()
        .radius(pill_r)
        .fill(pill_fill)
        .hover_fill(c.hover)
        .press_fill(c.pressed)
        .hit()
        .cursor(Cursor::Pointer)
        .on_press(move |_host: &mut SurfaceHost| {
            callbacks.on_open_center();
        })
        .child(icon(&LUCIDE_BELL_ICON, 12.0).color(accent_ink))
        .child(
            text(label)
                .font(scale_text_style(
                    TextStyle::new(11.5, 600.0).family(look.kit.ty.ui.family),
                    font_scale,
                ))
                .color(c.text_strong),
        );

    if border_w > 0.0 {
        pill = pill.border(border_w, border_color);
    }

    pill = effects.apply_to(pill).transition(transition);

    row()
        .key("notifications-overflow-wrap")
        .w_full()
        .justify_center()
        .child(pill)
}

// ============================================================================
// Headless Rune Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs;
    use std::path::Path;
    use std::sync::{Arc, Mutex};

    use rune::{
        Env, Key, KeyEvent, KeyPolicy, Mods, OverlayInput, OverlayLevel, PointerButton, Runtime,
    };
    use runeshell_core::{
        ShellAction, ShellComponent, ShellDispatcher, ShellPrefs, SurfaceContext, SurfaceHost,
        SurfacePlacement,
    };
    use runeshell_services::{
        ActiveToast, BarConfig, BarPosition, ClockSnapshot, HyprlandGeometry, HyprlandMonitor,
        HyprlandSnapshot, LauncherSnapshot, MarkupSpan, NotificationAction, NotificationAnchor,
        NotificationImageData, NotificationOverlayHint, NotificationRecord, NotificationSnapshot,
        NotificationUrgency, NotificationsConfig, ShellConfig, ShellSnapshot, ShellStyleConfig,
        ShellTheme, SliceRevisions, ThemeSource,
    };
    use strata_kit::look::Look;
    use tempfile::TempDir;

    use super::{
        NOTIFICATION_IMAGE_POOL_CAP, NOTIFICATION_TOAST_NAMESPACE, NOTIFICATION_TOAST_SURFACE_ID,
        NotificationImagePool, NotificationImageStatus, NotificationToastHooks,
        NotificationToastSurface, compute_toast_margins, format_relative_time, plan_toast_display,
        unpremultiply_rgba_to_straight,
    };

    const BASE_NOW_MS: i64 = 1_700_000_000_000;

    fn make_toast(id: u32, app: &str, summary: &str, body: &str) -> ActiveToast {
        ActiveToast {
            record: NotificationRecord {
                id,
                app_name: app.to_owned(),
                desktop_entry: None,
                source_origin: None,
                category: None,
                app_icon: String::new(),
                app_icon_path: None,
                app_icon_symbolic: false,
                image_path: None,
                summary: summary.to_owned(),
                body_spans: vec![MarkupSpan {
                    text: body.to_owned(),
                    ..MarkupSpan::default()
                }],
                body_plain: body.to_owned(),
                urgency: NotificationUrgency::Normal,
                actions: Vec::new(),
                overlay: NotificationOverlayHint::default(),
                sender_pid: None,
                created_at_ms: BASE_NOW_MS - 120_000,
                silenced: false,
                read: false,
            },
            image_data: None,
            timeout_ms: Some(8000),
            remaining_ms: Some(8000),
        }
    }

    fn make_ctx(
        toasts: Vec<ActiveToast>,
        notif_cfg: NotificationsConfig,
        look: Look,
        is_light: bool,
        corner_radius: f32,
    ) -> SurfaceContext {
        let mut theme = ShellTheme::load_from_dir(
            &ThemeSource::Bundled {
                id: "catppuccin-mocha".to_owned(),
            },
            Path::new("/nonexistent-omarchy-theme-dir"),
        );
        theme.look = look;
        theme.is_light = is_light;

        let mut hypr = HyprlandSnapshot::disconnected();
        hypr.monitors.push(HyprlandMonitor {
            id: 0,
            name: "DP-1".to_owned(),
            width: 1920,
            height: 1080,
            scale: 1.0,
            active_workspace_id: 1,
            focused: true,
        });

        let snapshot = ShellSnapshot {
            hyprland: hypr,
            clock: ClockSnapshot::now(),
            launcher: LauncherSnapshot::unavailable(),
            theme,
            theme_source: ThemeSource::Bundled {
                id: "catppuccin-mocha".to_owned(),
            },
            config: ShellConfig {
                bar: BarConfig {
                    position: BarPosition::Top,
                    ..BarConfig::default()
                },
                ..ShellConfig::default()
            },
            style: ShellStyleConfig::default(),
            geometry: HyprlandGeometry {
                corner_radius,
                gaps_out: 8.0,
                animations_enabled: false,
                ..HyprlandGeometry::default()
            },
            tray: Default::default(),
            media: Default::default(),
            network: Default::default(),
            power: Default::default(),
            pipewire: Default::default(),
            idle: Default::default(),
            fcitx5: Default::default(),
            bluetooth: Default::default(),
            clipboard: Vec::new(),
            polkit: Default::default(),
            background: Default::default(),
            notifications: NotificationSnapshot {
                dbus_owned: true,
                owner_name: Some("RuneShell".to_owned()),
                dnd: false,
                fullscreen_quiet_active: false,
                timers_paused: false,
                active_toasts: toasts,
                history: Vec::new(),
                unread_count: 0,
                muted_apps: Vec::new(),
                config: notif_cfg,
            },
            slices: SliceRevisions::initial(),
            revision: 1,
        };

        SurfaceContext {
            surface_id: NOTIFICATION_TOAST_SURFACE_ID,
            snapshot,
            prefs: ShellPrefs::default(),
            visible_surfaces: BTreeSet::new(),
            preview_mode: false,
            socket_label: "test.sock".to_owned(),
            monitor_name: Some("DP-1".to_owned()),
            monitor_global_id: Some(1),
            monitor_size: (1920.0, 1080.0),
            floating_margins: (10.0, 8.0),
            bar_hidden: false,
            under_fullscreen: false,
            active_popout_owner: None,
            elapsed_secs: 0.0,
        }
    }

    fn mount_runtime(
        surface: NotificationToastSurface,
        ctx: SurfaceContext,
    ) -> Runtime<SurfaceHost> {
        let size = ctx.monitor_size;
        let host = SurfaceHost::new(Box::new(surface), ctx, ShellDispatcher::noop());
        let mut rt = Runtime::new(
            host,
            |state: &SurfaceHost, cx: &mut rune::Cx<SurfaceHost>| {
                state.component.view(&state.ctx, cx)
            },
            size,
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt
    }

    fn point_in_any_hit(hits: &[[f32; 4]], x: f32, y: f32) -> bool {
        hits.iter()
            .any(|r| x >= r[0] && x <= r[2] && y >= r[1] && y <= r[3])
    }

    fn key_event(key: Key) -> KeyEvent {
        KeyEvent {
            key,
            mods: Mods::default(),
        }
    }

    #[test]
    fn surface_spec_enforces_regions_unmapped_prewarm_false_and_dynamic_key_policy() {
        let surface = NotificationToastSurface::noop();
        let spec = surface.spec();
        assert_eq!(spec.id, NOTIFICATION_TOAST_SURFACE_ID);
        assert_eq!(spec.namespace, NOTIFICATION_TOAST_NAMESPACE);
        assert_eq!(spec.placement, SurfacePlacement::FullScreen);
        assert_eq!(spec.level, OverlayLevel::AboveStatus);
        assert_eq!(spec.keys, KeyPolicy::None);
        assert_eq!(spec.input, OverlayInput::Regions);
        assert!(!spec.visible_on_start);
        assert!(!spec.should_prewarm());

        surface.set_keyboard_mode(true);
        assert_eq!(surface.spec().keys, KeyPolicy::Exclusive);
        surface.set_keyboard_mode(false);
        assert_eq!(surface.spec().keys, KeyPolicy::None);
    }

    #[test]
    fn empty_active_toasts_emits_zero_hit_regions_and_should_not_be_visible() {
        let surface = NotificationToastSurface::noop().with_now_ms_override(BASE_NOW_MS);
        let ctx = make_ctx(
            Vec::new(),
            NotificationsConfig::default(),
            Look::fallback(true),
            false,
            10.0,
        );
        assert!(!surface.should_be_visible(&ctx));

        let rt = mount_runtime(surface, ctx);
        assert!(
            rt.hit_regions().is_empty(),
            "0 active toasts must produce 0 hit regions, got {:?}",
            rt.hit_regions()
        );
        assert!(
            rt.elements().iter().all(|e| !e
                .key
                .as_deref()
                .unwrap_or("")
                .starts_with("notif-card-")),
            "no toast cards should render when empty"
        );
    }

    #[test]
    fn dark_and_light_themes_square_mode_critical_progress_rich_markup_and_actions() {
        for (is_light, corner_radius, label) in [
            (false, 10.0, "dark-rounded"),
            (true, 10.0, "light-rounded"),
            (false, 0.0, "dark-square"),
        ] {
            let mut critical_toast = make_toast(
                1,
                "System",
                "Battery Critical",
                "Plug in charger immediately",
            );
            critical_toast.record.urgency = NotificationUrgency::Critical;
            critical_toast.record.overlay.value = Some(15);
            critical_toast.record.overlay.omarchy_glyph = Some("󰂃".to_owned());
            critical_toast.record.body_spans = vec![
                MarkupSpan {
                    text: "Urgent ".to_owned(),
                    bold: true,
                    ..MarkupSpan::default()
                },
                MarkupSpan {
                    text: "warning ".to_owned(),
                    italic: true,
                    ..MarkupSpan::default()
                },
                MarkupSpan {
                    text: "underline ".to_owned(),
                    underline: true,
                    ..MarkupSpan::default()
                },
                MarkupSpan {
                    text: "old ".to_owned(),
                    strikethrough: true,
                    ..MarkupSpan::default()
                },
                MarkupSpan {
                    text: "details".to_owned(),
                    link: Some("https://example.com/power".to_owned()),
                    ..MarkupSpan::default()
                },
            ];
            critical_toast.record.actions = vec![
                NotificationAction {
                    key: "default".to_owned(),
                    label: "Open".to_owned(),
                    icon_name: None,
                    omarchy_argv: None,
                },
                NotificationAction {
                    key: "power-saver".to_owned(),
                    label: "Power Saver".to_owned(),
                    icon_name: None,
                    omarchy_argv: None,
                },
                NotificationAction {
                    key: "snooze".to_owned(),
                    label: "Snooze".to_owned(),
                    icon_name: None,
                    omarchy_argv: None,
                },
            ];
            critical_toast.image_data = Some(NotificationImageData {
                width: 8,
                height: 8,
                rgba: Arc::from(vec![200u8; 8 * 8 * 4]),
            });

            let opened_urls = Arc::new(Mutex::new(Vec::<String>::new()));
            let invoked = Arc::new(Mutex::new(Vec::<u32>::new()));
            let invoked_actions = Arc::new(Mutex::new(Vec::<(u32, String)>::new()));
            let dismissed = Arc::new(Mutex::new(Vec::<u32>::new()));
            let urls_sink = Arc::clone(&opened_urls);
            let inv_sink = Arc::clone(&invoked);
            let act_sink = Arc::clone(&invoked_actions);
            let dis_sink = Arc::clone(&dismissed);

            let hooks = NotificationToastHooks::new()
                .on_invoke(move |id| inv_sink.lock().expect("lock").push(id))
                .on_dismiss(move |id| dis_sink.lock().expect("lock").push(id))
                .on_open_url(move |u| urls_sink.lock().expect("lock").push(u.to_owned()))
                .on_invoke_action(move |id, key| {
                    act_sink.lock().expect("lock").push((id, key.to_owned()))
                });

            let surface =
                NotificationToastSurface::new(Arc::new(hooks)).with_now_ms_override(BASE_NOW_MS);
            let look = Look::fallback(!is_light);
            let danger_fg = look.kit.c.danger.fg;
            let ctx = make_ctx(
                vec![critical_toast],
                NotificationsConfig::default(),
                look,
                is_light,
                corner_radius,
            );
            assert!(surface.should_be_visible(&ctx));

            let mut rt = mount_runtime(surface, ctx);
            let elems = rt.elements();

            let card = elems
                .iter()
                .find(|e| e.key.as_deref() == Some("notif-card-1"))
                .expect("critical toast card");
            assert_eq!(
                card.border_color,
                Some(danger_fg),
                "{label}: critical card must use danger.fg border"
            );
            if corner_radius == 0.0 {
                assert_eq!(
                    card.radius, 0.0,
                    "square mode must enforce strict 0.0 corner radius"
                );
            }

            // Critical left accent bar, progress bar, thumbnail, rich body, and action pills present.
            assert!(
                elems
                    .iter()
                    .any(|e| e.key.as_deref() == Some("notif-critical-bar-1")),
                "{label}: missing 3px critical danger bar"
            );
            assert!(
                elems
                    .iter()
                    .any(|e| e.key.as_deref() == Some("notif-progress-1")),
                "{label}: missing progress bar"
            );
            assert!(
                elems
                    .iter()
                    .any(|e| e.key.as_deref() == Some("notif-thumb-1")),
                "{label}: missing inline RGBA thumbnail"
            );
            assert!(
                elems
                    .iter()
                    .any(|e| e.key.as_deref() == Some("notif-action-1-power-saver")),
                "{label}: missing primary action pill"
            );
            assert!(
                elems
                    .iter()
                    .all(|e| e.key.as_deref() != Some("notif-action-1-default")),
                "{label}: 'default' action must not render as a button"
            );

            // Clicking the action pill fires on_invoke_action without invoking the card default.
            let act_rect = elems
                .iter()
                .find(|e| e.key.as_deref() == Some("notif-action-1-power-saver"))
                .expect("action pill")
                .rect;
            let cx = act_rect[0] + act_rect[2] * 0.5;
            let cy = act_rect[1] + act_rect[3] * 0.5;
            rt.pointer_move(cx, cy);
            rt.pointer_down(cx, cy);
            rt.pointer_up(cx, cy);
            rt.frame(0.0);
            assert_eq!(
                *invoked_actions.lock().expect("lock"),
                vec![(1, "power-saver".to_owned())]
            );
            assert!(
                invoked.lock().expect("lock").is_empty(),
                "{label}: clicking action pill must not bubble to card on_invoke"
            );
            assert!(
                dismissed.lock().expect("lock").is_empty(),
                "{label}: clicking action pill must not fire on_dismiss"
            );

            // Clicking the rich hyperlink inside the body opens the URL without firing default invoke.
            let (lx, ly) = rt
                .find("https://example.com/power")
                .expect("rich hyperlink hit target");
            rt.pointer_move(lx, ly);
            rt.pointer_down(lx, ly);
            rt.pointer_up(lx, ly);
            rt.frame(0.0);
            assert_eq!(
                *opened_urls.lock().expect("lock"),
                vec!["https://example.com/power".to_owned()]
            );
            assert!(
                invoked.lock().expect("lock").is_empty(),
                "{label}: clicking hyperlink must not bubble to card on_invoke"
            );

            // Clicking the compact `×` dismiss button fires on_dismiss cleanly without invoking card.
            let dismiss_rect = rt
                .elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some("notif-dismiss-1"))
                .expect("dismiss button")
                .rect;
            let dx = dismiss_rect[0] + dismiss_rect[2] * 0.5;
            let dy = dismiss_rect[1] + dismiss_rect[3] * 0.5;
            rt.pointer_move(dx, dy);
            rt.pointer_down(dx, dy);
            rt.pointer_up(dx, dy);
            rt.frame(0.0);
            assert_eq!(*dismissed.lock().expect("lock"), vec![1]);
            assert!(
                invoked.lock().expect("lock").is_empty(),
                "{label}: clicking dismiss button must not bubble to card on_invoke"
            );
        }
    }

    #[test]
    fn per_app_collapsible_deck_and_flat_stack_with_overflow_pill_and_strict_hit_regions() {
        // 6 toasts across 5 apps: Discord has 2 toasts (ids 10 & 11), plus 4 distinct apps.
        let toasts = vec![
            make_toast(10, "Discord", "New DM from Alice", "Hey!"),
            make_toast(11, "Discord", "Channel mention", "@here update"),
            make_toast(12, "GitHub", "PR approved", "Looks good to merge"),
            make_toast(13, "Slack", "Standup in 5m", "Join #eng"),
            make_toast(14, "Calendar", "Design review", "Starts at 2pm"),
            make_toast(15, "Mail", "Invoice ready", "Download PDF"),
        ];

        // 1. Default `group_by_app = true`, `max_visible = 4`:
        //    Discord (2 grouped -> 1 deck), GitHub, Slack, Calendar visible; Mail overflows (+1).
        let center_opened = Arc::new(Mutex::new(0usize));
        let center_sink = Arc::clone(&center_opened);
        let dismissed = Arc::new(Mutex::new(Vec::<u32>::new()));
        let dis_sink = Arc::clone(&dismissed);
        let invoked = Arc::new(Mutex::new(Vec::<u32>::new()));
        let inv_sink = Arc::clone(&invoked);

        let hooks = NotificationToastHooks::new()
            .on_open_center(move || *center_sink.lock().expect("lock") += 1)
            .on_dismiss(move |id| dis_sink.lock().expect("lock").push(id))
            .on_invoke(move |id| inv_sink.lock().expect("lock").push(id));

        let surface =
            NotificationToastSurface::new(Arc::new(hooks)).with_now_ms_override(BASE_NOW_MS);
        let cfg_grouped = NotificationsConfig {
            group_by_app: true,
            max_visible: 4,
            ..NotificationsConfig::default()
        };
        let ctx = make_ctx(
            toasts.clone(),
            cfg_grouped,
            Look::fallback(true),
            false,
            8.0,
        );
        let mut rt = mount_runtime(surface, ctx);

        // Collapsed Discord deck shows head card (10), deck toggle pill (+1), peek strip, and NOT card 11.
        let elems = rt.elements();
        assert!(
            elems
                .iter()
                .any(|e| e.key.as_deref() == Some("notif-card-10"))
        );
        assert!(
            elems
                .iter()
                .all(|e| e.key.as_deref() != Some("notif-card-11"))
        );
        assert!(
            elems
                .iter()
                .any(|e| e.key.as_deref() == Some("notif-deck-toggle-discord"))
        );
        assert!(
            elems
                .iter()
                .any(|e| e.key.as_deref() == Some("notif-deck-peek-discord"))
        );
        let overflow_el = elems
            .iter()
            .find(|e| e.key.as_deref() == Some("notifications-overflow-pill"))
            .expect("overflow pill for 5th app");

        // Hit-region verification: ONLY cards + peek strip + overflow pill are hit regions!
        // Empty left/center background coordinates MUST NOT intersect any hit region.
        let hits = rt.hit_regions().to_vec();
        assert!(!hits.is_empty());
        assert!(
            !point_in_any_hit(&hits, 100.0, 100.0),
            "top-left empty desktop must pass through clicks"
        );
        assert!(
            !point_in_any_hit(&hits, 960.0, 540.0),
            "screen center empty desktop must pass through clicks"
        );
        assert!(
            !point_in_any_hit(&hits, 20.0, 1060.0),
            "bottom-left empty desktop must pass through clicks"
        );
        // Card 10 center MUST be inside a hit region.
        let card10_rect = elems
            .iter()
            .find(|e| e.key.as_deref() == Some("notif-card-10"))
            .expect("card 10")
            .rect;
        assert!(point_in_any_hit(
            &hits,
            card10_rect[0] + card10_rect[2] * 0.5,
            card10_rect[1] + card10_rect[3] * 0.5
        ));
        // Overflow pill center MUST be inside a hit region.
        let ov_x = overflow_el.rect[0] + overflow_el.rect[2] * 0.5;
        let ov_y = overflow_el.rect[1] + overflow_el.rect[3] * 0.5;
        assert!(point_in_any_hit(&hits, ov_x, ov_y));

        // Click the overflow pill -> opens Notification Center.
        rt.pointer_move(ov_x, ov_y);
        rt.pointer_down(ov_x, ov_y);
        rt.pointer_up(ov_x, ov_y);
        rt.frame(0.0);
        assert_eq!(*center_opened.lock().expect("lock"), 1);
        assert!(
            invoked.lock().expect("lock").is_empty(),
            "clicking overflow pill must not invoke any card"
        );

        // Click the Discord deck toggle badge -> expands inline to reveal card 11 + Clear button!
        let toggle_rect = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("notif-deck-toggle-discord"))
            .expect("deck toggle")
            .rect;
        let tx = toggle_rect[0] + toggle_rect[2] * 0.5;
        let ty = toggle_rect[1] + toggle_rect[3] * 0.5;
        rt.pointer_move(tx, ty);
        rt.pointer_down(tx, ty);
        rt.pointer_up(tx, ty);
        rt.frame(0.0);
        assert!(
            invoked.lock().expect("lock").is_empty(),
            "clicking deck toggle badge must not bubble to card on_invoke"
        );
        let elems_expanded = rt.elements();
        assert!(
            elems_expanded
                .iter()
                .any(|e| e.key.as_deref() == Some("notif-card-11")),
            "expanding Discord deck must render card 11 inline"
        );
        assert!(
            elems_expanded
                .iter()
                .any(|e| e.key.as_deref() == Some("notif-deck-dismiss-discord")),
            "expanded deck must offer Clear deck button"
        );

        // Click Clear deck button -> dismisses BOTH Discord notifications (10 & 11) without invoking card.
        let clear_rect = elems_expanded
            .iter()
            .find(|e| e.key.as_deref() == Some("notif-deck-dismiss-discord"))
            .expect("clear deck")
            .rect;
        let clx = clear_rect[0] + clear_rect[2] * 0.5;
        let cly = clear_rect[1] + clear_rect[3] * 0.5;
        rt.pointer_move(clx, cly);
        rt.pointer_down(clx, cly);
        rt.pointer_up(clx, cly);
        rt.frame(0.0);
        assert_eq!(*dismissed.lock().expect("lock"), vec![10, 11]);
        assert!(
            invoked.lock().expect("lock").is_empty(),
            "clicking Clear deck button must not bubble to card on_invoke"
        );

        // 2. Chronological flat stack (`group_by_app = false`, `max_visible = 4`):
        //    Shows 10, 11, 12, 13 directly with NO deck toggle pill, and +2 overflow!
        let cfg_flat = NotificationsConfig {
            group_by_app: false,
            max_visible: 4,
            ..NotificationsConfig::default()
        };
        let plan_flat = plan_toast_display(&toasts, false, 4, &Default::default());
        assert_eq!(plan_flat.entries.len(), 4);
        assert_eq!(plan_flat.overflow_count, 2);

        let ctx_flat = make_ctx(toasts, cfg_flat, Look::fallback(true), false, 8.0);
        let rt_flat = mount_runtime(
            NotificationToastSurface::noop().with_now_ms_override(BASE_NOW_MS),
            ctx_flat,
        );
        let flat_elems = rt_flat.elements();
        for id in [10, 11, 12, 13] {
            assert!(
                flat_elems
                    .iter()
                    .any(|e| e.key.as_deref() == Some(format!("notif-card-{id}").as_str())),
                "flat stack must render toast {id}"
            );
        }
        assert!(
            flat_elems
                .iter()
                .all(|e| e.key.as_deref() != Some("notif-card-14"))
        );
        assert!(
            flat_elems.iter().all(|e| !e
                .key
                .as_deref()
                .unwrap_or("")
                .starts_with("notif-deck-toggle-")),
            "flat stack must not show deck toggles"
        );
        assert!(
            flat_elems
                .iter()
                .any(|e| e.key.as_deref() == Some("notifications-overflow-pill"))
        );
        assert_eq!(
            rt_flat.hit_regions().len(),
            5,
            "4 flat cards + 1 overflow pill must emit exactly 5 hit regions"
        );
    }

    #[test]
    fn all_six_anchors_position_cards_in_expected_edges_with_bar_clearance() {
        let toast = make_toast(1, "App", "Anchored Toast", "Testing placement");

        for anchor in NotificationAnchor::ALL {
            let cfg = NotificationsConfig {
                anchor,
                width: 344,
                ..NotificationsConfig::default()
            };
            let mut ctx = make_ctx(vec![toast.clone()], cfg, Look::fallback(true), false, 8.0);
            // Put bar on bottom when testing bottom anchors so bar clearance is verified on both edges.
            ctx.snapshot.config.bar.position = if anchor.is_bottom() {
                BarPosition::Bottom
            } else {
                BarPosition::Top
            };
            let margins = compute_toast_margins(&ctx);
            if anchor.is_top() {
                assert!((margins.top - 38.0).abs() < 0.5, "top bar 30 + gaps 8 = 38");
            } else {
                assert!(
                    (margins.bottom - 38.0).abs() < 0.5,
                    "bottom bar 30 + gaps 8 = 38"
                );
            }

            let rt = mount_runtime(
                NotificationToastSurface::noop().with_now_ms_override(BASE_NOW_MS),
                ctx,
            );
            let card = rt
                .elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some("notif-card-1"))
                .expect("anchored card");
            let [x, y, w, h] = card.rect;
            assert!(
                (w - 344.0).abs() < 1.0,
                "{anchor:?}: expected width 344, got {w}"
            );

            match anchor {
                NotificationAnchor::TopRight => {
                    assert!(
                        (x - (1920.0 - 8.0 - 344.0)).abs() < 1.0,
                        "{anchor:?}: x={x}"
                    );
                    assert!((y - 38.0).abs() < 1.0, "{anchor:?}: y={y}");
                }
                NotificationAnchor::TopCenter => {
                    assert!(
                        (x - (1920.0 - 344.0) * 0.5).abs() < 1.0,
                        "{anchor:?}: x={x}"
                    );
                    assert!((y - 38.0).abs() < 1.0, "{anchor:?}: y={y}");
                }
                NotificationAnchor::TopLeft => {
                    assert!((x - 8.0).abs() < 1.0, "{anchor:?}: x={x}");
                    assert!((y - 38.0).abs() < 1.0, "{anchor:?}: y={y}");
                }
                NotificationAnchor::BottomRight => {
                    assert!(
                        (x - (1920.0 - 8.0 - 344.0)).abs() < 1.0,
                        "{anchor:?}: x={x}"
                    );
                    assert!(
                        ((y + h) - (1080.0 - 38.0)).abs() < 1.0,
                        "{anchor:?}: bottom={}",
                        y + h
                    );
                }
                NotificationAnchor::BottomCenter => {
                    assert!(
                        (x - (1920.0 - 344.0) * 0.5).abs() < 1.0,
                        "{anchor:?}: x={x}"
                    );
                    assert!(
                        ((y + h) - (1080.0 - 38.0)).abs() < 1.0,
                        "{anchor:?}: bottom={}",
                        y + h
                    );
                }
                NotificationAnchor::BottomLeft => {
                    assert!((x - 8.0).abs() < 1.0, "{anchor:?}: x={x}");
                    assert!(
                        ((y + h) - (1080.0 - 38.0)).abs() < 1.0,
                        "{anchor:?}: bottom={}",
                        y + h
                    );
                }
            }
        }
    }

    #[test]
    fn keyboard_mode_navigates_invokes_actions_expands_dismisses_and_escapes() {
        let mut t1 = make_toast(101, "Discord", "Msg 1", "First");
        t1.record.actions = vec![
            NotificationAction {
                key: "reply".to_owned(),
                label: "Reply".to_owned(),
                icon_name: None,
                omarchy_argv: None,
            },
            NotificationAction {
                key: "mark-read".to_owned(),
                label: "Mark Read".to_owned(),
                icon_name: None,
                omarchy_argv: None,
            },
        ];
        let t2 = make_toast(102, "Discord", "Msg 2", "Second");
        let t3 = make_toast(103, "Calendar", "Meeting", "Third");

        let events = Arc::new(Mutex::new(Vec::<String>::new()));
        let e1 = Arc::clone(&events);
        let e2 = Arc::clone(&events);
        let e3 = Arc::clone(&events);
        let e4 = Arc::clone(&events);
        let e5 = Arc::clone(&events);

        let hooks = NotificationToastHooks::new()
            .on_invoke(move |id| e1.lock().expect("lock").push(format!("invoke:{id}")))
            .on_invoke_action(move |id, key| {
                e2.lock().expect("lock").push(format!("action:{id}:{key}"))
            })
            .on_dismiss(move |id| e3.lock().expect("lock").push(format!("dismiss:{id}")))
            .on_hover_pause(move |p| e4.lock().expect("lock").push(format!("pause:{p}")))
            .on_mute_app(move |app| e5.lock().expect("lock").push(format!("mute:{app}")));

        let surface = NotificationToastSurface::new(Arc::new(hooks));
        let ctx = make_ctx(
            vec![t1, t2, t3],
            NotificationsConfig {
                group_by_app: true,
                ..NotificationsConfig::default()
            },
            Look::fallback(true),
            false,
            8.0,
        );

        // Inactive keyboard mode must not intercept keys.
        assert!(!surface.handle_key(&ctx, &key_event(Key::Down)));

        // Enabling keyboard mode pauses timers and defaults selection to first visible card (101).
        surface.set_keyboard_mode(true);
        assert!(surface.is_keyboard_mode());
        assert_eq!(surface.selected_toast_id(&ctx), Some(101));

        // Pressing '2' invokes 2nd visible action ("mark-read") on card 101 and exits keyboard mode.
        assert!(surface.handle_key(&ctx, &key_event(Key::Text("2".to_owned()))));
        assert!(!surface.is_keyboard_mode());

        // Re-enable keyboard mode to test deck expansion, navigation, invoke, dismiss, and Escape.
        surface.set_keyboard_mode(true);
        // Out-of-range digit ('9') is handled without exiting keyboard mode.
        assert!(surface.handle_key(&ctx, &key_event(Key::Text("9".to_owned()))));
        assert!(surface.is_keyboard_mode());
        // Pressing 'e' expands the Discord deck (revealing 102 inline).
        assert!(surface.handle_key(&ctx, &key_event(Key::Text("e".to_owned()))));
        assert!(surface.is_deck_expanded("discord"));

        // Down / 'j' moves selection 101 -> 102 -> 103; Up / 'k' moves back 103 -> 102.
        assert!(surface.handle_key(&ctx, &key_event(Key::Down)));
        assert_eq!(surface.selected_toast_id(&ctx), Some(102));
        assert!(surface.handle_key(&ctx, &key_event(Key::Text("j".to_owned()))));
        assert_eq!(surface.selected_toast_id(&ctx), Some(103));
        assert!(surface.handle_key(&ctx, &key_event(Key::Text("k".to_owned()))));
        assert_eq!(surface.selected_toast_id(&ctx), Some(102));

        // Enter invokes selected (102) and auto-releases keyboard mode.
        assert!(surface.handle_key(&ctx, &key_event(Key::Enter)));
        assert!(!surface.is_keyboard_mode());

        // Re-enable keyboard mode to verify Delete, Backspace, and Escape.
        surface.set_keyboard_mode(true);
        assert!(surface.handle_key(&ctx, &key_event(Key::Down)));
        assert_eq!(surface.selected_toast_id(&ctx), Some(102));
        assert!(surface.handle_key(&ctx, &key_event(Key::Delete)));
        assert!(surface.handle_key(&ctx, &key_event(Key::Backspace)));

        // Escape exits keyboard mode and resumes timers.
        assert!(surface.handle_key(&ctx, &key_event(Key::Escape)));
        assert!(!surface.is_keyboard_mode());

        assert_eq!(
            *events.lock().expect("lock"),
            vec![
                "pause:true",
                "pause:false",
                "action:101:mark-read",
                "pause:true",
                "pause:false",
                "invoke:102",
                "pause:true",
                "dismiss:102",
                "dismiss:103",
                "pause:false",
            ]
        );
    }

    #[test]
    fn hover_pauses_and_resumes_timers_and_right_middle_click_dismisses() {
        let events = Arc::new(Mutex::new(Vec::<String>::new()));
        let e_pause = Arc::clone(&events);
        let e_dismiss = Arc::clone(&events);
        let e_invoke = Arc::clone(&events);

        let hooks = NotificationToastHooks::new()
            .on_hover_pause(move |p| e_pause.lock().expect("lock").push(format!("pause:{p}")))
            .on_dismiss(move |id| {
                e_dismiss
                    .lock()
                    .expect("lock")
                    .push(format!("dismiss:{id}"))
            })
            .on_invoke(move |id| e_invoke.lock().expect("lock").push(format!("invoke:{id}")));

        let surface =
            NotificationToastSurface::new(Arc::new(hooks)).with_now_ms_override(BASE_NOW_MS);
        let ctx = make_ctx(
            vec![make_toast(7, "App", "Hover test", "Body text")],
            NotificationsConfig::default(),
            Look::fallback(true),
            false,
            8.0,
        );
        let mut rt = mount_runtime(surface, ctx);

        let card_rect = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("notif-card-7"))
            .expect("card 7")
            .rect;
        let cx = card_rect[0] + card_rect[2] * 0.5;
        let cy = card_rect[1] + card_rect[3] * 0.5;

        // Pointer enter pauses timers; left-click invokes; right-click and middle-click dismiss;
        // pointer leave resumes timers.
        rt.pointer_move(cx, cy);
        rt.frame(0.0);
        rt.pointer_down(cx, cy);
        rt.pointer_up(cx, cy);
        rt.frame(0.0);
        rt.secondary_down(cx, cy);
        rt.secondary_up(cx, cy);
        rt.frame(0.0);
        rt.button_down(cx, cy, PointerButton::Middle);
        rt.button_up(cx, cy, PointerButton::Middle);
        rt.frame(0.0);
        rt.pointer_leave();
        rt.frame(0.0);

        assert_eq!(
            *events.lock().expect("lock"),
            vec![
                "pause:true",
                "invoke:7",
                "dismiss:7",
                "dismiss:7",
                "pause:false",
            ]
        );
    }

    #[test]
    fn notification_image_pool_enforces_lru_cap_32_pruning_and_unpremultiply() {
        let cache = Arc::new(rune::ImageCache::new(Arc::new(|| {})));
        let pool = NotificationImagePool::new();
        assert_eq!(pool.capacity(), NOTIFICATION_IMAGE_POOL_CAP);
        assert_eq!(pool.capacity(), 32);

        let mut all_keys = Vec::new();
        // Insert 40 distinct inline RGBA thumbnails -> pool must never exceed 32!
        for i in 0..40u8 {
            let data = NotificationImageData {
                width: 4,
                height: 4,
                rgba: Arc::from([i, i.wrapping_mul(3), 255 - i, 255].repeat(16)),
            };
            let (key, status) = pool.request_inline_rgba(&cache, &data);
            assert!(matches!(status, NotificationImageStatus::Ready(_)));
            all_keys.push(key.expect("valid key"));
            assert!(
                pool.len() <= 32,
                "LRU pool exceeded cap 32 after insert {i}: len={}",
                pool.len()
            );
        }
        assert_eq!(pool.len(), 32);

        // Retain only the last 3 keys -> drops the other 29 immediately.
        let keep: std::collections::HashSet<_> = all_keys[37..40].iter().cloned().collect();
        pool.retain_keys(&keep);
        assert_eq!(pool.len(), 3);

        // Reject unsafe local paths (e.g., `/etc/passwd`, relative path) cleanly.
        let (_, bad_etc) = pool.request_file(&cache, Path::new("/etc/passwd"), 44.0, 2.0);
        assert!(matches!(bad_etc, NotificationImageStatus::Failed));
        let (_, bad_rel) = pool.request_file(&cache, Path::new("relative/icon.png"), 44.0, 2.0);
        assert!(matches!(bad_rel, NotificationImageStatus::Failed));

        // Valid SVG file decodes bounded cleanly under TempDir.
        let dir = TempDir::new().expect("tempdir");
        let svg_path = dir.path().join("badge.svg");
        fs::write(
            &svg_path,
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32"><circle cx="16" cy="16" r="14" fill="#a7c080"/></svg>"##,
        )
        .expect("write svg");
        let (svg_key, first_status) = pool.request_file(&cache, &svg_path, 18.0, 2.0);
        assert!(svg_key.is_some());
        assert!(matches!(
            first_status,
            NotificationImageStatus::Pending | NotificationImageStatus::Ready(_)
        ));

        // Premultiplied -> straight RGBA8888 conversion accuracy.
        let straight =
            unpremultiply_rgba_to_straight(&[128, 64, 0, 128, 0, 0, 0, 0, 10, 20, 30, 255]);
        assert_eq!(
            straight,
            vec![255, 128, 0, 128, 0, 0, 0, 0, 10, 20, 30, 255]
        );

        // Clear drops all handles.
        pool.clear();
        assert!(pool.is_empty());
    }

    #[test]
    fn relative_time_formatting_and_dispatcher_adapter_behave_deterministically() {
        assert_eq!(
            format_relative_time(BASE_NOW_MS - 10_000, BASE_NOW_MS),
            "now"
        );
        assert_eq!(
            format_relative_time(BASE_NOW_MS - 60_000, BASE_NOW_MS),
            "1m ago"
        );
        assert_eq!(
            format_relative_time(BASE_NOW_MS - 300_000, BASE_NOW_MS),
            "5m ago"
        );
        assert_eq!(
            format_relative_time(BASE_NOW_MS - 7_200_000, BASE_NOW_MS),
            "2h ago"
        );
        assert_eq!(
            format_relative_time(BASE_NOW_MS - 172_800_000, BASE_NOW_MS),
            "2d ago"
        );

        let actions = Arc::new(Mutex::new(Vec::<ShellAction>::new()));
        let sink = Arc::clone(&actions);
        let dispatcher = ShellDispatcher::new(move |a| sink.lock().expect("lock").push(a));
        let surface = NotificationToastSurface::from_dispatcher(dispatcher.clone());
        assert_eq!(
            surface.on_ipc("dismiss-all", &[], &dispatcher).as_deref(),
            Ok("ok")
        );
        assert_eq!(
            surface.on_ipc("open-center", &[], &dispatcher).as_deref(),
            Ok("ok")
        );
        assert_eq!(
            surface
                .on_ipc("toggle-keyboard", &[], &dispatcher)
                .as_deref(),
            Ok("on")
        );
        assert!(surface.is_keyboard_mode());
        assert_eq!(
            surface.on_ipc("keyboard-off", &[], &dispatcher).as_deref(),
            Ok("off")
        );
        assert!(!surface.is_keyboard_mode());

        let recorded = actions.lock().expect("lock");
        assert_eq!(recorded[0], ShellAction::DismissNotification { all: true });
        assert!(matches!(
            &recorded[1],
            ShellAction::RequestPopout { owner_id, .. } if owner_id == "runeshell.notifications"
        ));
    }

    #[test]
    fn everforest_theme_transparency_effects_hyprland_gradient_and_body_expansion() {
        let ef_dir = TempDir::new().expect("everforest tempdir");
        let ef_theme_dir = ef_dir.path().join("theme");
        fs::create_dir_all(&ef_theme_dir).expect("mkdir theme");
        fs::write(ef_dir.path().join("theme.name"), "everforest\n").expect("write slug");
        fs::write(
            ef_theme_dir.join("colors.toml"),
            "mode = \"dark\"\nbackground = \"#2d353b\"\ndark_background = \"#21272c\"\nlighter_background = \"#343f44\"\nforeground = \"#d3c6aa\"\naccent = \"#a7c080\"\n",
        )
        .expect("write everforest colors");

        let settings = runeshell_services::LauncherSettings {
            transparency: runeshell_services::TransparencySettings {
                enabled: true,
                background_transparency: 25,
                raised_surface_transparency: 15,
                frosted_glass: true,
                unfocused_multiplier: 1.0,
            },
            element_glow: true,
            glow_blur: 14.0,
            element_shadow: true,
            shadow_blur: 18.0,
            shadow_offset_y: 6.0,
            ..runeshell_services::LauncherSettings::default()
        };
        let mut theme = ShellTheme::load_from_dir_with_settings(
            &ThemeSource::OmarchyLive,
            ef_dir.path(),
            &settings,
        );
        theme.effects.panel_border = true;
        theme.hyprland_border =
            runeshell_services::HyprlandBorder::parse_gradient("#a7c080 #7fbbb3 45deg", 2.0);

        let long_body = (1..=10)
            .map(|i| format!("Line {i}: Detailed build output message from compiler pipeline"))
            .collect::<Vec<_>>()
            .join("\n");
        let toast = make_toast(50, "Cargo", "Workspace Build", &long_body);

        let mut ctx = make_ctx(
            vec![toast],
            NotificationsConfig::default(),
            theme.look.clone(),
            false,
            10.0,
        );
        ctx.snapshot.theme = theme;

        let wakes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let wakes_sink = Arc::clone(&wakes);
        let cache = crate::luau_renderer::create_image_cache(move || {
            wakes_sink.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        });
        let surface = NotificationToastSurface::noop()
            .with_image_cache(cache)
            .with_now_ms_override(BASE_NOW_MS);
        let mut rt = mount_runtime(surface, ctx);

        // First frame lays out the card and queues `on_layout`; the next frame delivers `on_layout`,
        // triggers the redraw waker, and renders `notif-card-50-hypr-border` at the measured height.
        let card_before = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("notif-card-50"))
            .expect("everforest card");
        let collapsed_h = card_before.rect[3];
        assert!(
            card_before.fill.a < 0.95,
            "transparency enabled must use translucent overlay_color fill, got alpha={}",
            card_before.fill.a
        );
        let shadows = rt
            .presented_pose("notif-card-50")
            .expect("card pose")
            .shadows()
            .to_vec();
        assert!(
            shadows.len() >= 2,
            "expected drop shadow + theme glow from SurfaceEffects, got {}",
            shadows.len()
        );

        rt.frame(1.0 / 60.0);
        assert!(
            wakes.load(std::sync::atomic::Ordering::SeqCst) >= 1,
            "on_layout height change must trigger redraw waker when gradient HyprlandBorder is active"
        );
        assert!(
            rt.elements()
                .iter()
                .any(|e| e.key.as_deref() == Some("notif-card-50-hypr-border")),
            "gradient HyprlandBorder must render hyprland_border_overlay once height is measured"
        );

        // Hovering the card expands the clamped 5-line body to reveal all 10 lines -> taller card!
        let cx = card_before.rect[0] + card_before.rect[2] * 0.5;
        let cy = card_before.rect[1] + card_before.rect[3] * 0.5;
        let body_before = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("notif-body-50"))
            .expect("body before");
        assert!(
            body_before.truncate && body_before.text_cut,
            "10-line body must start line-clamped to 5 lines"
        );
        rt.pointer_move(cx, cy);
        rt.frame(1.0 / 60.0);
        // Settle layout spring so full expanded card height is reached.
        rt.frame(0.5);
        let body_after = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("notif-body-50"))
            .expect("body after");
        assert!(
            !body_after.truncate && !body_after.text_cut,
            "hovering card must unclamp 5-line body"
        );
        let expanded_h = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("notif-card-50"))
            .expect("expanded card")
            .rect[3];
        assert!(
            expanded_h > collapsed_h + 60.0,
            "hovering card must expand full body height (collapsed={collapsed_h}, expanded={expanded_h})"
        );
    }

    #[test]
    fn bar_margins_service_adapter_on_hide_and_192px_file_decode_cap() {
        // 1. Vertical Left bar, Floating Top bar, and Hidden bar margins.
        let mut ctx = make_ctx(
            Vec::new(),
            NotificationsConfig::default(),
            Look::fallback(true),
            false,
            8.0,
        );
        ctx.snapshot.config.bar.position = BarPosition::Left;
        let left_m = compute_toast_margins(&ctx);
        assert!(
            (left_m.left - 40.0).abs() < 0.5,
            "left bar 32 + gaps 8 = 40"
        );
        assert!((left_m.top - 8.0).abs() < 0.5);

        ctx.snapshot.config.bar.position = BarPosition::Top;
        ctx.prefs.floating_bar = true;
        ctx.floating_margins = (10.0, 12.0);
        let float_m = compute_toast_margins(&ctx);
        assert!(
            (float_m.top - 50.0).abs() < 0.5,
            "top bar 30 + float_y 12 + gaps 8 = 50"
        );

        ctx.bar_hidden = true;
        let hidden_m = compute_toast_margins(&ctx);
        assert!((hidden_m.top - 8.0).abs() < 0.5);
        assert!((hidden_m.left - 8.0).abs() < 0.5);

        // 2. ServiceNotificationCallbacks + on_hide lifecycle cleanup.
        let state_dir = TempDir::new().expect("notif state dir");
        let svc = runeshell_services::NotificationService::offline(
            NotificationsConfig::default(),
            state_dir.path(),
        );
        let outcome = svc.ingest(runeshell_services::IncomingNotification {
            app_name: "ChatApp".to_owned(),
            summary: "Ping".to_owned(),
            body: "Hello".to_owned(),
            actions: vec!["reply".to_owned(), "Reply".to_owned()],
            expire_timeout: 8000,
            ..Default::default()
        });
        assert!(outcome.shown_toast);

        let mut surface =
            NotificationToastSurface::with_service(svc.clone(), ShellDispatcher::noop());
        let mut svc_ctx = make_ctx(
            svc.snapshot().active_toasts,
            NotificationsConfig::default(),
            Look::fallback(true),
            false,
            8.0,
        );
        surface.set_keyboard_mode(true);
        assert!(svc.snapshot().timers_paused);

        // Pressing '1' invokes "reply" and dismisses the non-resident toast in NotificationService.
        assert!(surface.handle_key(&svc_ctx, &key_event(Key::Text("1".to_owned()))));
        assert!(svc.snapshot().active_toasts.is_empty());

        // Calling on_hide resets keyboard mode, resumes timers, and clears the image pool.
        surface.on_hide();
        assert!(!surface.is_keyboard_mode());
        assert!(!svc.snapshot().timers_paused);
        assert!(surface.image_pool().is_empty());

        // 3. Local SVG file decode enforces <= 192px physical pixel cap even for huge requests.
        let cache = Arc::new(rune::ImageCache::new(Arc::new(|| {})));
        let pool = NotificationImagePool::new();
        let svg_path = state_dir.path().join("huge.svg");
        fs::write(
            &svg_path,
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="512" height="512"><rect width="512" height="512" fill="#89b4fa"/></svg>"##,
        )
        .expect("write huge svg");

        let _ = pool.request_file(&cache, &svg_path, 500.0, 2.0);
        let mut ready_img = None;
        for _ in 0..100 {
            if let (_, NotificationImageStatus::Ready(img)) =
                pool.request_file(&cache, &svg_path, 500.0, 2.0)
            {
                ready_img = Some(img);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let img = ready_img.expect("background SVG decode should complete");
        let dims = img.wait().expect("decoded SVG dims");
        assert!(
            dims[0] <= super::MAX_NOTIFICATION_DECODE_PX
                && dims[1] <= super::MAX_NOTIFICATION_DECODE_PX,
            "decoded notification image must be capped <= 192px, got {dims:?}"
        );

        // Refresh context to confirm should_be_visible becomes false once service queue empties.
        svc_ctx.snapshot.notifications = svc.snapshot();
        assert!(!surface.should_be_visible(&svc_ctx));
    }

    #[test]
    fn dismissing_hovered_toast_while_others_remain_resumes_timers_immediately() {
        let pauses = Arc::new(Mutex::new(Vec::<bool>::new()));
        let pause_sink = Arc::clone(&pauses);
        let hooks = NotificationToastHooks::new()
            .on_hover_pause(move |p| pause_sink.lock().expect("lock").push(p));

        let surface =
            NotificationToastSurface::new(Arc::new(hooks)).with_now_ms_override(BASE_NOW_MS);
        let ctx = make_ctx(
            vec![
                make_toast(1, "AppA", "First", "Hover target"),
                make_toast(2, "AppB", "Second", "Still active"),
            ],
            NotificationsConfig::default(),
            Look::fallback(true),
            false,
            8.0,
        );
        let mut rt = mount_runtime(surface, ctx);

        // Hover card 1 -> pauses timers (`true`).
        let card1 = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("notif-card-1"))
            .expect("card 1")
            .rect;
        rt.pointer_move(card1[0] + card1[2] * 0.5, card1[1] + card1[3] * 0.5);
        rt.frame(1.0 / 60.0);
        assert_eq!(*pauses.lock().expect("lock"), vec![true]);

        // Dismiss card 1 out-of-band (e.g. D-Bus CloseNotification) while card 2 stays active.
        // Move pointer off card area first or keep it anywhere: compose_overlay_el prunes stale
        // hovered ID 1 against visible_ids and must immediately resume timers (`false`).
        rt.pointer_move(10.0, 10.0);
        rt.update(|host, _| {
            host.ctx
                .snapshot
                .notifications
                .active_toasts
                .retain(|t| t.id() != 1);
        });
        rt.frame(2.0 / 60.0);
        assert_eq!(
            *pauses.lock().expect("lock"),
            vec![true, false],
            "dismissing hovered toast while another remains active must emit on_hover_pause(false)"
        );

        // Also test when pointer does NOT move at all while hovered card 2 is replaced out-of-band.
        let card2 = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("notif-card-2"))
            .expect("card 2")
            .rect;
        rt.pointer_move(card2[0] + card2[2] * 0.5, card2[1] + card2[3] * 0.5);
        rt.frame(3.0 / 60.0);
        assert_eq!(*pauses.lock().expect("lock"), vec![true, false, true]);

        // Replace card 2 with card 3 without moving the pointer -> hover on card 2 is pruned
        // immediately during compose_overlay_el so timers unpause cleanly!
        rt.update(|host, _| {
            host.ctx.snapshot.notifications.active_toasts =
                vec![make_toast(3, "AppC", "Third", "Replacement")];
        });
        rt.frame(4.0 / 60.0);
        assert_eq!(
            *pauses.lock().expect("lock"),
            vec![true, false, true, false],
            "replacing hovered toast while another remains live must reconcile hover pause immediately"
        );
    }

    #[test]
    fn unsafe_markup_links_are_not_clickable_and_never_forwarded_to_on_open_url() {
        let mut toast = make_toast(88, "Chat", "Link Safety", "");
        toast.record.body_spans = vec![
            MarkupSpan {
                text: "JS ".to_owned(),
                link: Some("javascript:alert(1)".to_owned()),
                ..MarkupSpan::default()
            },
            MarkupSpan {
                text: "FILE ".to_owned(),
                link: Some("file:///etc/passwd".to_owned()),
                ..MarkupSpan::default()
            },
            MarkupSpan {
                text: "DATA ".to_owned(),
                link: Some("data:text/html,<script>alert(1)</script>".to_owned()),
                ..MarkupSpan::default()
            },
            MarkupSpan {
                text: "SAFE".to_owned(),
                link: Some("https://example.com/safe".to_owned()),
                ..MarkupSpan::default()
            },
        ];

        let opened = Arc::new(Mutex::new(Vec::<String>::new()));
        let sink = Arc::clone(&opened);
        let hooks = NotificationToastHooks::new()
            .on_open_url(move |u| sink.lock().expect("lock").push(u.to_owned()));

        let surface =
            NotificationToastSurface::new(Arc::new(hooks)).with_now_ms_override(BASE_NOW_MS);
        let ctx = make_ctx(
            vec![toast],
            NotificationsConfig::default(),
            Look::fallback(true),
            false,
            8.0,
        );
        let mut rt = mount_runtime(surface, ctx);

        // Unsafe schemes must NOT be registered as Rune clickable Link ranges at all.
        assert!(rt.find("javascript:alert(1)").is_none());
        assert!(rt.find("file:///etc/passwd").is_none());
        assert!(
            rt.find("data:text/html,<script>alert(1)</script>")
                .is_none()
        );

        // Safe HTTPS link IS clickable and forwarded cleanly.
        let (sx, sy) = rt
            .find("https://example.com/safe")
            .expect("validated https link must be clickable");
        rt.pointer_move(sx, sy);
        rt.pointer_down(sx, sy);
        rt.pointer_up(sx, sy);
        rt.frame(0.0);
        assert_eq!(
            *opened.lock().expect("lock"),
            vec!["https://example.com/safe".to_owned()]
        );
    }

    #[test]
    fn long_action_labels_truncate_within_card_width_while_short_labels_size_intrinsically() {
        let mut toast = make_toast(91, "App", "Long Action", "Body");
        toast.record.actions = vec![
            NotificationAction {
                key: "long".to_owned(),
                label: "Very Long Freedesktop Action Label That Would Otherwise Overflow A 344pt Toast Card Width Easily".to_owned(),
                icon_name: None,
                omarchy_argv: None,
            },
            NotificationAction {
                key: "ok".to_owned(),
                label: "OK".to_owned(),
                icon_name: None,
                omarchy_argv: None,
            },
        ];

        let ctx = make_ctx(
            vec![toast],
            NotificationsConfig {
                width: 344,
                ..NotificationsConfig::default()
            },
            Look::fallback(true),
            false,
            8.0,
        );
        let rt = mount_runtime(
            NotificationToastSurface::noop().with_now_ms_override(BASE_NOW_MS),
            ctx,
        );
        let elems = rt.elements();
        let card = elems
            .iter()
            .find(|e| e.key.as_deref() == Some("notif-card-91"))
            .expect("card");
        let long_pill = elems
            .iter()
            .find(|e| e.key.as_deref() == Some("notif-action-91-long"))
            .expect("long action pill");
        let short_pill = elems
            .iter()
            .find(|e| e.key.as_deref() == Some("notif-action-91-ok"))
            .expect("short action pill");

        assert!(
            long_pill.rect[2] <= card.rect[2] - 20.0,
            "long action pill must stay bounded inside card inner width (pill_w={}, card_w={})",
            long_pill.rect[2],
            card.rect[2]
        );
        assert!(
            short_pill.rect[2] < 100.0,
            "short action pill should still size intrinsically (got {})",
            short_pill.rect[2]
        );
    }

    #[test]
    fn expanded_per_app_deck_caps_inline_cards_and_folds_excess_into_overflow_count() {
        let toasts: Vec<ActiveToast> = (1..=12)
            .map(|i| make_toast(i, "Discord", &format!("Message {i}"), "Body"))
            .collect();

        // Collapsed: 1 head card, 0 overflow (all 12 belong to the visible Discord deck).
        let collapsed = plan_toast_display(&toasts, true, 4, &Default::default());
        assert_eq!(collapsed.entries.len(), 1);
        assert_eq!(collapsed.entries[0].deck_count, 12);
        assert_eq!(collapsed.overflow_count, 0);

        // Expanded: capped at MAX_EXPANDED_DECK_VISIBLE (5) inline cards (1 head + 4 children),
        // with the remaining 7 hidden members folded into overflow_count!
        let mut expanded_set = std::collections::HashSet::new();
        expanded_set.insert("discord".to_owned());
        let expanded = plan_toast_display(&toasts, true, 4, &expanded_set);
        assert_eq!(expanded.entries.len(), super::MAX_EXPANDED_DECK_VISIBLE);
        assert!(!expanded.entries[0].is_deck_child);
        assert!(expanded.entries[1..].iter().all(|e| e.is_deck_child));
        assert_eq!(
            expanded.overflow_count,
            12 - super::MAX_EXPANDED_DECK_VISIBLE
        );
    }

    #[test]
    fn image_pool_uses_cache_waker_fallback_and_skips_pruned_in_flight_jobs() {
        let dir = TempDir::new().expect("tempdir");
        let wakes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let wakes_sink = Arc::clone(&wakes);
        let cache = crate::luau_renderer::create_image_cache(move || {
            wakes_sink.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        });
        let pool = NotificationImagePool::new();

        // 1. Missing/pruned job cancelled by retain_keys must not be inserted into the pool.
        let pruned_svg = dir.path().join("pruned.svg");
        fs::write(
            &pruned_svg,
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24"><rect width="24" height="24" fill="#e67e80"/></svg>"##,
        )
        .expect("write pruned svg");
        let (key_opt, _) = pool.request_file(&cache, &pruned_svg, 24.0, 1.0);
        assert!(key_opt.is_some());
        // Immediately prune all keys -> removes from in_flight & entries.
        pool.retain_keys(&std::collections::HashSet::new());
        std::thread::sleep(std::time::Duration::from_millis(30));
        assert!(
            pool.is_empty(),
            "pruned in-flight job must not be re-inserted into pool"
        );

        // 2. Pool without explicit `.with_waker(...)` inherits `create_image_cache`'s waker.
        let live_svg = dir.path().join("live.svg");
        fs::write(
            &live_svg,
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24"><circle cx="12" cy="12" r="10" fill="#a7c080"/></svg>"##,
        )
        .expect("write live svg");
        let wakes_before = wakes.load(std::sync::atomic::Ordering::SeqCst);
        let _ = pool.request_file(&cache, &live_svg, 24.0, 1.0);
        let mut decoded = false;
        for _ in 0..100 {
            if let (_, NotificationImageStatus::Ready(img)) =
                pool.request_file(&cache, &live_svg, 24.0, 1.0)
            {
                let _ = img.wait();
                decoded = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(decoded, "live SVG should decode");
        assert!(
            wakes.load(std::sync::atomic::Ordering::SeqCst) > wakes_before,
            "NotificationImagePool must invoke registered ImageCache redraw waker fallback"
        );
    }

    #[test]
    fn service_callbacks_focus_window_on_invoke_and_escape_exits_keyboard_mode() {
        let dir = tempfile::tempdir().expect("tempdir");
        let svc = runeshell_services::NotificationService::offline(
            NotificationsConfig::default(),
            dir.path(),
        );
        let dispatched = Arc::new(Mutex::new(Vec::<ShellAction>::new()));
        let dispatched_sink = Arc::clone(&dispatched);
        let dispatcher = ShellDispatcher::new(move |action| {
            dispatched_sink.lock().expect("lock actions").push(action);
        });

        let n = svc.ingest(runeshell_services::IncomingNotification {
            app_name: "Firefox".to_owned(),
            desktop_entry: Some("firefox".to_owned()),
            sender_pid: Some(4242),
            summary: "Download Complete".to_owned(),
            body: "archive.tar.gz".to_owned(),
            ..runeshell_services::IncomingNotification::default()
        });

        let surface = NotificationToastSurface::with_service(svc.clone(), dispatcher.clone());
        let snap = svc.snapshot();
        let look = ShellTheme::load_from_dir(
            &ThemeSource::Bundled {
                id: "tokyo-night".to_owned(),
            },
            Path::new("/nonexistent-omarchy-theme-dir"),
        )
        .look;
        let mut ctx = make_ctx(snap.active_toasts, snap.config, look, false, 10.0);

        // Calling on_invoke without omarchy-exec-argv dispatches FocusNotificationWindow.
        surface.callbacks.on_invoke(n.id);
        {
            let actions = dispatched.lock().expect("lock actions");
            assert!(actions.iter().any(|a| matches!(
                a,
                ShellAction::FocusNotificationWindow {
                    sender_pid: Some(4242),
                    desktop_entry: Some(entry),
                    app_name,
                } if entry == "firefox" && app_name == "Firefox"
            )));
        }

        // IPC "expand" toggles expand_all cleanly.
        assert_eq!(
            surface
                .on_ipc("expand", &[], &dispatcher)
                .expect("expand on"),
            "expanded"
        );
        assert_eq!(
            surface
                .on_ipc("expand", &[], &dispatcher)
                .expect("expand off"),
            "collapsed"
        );

        // Re-seed a toast, activate keyboard mode, press Escape -> dispatches
        // SetNotificationKeyboardMode(false) so ShellHost releases exclusive Wayland keys.
        let _ = svc.send_test();
        ctx.snapshot.notifications = svc.snapshot();
        surface.set_keyboard_mode(true);
        assert!(surface.is_keyboard_mode());
        let esc = key_event(Key::Escape);
        assert!(surface.handle_key_with_dispatcher(&ctx, &esc, &dispatcher));
        assert!(!surface.is_keyboard_mode());
        let actions = dispatched.lock().expect("lock actions");
        assert!(
            actions
                .iter()
                .any(|a| matches!(a, ShellAction::SetNotificationKeyboardMode(false)))
        );
    }

    #[test]
    fn keyboard_invoke_pointer_invoke_and_mute_dispatch_expected_actions() {
        let dir = tempfile::tempdir().expect("tempdir");
        let svc = runeshell_services::NotificationService::offline(
            NotificationsConfig::default(),
            dir.path(),
        );
        let dispatched = Arc::new(Mutex::new(Vec::<ShellAction>::new()));
        let dispatched_sink = Arc::clone(&dispatched);
        let dispatcher = ShellDispatcher::new(move |action| {
            dispatched_sink.lock().expect("lock actions").push(action);
        });

        let look = ShellTheme::load_from_dir(
            &ThemeSource::Bundled {
                id: "tokyo-night".to_owned(),
            },
            Path::new("/nonexistent-omarchy-theme-dir"),
        )
        .look;

        // 1. Key::Enter auto-releases keyboard mode and dispatches SetNotificationKeyboardMode(false).
        let n1 = svc.ingest(runeshell_services::IncomingNotification {
            app_name: "Slack".to_owned(),
            summary: "Direct message".to_owned(),
            body: "Ping".to_owned(),
            actions: vec!["reply".to_owned(), "Reply".to_owned()],
            resident: true,
            ..runeshell_services::IncomingNotification::default()
        });
        let surface = NotificationToastSurface::with_service(svc.clone(), dispatcher.clone());
        let snap = svc.snapshot();
        let ctx = make_ctx(snap.active_toasts, snap.config, look.clone(), false, 10.0);

        surface.set_keyboard_mode(true);
        assert!(surface.is_keyboard_mode());
        dispatched.lock().expect("lock").clear();
        assert!(surface.handle_key_with_dispatcher(&ctx, &key_event(Key::Enter), &dispatcher));
        assert!(!surface.is_keyboard_mode());
        assert!(
            dispatched
                .lock()
                .expect("lock")
                .iter()
                .any(|a| matches!(a, ShellAction::SetNotificationKeyboardMode(false)))
        );

        // 2. Invalid digit '9' keeps keyboard mode active; valid digit '1' invokes action and exits.
        surface.set_keyboard_mode(true);
        dispatched.lock().expect("lock").clear();
        assert!(surface.handle_key_with_dispatcher(
            &ctx,
            &key_event(Key::Text("9".to_owned())),
            &dispatcher
        ));
        assert!(surface.is_keyboard_mode());
        assert!(dispatched.lock().expect("lock").is_empty());

        assert!(surface.handle_key_with_dispatcher(
            &ctx,
            &key_event(Key::Text("1".to_owned())),
            &dispatcher
        ));
        assert!(!surface.is_keyboard_mode());
        assert!(
            dispatched
                .lock()
                .expect("lock")
                .iter()
                .any(|a| matches!(a, ShellAction::SetNotificationKeyboardMode(false)))
        );

        // 3. Direct pointer invoke / action invoke via ServiceNotificationCallbacks also dispatches
        //    SetNotificationKeyboardMode(false).
        dispatched.lock().expect("lock").clear();
        surface.callbacks.on_invoke(n1.id);
        assert!(
            dispatched
                .lock()
                .expect("lock")
                .iter()
                .any(|a| matches!(a, ShellAction::SetNotificationKeyboardMode(false)))
        );
        dispatched.lock().expect("lock").clear();
        surface.callbacks.on_invoke_action(n1.id, "reply");
        assert!(
            dispatched
                .lock()
                .expect("lock")
                .iter()
                .any(|a| matches!(a, ShellAction::SetNotificationKeyboardMode(false)))
        );

        // 4. Toast-card mute mutates NotificationService and dispatches SetNotificationAppMuted
        //    for shell.json persistence.
        dispatched.lock().expect("lock").clear();
        surface.callbacks.on_mute_app("Slack");
        assert_eq!(svc.snapshot().muted_apps, vec!["slack".to_owned()]);
        assert!(dispatched.lock().expect("lock").iter().any(|a| matches!(
            a,
            ShellAction::SetNotificationAppMuted { app_name, muted: true } if app_name == "Slack"
        )));
    }
}
