//! Native Wayland Layer 0 (`zwlr_layer_shell_v1::Layer::Background`) still wallpaper surface
//! manager (`omarchy-background`) and pure `PreserveAspectCrop` software rasterizer.
//!
//! Renders static wallpapers directly into double-buffered `memfd` `wl_shm` buffers on a dedicated
//! Wayland client thread (`runeshell-bg-layer`), releasing decoded source images immediately after
//! blitting so idle heap memory returns to zero. Supports multi-monitor hotplug, HiDPI output
//! scales, solid theme-color fallback, smooth crossfades, and instant suspension when
//! `owed.service` takes over animated/video backgrounds.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::Cursor;
use std::os::fd::AsFd;
#[cfg(unix)]
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use calloop::EventLoop;
use calloop::channel::{self, Sender};
use calloop_wayland_source::WaylandSource;
use image::imageops::FilterType;
use image::{DynamicImage, GenericImageView, ImageDecoder, ImageReader, Limits};
use runeshell_services::background::is_video_path;
use wayland_client::protocol::wl_buffer::{self, WlBuffer};
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_output::{self, WlOutput};
use wayland_client::protocol::wl_region::WlRegion;
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_shm::{self, WlShm};
use wayland_client::protocol::wl_shm_pool::WlShmPool;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum, delegate_noop};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::{
    Layer, ZwlrLayerShellV1,
};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::{
    self, Anchor, KeyboardInteractivity, ZwlrLayerSurfaceV1,
};

/// Computes logical `(width, height)` from a `wl_output` physical mode, integer scale factor, and
/// whether the output's transform rotates it by 90° or 270°.
#[must_use]
pub fn compute_output_logical_size(
    mode_width: i32,
    mode_height: i32,
    scale: i32,
    rotated_90_or_270: bool,
) -> (f32, f32) {
    let eff_scale = scale.max(1) as f32;
    let phys_w = mode_width.max(0) as f32;
    let phys_h = mode_height.max(0) as f32;
    if rotated_90_or_270 {
        (phys_h / eff_scale, phys_w / eff_scale)
    } else {
        (phys_w / eff_scale, phys_h / eff_scale)
    }
}

/// Returns `true` for 90° / 270° Wayland output transforms that swap width and height.
#[must_use]
pub const fn is_rotated_90_or_270(transform: wl_output::Transform) -> bool {
    matches!(
        transform,
        wl_output::Transform::_90
            | wl_output::Transform::_270
            | wl_output::Transform::Flipped90
            | wl_output::Transform::Flipped270
    )
}

/// Exact Wayland layer-shell namespace expected by Omarchy / Hyprland rules for Layer 0 stills.
pub const BACKGROUND_LAYER_NAMESPACE: &str = "omarchy-background";

/// Maximum source image width or height accepted by [`decode_image_bounded`] to guard against
/// decompression bombs while accommodating stock ultrawide wallpapers (up to ~10456x3455).
pub const MAX_DECODE_DIMENSION: u32 = 16_384;

/// Maximum intermediate allocation (512 MiB) allowed while decoding a single wallpaper.
pub const MAX_DECODE_ALLOC_BYTES: u64 = 512 * 1024 * 1024;

/// Maximum rasterized target dimension in physical pixels per axis.
pub const MAX_TARGET_DIMENSION: u32 = 16_384;

/// Default solid fallback background color (`#1a1b26`) used before a theme color is applied.
pub const DEFAULT_FALLBACK_RGB: [u8; 3] = [0x1a, 0x1b, 0x26];

/// Duration of smooth crossfade transitions between still wallpapers.
const CROSSFADE_DURATION: Duration = Duration::from_millis(320);

/// Frame pacing interval (~60fps) used only while a crossfade transition is active.
const CROSSFADE_TICK: Duration = Duration::from_millis(16);

fn decode_limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_DECODE_DIMENSION);
    limits.max_image_height = Some(MAX_DECODE_DIMENSION);
    limits.max_alloc = Some(MAX_DECODE_ALLOC_BYTES);
    limits
}

/// Decodes an image file from `path` with strict [`image::Limits`] decompression-bomb guards and
/// EXIF orientation applied.
///
/// # Errors
/// Returns an error if the file cannot be read, exceeds dimension/allocation limits, or is corrupt.
pub fn decode_image_bounded(path: &Path) -> anyhow::Result<DynamicImage> {
    let mut reader = ImageReader::open(path)?.with_guessed_format()?;
    reader.limits(decode_limits());
    let mut decoder = reader.into_decoder()?;
    let orientation = decoder.orientation().ok();
    let mut img = DynamicImage::from_decoder(decoder)?;
    if let Some(orientation) = orientation {
        img.apply_orientation(orientation);
    }
    Ok(img)
}

/// Decodes an in-memory encoded image slice with strict [`image::Limits`] decompression-bomb
/// guards and EXIF orientation applied.
///
/// # Errors
/// Returns an error if the bytes are unsupported, corrupt, or exceed decode limits.
pub fn decode_image_bytes_bounded(bytes: &[u8]) -> anyhow::Result<DynamicImage> {
    let mut reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    reader.limits(decode_limits());
    let mut decoder = reader.into_decoder()?;
    let orientation = decoder.orientation().ok();
    let mut img = DynamicImage::from_decoder(decoder)?;
    if let Some(orientation) = orientation {
        img.apply_orientation(orientation);
    }
    Ok(img)
}

/// Computes the exact center-cropped source rectangle `(x, y, width, height)` implementing
/// `PreserveAspectCrop` (CSS `object-fit: cover`) for mapping `(src_w, src_h)` onto
/// `(target_w, target_h)`.
///
/// Returns `(0, 0, 0, 0)` when any input dimension is zero.
#[must_use]
pub fn compute_cover_crop_rect(
    src_w: u32,
    src_h: u32,
    target_w: u32,
    target_h: u32,
) -> (u32, u32, u32, u32) {
    if src_w == 0 || src_h == 0 || target_w == 0 || target_h == 0 {
        return (0, 0, 0, 0);
    }

    let lhs = u64::from(src_w) * u64::from(target_h);
    let rhs = u64::from(target_w) * u64::from(src_h);

    if lhs > rhs {
        // Source is wider than target aspect ratio: crop horizontally around center.
        let crop_w_u64 = (u64::from(src_h) * u64::from(target_w) + u64::from(target_h) / 2)
            / u64::from(target_h);
        let crop_w = crop_w_u64.clamp(1, u64::from(src_w)) as u32;
        let crop_x = (src_w - crop_w) / 2;
        (crop_x, 0, crop_w, src_h)
    } else if lhs < rhs {
        // Source is taller than target aspect ratio: crop vertically around center.
        let crop_h_u64 = (u64::from(src_w) * u64::from(target_h) + u64::from(target_w) / 2)
            / u64::from(target_w);
        let crop_h = crop_h_u64.clamp(1, u64::from(src_h)) as u32;
        let crop_y = (src_h - crop_h) / 2;
        (0, crop_y, src_w, crop_h)
    } else {
        (0, 0, src_w, src_h)
    }
}

fn checked_pixel_byte_len(w: u32, h: u32) -> Option<usize> {
    if w == 0 || h == 0 || w > MAX_TARGET_DIMENSION || h > MAX_TARGET_DIMENSION {
        return None;
    }
    let pixels = u64::from(w).checked_mul(u64::from(h))?;
    let bytes = pixels.checked_mul(4)?;
    usize::try_from(bytes).ok()
}

/// Rasterizes a solid opaque theme-color fill into Wayland little-endian `Xrgb8888`/`Argb8888`
/// (`[B, G, R, 0xFF]`) pixel bytes.
///
/// Returns an empty vector if `w == 0`, `h == 0`, or dimensions exceed [`MAX_TARGET_DIMENSION`].
#[must_use]
pub fn render_solid_xrgb8888(rgb: [u8; 3], w: u32, h: u32) -> Vec<u8> {
    let Some(byte_len) = checked_pixel_byte_len(w, h) else {
        return Vec::new();
    };
    let pixel = [rgb[2], rgb[1], rgb[0], 0xFF];
    let mut out = vec![0u8; byte_len];
    for chunk in out.as_chunks_mut::<4>().0 {
        *chunk = pixel;
    }
    out
}

/// Rasterizes `img` into Wayland little-endian `Xrgb8888` / `Argb8888` (`[B, G, R, 0xFF]`) pixels
/// sized `(target_w, target_h)` using exact center-cropped `PreserveAspectCrop`.
///
/// Guards against zero-sized or oversized target dimensions (returning an empty `Vec`) and
/// zero-sized source images (returning opaque black).
#[must_use]
pub fn render_cover_argb8888(img: &DynamicImage, target_w: u32, target_h: u32) -> Vec<u8> {
    let Some(byte_len) = checked_pixel_byte_len(target_w, target_h) else {
        return Vec::new();
    };
    let (src_w, src_h) = img.dimensions();
    if src_w == 0 || src_h == 0 {
        return render_solid_xrgb8888([0, 0, 0], target_w, target_h);
    }

    let (crop_x, crop_y, crop_w, crop_h) =
        compute_cover_crop_rect(src_w, src_h, target_w, target_h);
    let mut out = Vec::with_capacity(byte_len);

    if let DynamicImage::ImageRgb8(rgb) = img {
        if crop_w == target_w && crop_h == target_h {
            let stride = usize::try_from(src_w).unwrap_or(0) * 3;
            let raw = rgb.as_raw();
            for row in crop_y..(crop_y + crop_h) {
                let row_start = usize::try_from(row).unwrap_or(0) * stride
                    + usize::try_from(crop_x).unwrap_or(0) * 3;
                let row_end = row_start + usize::try_from(crop_w).unwrap_or(0) * 3;
                if let Some(slice) = raw.get(row_start..row_end) {
                    for px in slice.as_chunks::<3>().0 {
                        out.extend_from_slice(&[px[2], px[1], px[0], 0xFF]);
                    }
                }
            }
            return out;
        }
        let view = rgb.view(crop_x, crop_y, crop_w, crop_h);
        let resized = image::imageops::resize(&*view, target_w, target_h, FilterType::Triangle);
        for px in resized.as_raw().as_chunks::<3>().0 {
            out.extend_from_slice(&[px[2], px[1], px[0], 0xFF]);
        }
        return out;
    }

    let rgba = img.to_rgba8();
    if crop_w == target_w && crop_h == target_h {
        let stride = usize::try_from(src_w).unwrap_or(0) * 4;
        let raw = rgba.as_raw();
        for row in crop_y..(crop_y + crop_h) {
            let row_start = usize::try_from(row).unwrap_or(0) * stride
                + usize::try_from(crop_x).unwrap_or(0) * 4;
            let row_end = row_start + usize::try_from(crop_w).unwrap_or(0) * 4;
            if let Some(slice) = raw.get(row_start..row_end) {
                for px in slice.as_chunks::<4>().0 {
                    out.extend_from_slice(&rgba_to_opaque_bgra(px));
                }
            }
        }
        return out;
    }

    let view = rgba.view(crop_x, crop_y, crop_w, crop_h);
    let resized = image::imageops::resize(&*view, target_w, target_h, FilterType::Triangle);
    for px in resized.as_raw().as_chunks::<4>().0 {
        out.extend_from_slice(&rgba_to_opaque_bgra(px));
    }
    out
}

#[inline]
fn rgba_to_opaque_bgra(px: &[u8; 4]) -> [u8; 4] {
    let a = u32::from(px[3]);
    if a == 255 {
        [px[2], px[1], px[0], 0xFF]
    } else if a == 0 {
        [0, 0, 0, 0xFF]
    } else {
        let b = ((u32::from(px[2]) * a + 127) / 255) as u8;
        let g = ((u32::from(px[1]) * a + 127) / 255) as u8;
        let r = ((u32::from(px[0]) * a + 127) / 255) as u8;
        [b, g, r, 0xFF]
    }
}

/// Decodes `path` (if provided and not a video file) and rasterizes it with
/// [`render_cover_argb8888`], falling back gracefully to [`render_solid_xrgb8888`] when no path is
/// set, the path is a video, or decoding fails.
#[must_use]
pub fn render_path_or_fallback_xrgb8888(
    path: Option<&Path>,
    fallback_rgb: [u8; 3],
    target_w: u32,
    target_h: u32,
) -> Vec<u8> {
    if let Some(img_path) = path
        && !is_video_path(img_path)
    {
        match decode_image_bounded(img_path) {
            Ok(img) => return render_cover_argb8888(&img, target_w, target_h),
            Err(err) => {
                tracing::warn!(
                    path = %img_path.display(),
                    error = %err,
                    "failed to decode wallpaper image; using solid fallback color"
                );
            }
        }
    }
    render_solid_xrgb8888(fallback_rgb, target_w, target_h)
}

/// Linearly interpolates two little-endian `Xrgb8888`/`Argb8888` pixel buffers into `out`.
///
/// - `alpha <= 0.0` copies `from` verbatim.
/// - `alpha >= 1.0` (or `NaN`) copies `to` verbatim.
/// - Intermediate values blend each color channel using fixed-point rounding and keep alpha `0xFF`.
pub fn blend_xrgb8888(from: &[u8], to: &[u8], alpha: f32, out: &mut [u8]) {
    let usable = from.len().min(to.len()).min(out.len());
    let len = usable - (usable % 4);
    if len == 0 {
        return;
    }

    let clamped = if alpha.is_nan() {
        1.0
    } else {
        alpha.clamp(0.0, 1.0)
    };

    if clamped <= 0.0 {
        out[..len].copy_from_slice(&from[..len]);
        return;
    }
    if clamped >= 1.0 {
        out[..len].copy_from_slice(&to[..len]);
        return;
    }

    let weight = (clamped * 256.0).round() as u32;
    let inv = 256 - weight;
    for ((f, t), o) in from[..len]
        .as_chunks::<4>()
        .0
        .iter()
        .zip(to[..len].as_chunks::<4>().0.iter())
        .zip(out[..len].as_chunks_mut::<4>().0.iter_mut())
    {
        o[0] = ((u32::from(f[0]) * inv + u32::from(t[0]) * weight + 128) >> 8) as u8;
        o[1] = ((u32::from(f[1]) * inv + u32::from(t[1]) * weight + 128) >> 8) as u8;
        o[2] = ((u32::from(f[2]) * inv + u32::from(t[2]) * weight + 128) >> 8) as u8;
        o[3] = 0xFF;
    }
}

/// Control messages sent to the dedicated `runeshell-bg-layer` Wayland thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BackgroundCommand {
    /// Display a new still wallpaper path (or solid fallback when `None`).
    SetImage {
        path: Option<PathBuf>,
        instant: bool,
    },
    /// Update the solid theme fallback color used when no wallpaper is available or decode fails.
    SetFallbackColor([u8; 3]),
    /// Suspend (`true`) or resume (`false`) Layer 0 buffer commits to coordinate with `owed.service`.
    SetSuspended(bool),
    /// Disable (`true`) or enable (`false`) smooth crossfade transitions (`reduce_motion`).
    SetReduceMotion(bool),
    /// Destroy all Wayland surfaces/buffers and exit the background thread.
    Shutdown,
}

/// Handle owning the dedicated `runeshell-bg-layer` Wayland thread managing Layer 0
/// (`omarchy-background`) surfaces across all outputs.
///
/// Automatically sends [`BackgroundCommand::Shutdown`] and joins the thread on [`Drop`].
pub struct BackgroundLayerManager {
    tx: Option<Sender<BackgroundCommand>>,
    suspended: Arc<AtomicBool>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl std::fmt::Debug for BackgroundLayerManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BackgroundLayerManager")
            .field("active", &self.is_active())
            .field("suspended", &self.is_suspended())
            .finish_non_exhaustive()
    }
}

impl BackgroundLayerManager {
    /// Creates an inert manager without connecting to Wayland (ideal for headless tests).
    #[must_use]
    pub fn noop() -> Self {
        Self {
            tx: None,
            suspended: Arc::new(AtomicBool::new(false)),
            thread: Mutex::new(None),
        }
    }

    /// Connects to the active Wayland display and starts the `runeshell-bg-layer` thread using
    /// [`DEFAULT_FALLBACK_RGB`].
    ///
    /// Gracefully returns a no-op manager when no Wayland compositor is reachable.
    #[must_use]
    pub fn start() -> Self {
        Self::start_with_fallback(DEFAULT_FALLBACK_RGB)
    }

    /// Connects to the active Wayland display and starts the `runeshell-bg-layer` thread with an
    /// explicit solid fallback RGB color.
    #[must_use]
    pub fn start_with_fallback(fallback_rgb: [u8; 3]) -> Self {
        let suspended = Arc::new(AtomicBool::new(false));
        let Ok(conn) = Connection::connect_to_env() else {
            tracing::debug!("background layer disabled: no Wayland display");
            return Self {
                tx: None,
                suspended,
                thread: Mutex::new(None),
            };
        };

        let (tx, rx) = channel::channel::<BackgroundCommand>();
        let spawned = thread::Builder::new()
            .name("runeshell-bg-layer".to_owned())
            .spawn(move || {
                if let Err(err) = run_background_loop(conn, rx, fallback_rgb) {
                    tracing::warn!(error = %err, "background layer Wayland loop stopped");
                }
            });

        match spawned {
            Ok(handle) => Self {
                tx: Some(tx),
                suspended,
                thread: Mutex::new(Some(handle)),
            },
            Err(err) => {
                tracing::warn!(error = %err, "failed to spawn background layer thread");
                Self {
                    tx: None,
                    suspended,
                    thread: Mutex::new(None),
                }
            }
        }
    }

    /// Returns `true` if the Wayland background thread was spawned and has not been shut down.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.thread
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some()
    }

    /// Returns `true` if Layer 0 commits are currently suspended.
    #[must_use]
    pub fn is_suspended(&self) -> bool {
        self.suspended.load(Ordering::Acquire)
    }

    /// Sends a command to display `path` (or fallback solid color when `None`), either smoothly
    /// crossfading (`instant == false`) or cutting immediately (`instant == true`).
    pub fn set_image(&self, path: Option<PathBuf>, instant: bool) {
        self.send(BackgroundCommand::SetImage { path, instant });
    }

    /// Updates the solid theme fallback color used when no still wallpaper is loaded.
    pub fn set_fallback_color(&self, rgb: [u8; 3]) {
        self.send(BackgroundCommand::SetFallbackColor(rgb));
    }

    /// Suspends (`true`) or resumes (`false`) Layer 0 commits.
    pub fn set_suspended(&self, suspended: bool) {
        self.suspended.store(suspended, Ordering::Release);
        self.send(BackgroundCommand::SetSuspended(suspended));
    }

    /// Enables or disables reduced motion (forces instant cuts instead of crossfades).
    pub fn set_reduce_motion(&self, reduce_motion: bool) {
        self.send(BackgroundCommand::SetReduceMotion(reduce_motion));
    }

    /// Sends a raw [`BackgroundCommand`] to the background thread if active.
    pub fn send(&self, cmd: BackgroundCommand) {
        if let BackgroundCommand::SetSuspended(suspended) = cmd {
            self.suspended.store(suspended, Ordering::Release);
        }
        if let Some(tx) = &self.tx {
            let _ = tx.send(cmd);
        }
    }

    /// Requests clean shutdown of the background Wayland thread and joins it. Idempotent.
    pub fn shutdown(&self) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(BackgroundCommand::Shutdown);
        }
        let handle = self
            .thread
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(handle) = handle
            && handle.thread().id() != thread::current().id()
        {
            let _ = handle.join();
        }
    }
}

impl Drop for BackgroundLayerManager {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct TrackedBgOutput {
    wl_output: WlOutput,
    mode_width: i32,
    mode_height: i32,
    scale: i32,
    transform: wl_output::Transform,
}

impl TrackedBgOutput {
    fn new(wl_output: WlOutput) -> Self {
        Self {
            wl_output,
            mode_width: 0,
            mode_height: 0,
            scale: 1,
            transform: wl_output::Transform::Normal,
        }
    }

    fn fallback_logical_size(&self) -> Option<(u32, u32)> {
        if self.mode_width <= 0 || self.mode_height <= 0 {
            return None;
        }
        let rotated = is_rotated_90_or_270(self.transform);
        let (lw, lh) =
            compute_output_logical_size(self.mode_width, self.mode_height, self.scale, rotated);
        let w = lw.round().max(0.0) as u32;
        let h = lh.round().max(0.0) as u32;
        (w > 0 && h > 0).then_some((w, h))
    }

    fn release(self) {
        if self.wl_output.version() >= 3 {
            self.wl_output.release();
        }
    }
}

#[cfg(target_os = "linux")]
fn create_shm_file(byte_len: u32) -> std::io::Result<File> {
    match rustix::fs::memfd_create("runeshell-bg", rustix::fs::MemfdFlags::CLOEXEC) {
        Ok(fd) => {
            let file = File::from(fd);
            file.set_len(u64::from(byte_len))?;
            Ok(file)
        }
        Err(_) => {
            let file = tempfile::tempfile()?;
            file.set_len(u64::from(byte_len))?;
            Ok(file)
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn create_shm_file(byte_len: u32) -> std::io::Result<File> {
    let file = tempfile::tempfile()?;
    file.set_len(u64::from(byte_len))?;
    Ok(file)
}

struct ShmBufferSlot {
    file: File,
    pool: WlShmPool,
    buffer: WlBuffer,
    width: u32,
    height: u32,
    busy: Arc<AtomicBool>,
}

impl ShmBufferSlot {
    fn create(
        shm: &WlShm,
        qh: &QueueHandle<BackgroundWaylandState>,
        output_global_name: u32,
        width: u32,
        height: u32,
    ) -> Option<Self> {
        let w = width.max(1);
        let h = height.max(1);
        let stride = w.checked_mul(4)?;
        let byte_len = stride.checked_mul(h)?;
        let size_i32 = i32::try_from(byte_len).ok()?;
        let w_i32 = i32::try_from(w).ok()?;
        let h_i32 = i32::try_from(h).ok()?;
        let stride_i32 = i32::try_from(stride).ok()?;

        let file = create_shm_file(byte_len).ok()?;
        let busy = Arc::new(AtomicBool::new(false));
        let pool = shm.create_pool(file.as_fd(), size_i32, qh, ());
        let buffer = pool.create_buffer(
            0,
            w_i32,
            h_i32,
            stride_i32,
            wl_shm::Format::Xrgb8888,
            qh,
            (output_global_name, Arc::clone(&busy)),
        );

        Some(Self {
            file,
            pool,
            buffer,
            width: w,
            height: h,
            busy,
        })
    }

    fn is_busy(&self) -> bool {
        self.busy.load(Ordering::Acquire)
    }

    fn byte_len(&self) -> Option<usize> {
        checked_pixel_byte_len(self.width, self.height)
    }

    #[cfg(unix)]
    fn write_pixels(&self, pixels: &[u8]) -> std::io::Result<()> {
        self.file.write_all_at(pixels, 0)
    }

    #[cfg(not(unix))]
    fn write_pixels(&self, pixels: &[u8]) -> std::io::Result<()> {
        use std::io::{Seek, SeekFrom, Write};
        let mut f = &self.file;
        f.seek(SeekFrom::Start(0))?;
        f.write_all(pixels)
    }

    #[cfg(unix)]
    fn read_pixels(&self, out: &mut [u8]) -> std::io::Result<()> {
        self.file.read_exact_at(out, 0)
    }

    #[cfg(not(unix))]
    fn read_pixels(&self, out: &mut [u8]) -> std::io::Result<()> {
        use std::io::{Read, Seek, SeekFrom};
        let mut f = &self.file;
        f.seek(SeekFrom::Start(0))?;
        f.read_exact(out)
    }

    fn destroy(self) {
        self.buffer.destroy();
        self.pool.destroy();
    }
}

struct ActiveTransition {
    from: Vec<u8>,
    to: Vec<u8>,
    scratch: Vec<u8>,
    started_at: Instant,
    last_step: Instant,
    duration: Duration,
}

struct LiveBackgroundSurface {
    surface: WlSurface,
    layer_surface: ZwlrLayerSurfaceV1,
    logical_size: Option<(u32, u32)>,
    committed_scale: i32,
    committed_gen: Option<u64>,
    slots: [Option<ShmBufferSlot>; 2],
    active_slot: Option<usize>,
    transition: Option<ActiveTransition>,
}

impl LiveBackgroundSurface {
    fn physical_size(&self, scale: i32) -> Option<(u32, u32)> {
        let (lw, lh) = self.logical_size?;
        let s = u32::try_from(scale.max(1)).unwrap_or(1);
        let pw = lw.checked_mul(s)?;
        let ph = lh.checked_mul(s)?;
        if pw == 0 || ph == 0 || pw > MAX_TARGET_DIMENSION || ph > MAX_TARGET_DIMENSION {
            return None;
        }
        Some((pw, ph))
    }

    fn snapshot_active_pixels(&self, expected_len: usize) -> Option<Vec<u8>> {
        let idx = self.active_slot?;
        let slot = self.slots[idx].as_ref()?;
        if slot.byte_len() != Some(expected_len) {
            return None;
        }
        let mut buf = vec![0u8; expected_len];
        slot.read_pixels(&mut buf).ok()?;
        Some(buf)
    }

    fn prune_inactive_slot(&mut self) {
        let Some(active) = self.active_slot else {
            return;
        };
        let other = 1 - active;
        if self.slots[other].as_ref().is_some_and(|s| !s.is_busy())
            && let Some(slot) = self.slots[other].take()
        {
            slot.destroy();
        }
    }

    fn release_all_slots(&mut self) {
        self.active_slot = None;
        self.transition = None;
        for slot in &mut self.slots {
            if let Some(old) = slot.take() {
                old.destroy();
            }
        }
    }

    fn destroy(mut self) {
        self.layer_surface.destroy();
        self.surface.destroy();
        self.release_all_slots();
    }
}

struct BackgroundWaylandState {
    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    layer_shell: Option<ZwlrLayerShellV1>,
    outputs: BTreeMap<u32, TrackedBgOutput>,
    surfaces: BTreeMap<u32, LiveBackgroundSurface>,
    current_path: Option<PathBuf>,
    fallback_rgb: [u8; 3],
    displaying_fallback: bool,
    suspended: bool,
    reduce_motion: bool,
    content_gen: u64,
    initialized: bool,
    should_exit: bool,
}

impl BackgroundWaylandState {
    fn has_active_transitions(&self) -> bool {
        !self.suspended && self.surfaces.values().any(|s| s.transition.is_some())
    }

    fn ensure_surface_for_output(&mut self, global_name: u32, qh: &QueueHandle<Self>) {
        if self.surfaces.contains_key(&global_name) {
            return;
        }
        let (Some(compositor), Some(layer_shell)) = (&self.compositor, &self.layer_shell) else {
            return;
        };
        let Some(output) = self.outputs.get(&global_name) else {
            return;
        };

        let surface = compositor.create_surface(qh, ());
        apply_empty_input_region(compositor, &surface, qh);

        let layer_surface = layer_shell.get_layer_surface(
            &surface,
            Some(&output.wl_output),
            Layer::Background,
            BACKGROUND_LAYER_NAMESPACE.to_owned(),
            qh,
            global_name,
        );
        layer_surface.set_anchor(Anchor::Top | Anchor::Bottom | Anchor::Left | Anchor::Right);
        layer_surface.set_exclusive_zone(-1);
        layer_surface.set_margin(0, 0, 0, 0);
        layer_surface.set_size(0, 0);
        layer_surface.set_keyboard_interactivity(KeyboardInteractivity::None);
        surface.commit();

        self.surfaces.insert(
            global_name,
            LiveBackgroundSurface {
                surface,
                layer_surface,
                logical_size: None,
                committed_scale: output.scale.max(1),
                committed_gen: None,
                slots: [None, None],
                active_slot: None,
                transition: None,
            },
        );
    }

    fn ensure_surfaces_for_all_outputs(&mut self, qh: &QueueHandle<Self>) {
        let output_ids: Vec<u32> = self.outputs.keys().copied().collect();
        for gid in output_ids {
            self.ensure_surface_for_output(gid, qh);
        }
    }

    fn remove_surface_for_output(&mut self, global_name: u32) {
        if let Some(surf) = self.surfaces.remove(&global_name) {
            surf.destroy();
        }
    }

    fn handle_command(&mut self, cmd: BackgroundCommand, qh: &QueueHandle<Self>) {
        match cmd {
            BackgroundCommand::SetImage { path, instant } => {
                let same_still =
                    self.current_path == path && (path.is_none() || !self.displaying_fallback);
                if !instant && same_still && self.content_gen > 0 {
                    return;
                }
                self.current_path = path;
                self.content_gen = self.content_gen.saturating_add(1);
                if self.suspended {
                    return;
                }
                if self.current_path.as_deref().is_some_and(is_video_path) {
                    // Yield cleanly to `owed.service`: keep any existing still frame until
                    // `SetSuspended(true)` detaches the layer, avoiding a fallback flash.
                    return;
                }
                self.render_all_surfaces(instant, qh);
            }
            BackgroundCommand::SetFallbackColor(rgb) => {
                if self.fallback_rgb == rgb {
                    return;
                }
                self.fallback_rgb = rgb;
                if !self.suspended && self.displaying_fallback {
                    self.content_gen = self.content_gen.saturating_add(1);
                    self.render_all_surfaces(true, qh);
                }
            }
            BackgroundCommand::SetSuspended(suspended) => {
                if self.suspended == suspended {
                    return;
                }
                self.suspended = suspended;
                if suspended || self.current_path.as_deref().is_some_and(is_video_path) {
                    self.detach_all_surfaces(qh);
                } else {
                    self.content_gen = self.content_gen.saturating_add(1);
                    self.render_all_surfaces(true, qh);
                }
            }
            BackgroundCommand::SetReduceMotion(reduce) => {
                self.reduce_motion = reduce;
                if reduce {
                    self.finish_all_transitions_immediately(qh);
                }
            }
            BackgroundCommand::Shutdown => {
                self.destroy_all();
                self.should_exit = true;
            }
        }
    }

    fn decode_current_still(&mut self) -> Option<DynamicImage> {
        let Some(path) = self.current_path.as_deref() else {
            self.displaying_fallback = true;
            return None;
        };
        if is_video_path(path) {
            self.displaying_fallback = true;
            return None;
        }
        match decode_image_bounded(path) {
            Ok(img) => {
                self.displaying_fallback = false;
                Some(img)
            }
            Err(err) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %err,
                    "failed to decode wallpaper for Layer 0; falling back to solid theme color"
                );
                self.displaying_fallback = true;
                None
            }
        }
    }

    fn render_all_surfaces(&mut self, instant: bool, qh: &QueueHandle<Self>) {
        let has_configured = self.surfaces.values().any(|s| s.logical_size.is_some());
        if !has_configured {
            return;
        }
        // Decode once across all monitors, then drop `decoded` immediately at the end of this
        // scope so peak heap memory drops back to zero.
        let decoded = self.decode_current_still();
        let output_ids: Vec<u32> = self.surfaces.keys().copied().collect();
        for gid in output_ids {
            self.render_single_surface(gid, decoded.as_ref(), instant, qh);
        }
        drop(decoded);
    }

    fn render_single_surface(
        &mut self,
        global_name: u32,
        decoded: Option<&DynamicImage>,
        instant: bool,
        qh: &QueueHandle<Self>,
    ) {
        if self.suspended {
            self.detach_single_surface(global_name, qh);
            return;
        }
        let scale = self
            .outputs
            .get(&global_name)
            .map_or(1, |out| out.scale.max(1));
        let Some((phys_w, phys_h)) = self
            .surfaces
            .get(&global_name)
            .and_then(|s| s.physical_size(scale))
        else {
            return;
        };

        let target_pixels = match decoded {
            Some(img) => render_cover_argb8888(img, phys_w, phys_h),
            None => render_solid_xrgb8888(self.fallback_rgb, phys_w, phys_h),
        };
        if target_pixels.is_empty() {
            return;
        }

        let use_instant = instant || self.reduce_motion;
        let from_pixels = if use_instant {
            None
        } else {
            self.surfaces
                .get(&global_name)
                .and_then(|s| s.snapshot_active_pixels(target_pixels.len()))
        };

        if let Some(from) = from_pixels {
            let now = Instant::now();
            let mut scratch = vec![0u8; target_pixels.len()];
            // Render initial eased step (~0) immediately so the transition begins cleanly.
            blend_xrgb8888(&from, &target_pixels, 0.0, &mut scratch);
            if let Some(surf) = self.surfaces.get_mut(&global_name) {
                surf.transition = Some(ActiveTransition {
                    from,
                    to: target_pixels,
                    scratch,
                    started_at: now,
                    last_step: now,
                    duration: CROSSFADE_DURATION,
                });
                surf.committed_gen = Some(self.content_gen);
            }
            self.step_single_transition(global_name, true, qh);
        } else {
            if let Some(surf) = self.surfaces.get_mut(&global_name) {
                surf.transition = None;
            }
            let committed = self.commit_pixels_to_surface(
                global_name,
                &target_pixels,
                phys_w,
                phys_h,
                scale,
                qh,
            );
            if committed && let Some(surf) = self.surfaces.get_mut(&global_name) {
                surf.committed_gen = Some(self.content_gen);
                surf.prune_inactive_slot();
            }
        }
    }

    fn step_transitions(&mut self, qh: &QueueHandle<Self>) {
        let output_ids: Vec<u32> = self.surfaces.keys().copied().collect();
        for gid in output_ids {
            self.step_single_transition(gid, false, qh);
        }
    }

    fn finish_all_transitions_immediately(&mut self, qh: &QueueHandle<Self>) {
        let output_ids: Vec<u32> = self.surfaces.keys().copied().collect();
        for gid in output_ids {
            let scale = self.outputs.get(&gid).map_or(1, |o| o.scale.max(1));
            let Some((phys_w, phys_h)) =
                self.surfaces.get(&gid).and_then(|s| s.physical_size(scale))
            else {
                if let Some(surf) = self.surfaces.get_mut(&gid) {
                    surf.transition = None;
                }
                continue;
            };
            let Some(expected_len) = checked_pixel_byte_len(phys_w, phys_h) else {
                if let Some(surf) = self.surfaces.get_mut(&gid) {
                    surf.transition = None;
                }
                continue;
            };
            let final_pixels = self
                .surfaces
                .get_mut(&gid)
                .and_then(|s| s.transition.take())
                .map(|tr| tr.to);
            if let Some(pixels) = final_pixels {
                if pixels.len() == expected_len {
                    let _ = self.commit_pixels_to_surface(gid, &pixels, phys_w, phys_h, scale, qh);
                }
                if let Some(surf) = self.surfaces.get_mut(&gid) {
                    surf.prune_inactive_slot();
                }
            }
        }
    }

    fn step_single_transition(&mut self, global_name: u32, force: bool, qh: &QueueHandle<Self>) {
        let now = Instant::now();
        let scale = self
            .outputs
            .get(&global_name)
            .map_or(1, |out| out.scale.max(1));
        let Some((phys_w, phys_h)) = self
            .surfaces
            .get(&global_name)
            .and_then(|s| s.physical_size(scale))
        else {
            if let Some(surf) = self.surfaces.get_mut(&global_name) {
                surf.transition = None;
            }
            return;
        };
        let Some(expected_len) = checked_pixel_byte_len(phys_w, phys_h) else {
            if let Some(surf) = self.surfaces.get_mut(&global_name) {
                surf.transition = None;
            }
            return;
        };

        let finished = {
            let Some(surf) = self.surfaces.get_mut(&global_name) else {
                return;
            };
            let Some(tr) = surf.transition.as_mut() else {
                return;
            };
            if tr.to.len() != expected_len
                || tr.from.len() != expected_len
                || tr.scratch.len() != expected_len
            {
                surf.transition = None;
                return;
            }
            let elapsed = now.saturating_duration_since(tr.started_at);
            let done = elapsed >= tr.duration;
            if !force && !done && now.saturating_duration_since(tr.last_step) < CROSSFADE_TICK {
                return;
            }
            tr.last_step = now;
            let t = if tr.duration.is_zero() {
                1.0
            } else {
                (elapsed.as_secs_f32() / tr.duration.as_secs_f32()).clamp(0.0, 1.0)
            };
            // Cubic ease-out matching Omarchy's reveal feel.
            let eased = 1.0 - (1.0 - t).powi(3);
            blend_xrgb8888(&tr.from, &tr.to, eased, &mut tr.scratch);
            done
        };

        let _ = self.commit_transition_frame(global_name, phys_w, phys_h, scale, finished, qh);

        if finished && let Some(surf) = self.surfaces.get_mut(&global_name) {
            surf.transition = None;
            surf.prune_inactive_slot();
        }
    }

    fn commit_transition_frame(
        &mut self,
        global_name: u32,
        phys_w: u32,
        phys_h: u32,
        scale: i32,
        use_final_target: bool,
        qh: &QueueHandle<Self>,
    ) -> bool {
        let (Some(compositor), Some(shm)) = (&self.compositor, &self.shm) else {
            return false;
        };
        let Some(surf) = self.surfaces.get_mut(&global_name) else {
            return false;
        };
        let Some((logical_w, logical_h)) = surf.logical_size else {
            return false;
        };
        let Some(tr) = surf.transition.take() else {
            return false;
        };
        let pixels = if use_final_target {
            tr.to.as_slice()
        } else {
            tr.scratch.as_slice()
        };
        let committed = commit_pixels_inner(
            compositor,
            shm,
            surf,
            pixels,
            FrameDims {
                output_global_name: global_name,
                logical_w,
                logical_h,
                phys_w,
                phys_h,
                scale,
            },
            qh,
        );
        if !use_final_target {
            surf.transition = Some(tr);
        }
        committed
    }

    fn commit_pixels_to_surface(
        &mut self,
        global_name: u32,
        pixels: &[u8],
        phys_w: u32,
        phys_h: u32,
        scale: i32,
        qh: &QueueHandle<Self>,
    ) -> bool {
        let (Some(compositor), Some(shm)) = (&self.compositor, &self.shm) else {
            return false;
        };
        let Some(surf) = self.surfaces.get_mut(&global_name) else {
            return false;
        };
        let Some((logical_w, logical_h)) = surf.logical_size else {
            return false;
        };
        commit_pixels_inner(
            compositor,
            shm,
            surf,
            pixels,
            FrameDims {
                output_global_name: global_name,
                logical_w,
                logical_h,
                phys_w,
                phys_h,
                scale,
            },
            qh,
        )
    }

    fn detach_all_surfaces(&mut self, qh: &QueueHandle<Self>) {
        let output_ids: Vec<u32> = self.surfaces.keys().copied().collect();
        for gid in output_ids {
            self.detach_single_surface(gid, qh);
        }
    }

    fn detach_single_surface(&mut self, global_name: u32, qh: &QueueHandle<Self>) {
        let Some(surf) = self.surfaces.get_mut(&global_name) else {
            return;
        };
        surf.transition = None;
        if let Some(compositor) = &self.compositor {
            apply_empty_input_region(compositor, &surf.surface, qh);
        }
        surf.surface.set_opaque_region(None);
        surf.surface.attach(None, 0, 0);
        surf.surface.commit();
        surf.release_all_slots();
        surf.committed_gen = None;
    }

    fn destroy_all(&mut self) {
        let drained: Vec<LiveBackgroundSurface> =
            std::mem::take(&mut self.surfaces).into_values().collect();
        for surf in drained {
            surf.destroy();
        }
        let outputs = std::mem::take(&mut self.outputs);
        for (_, out) in outputs {
            out.release();
        }
    }
}

#[derive(Clone, Copy)]
struct FrameDims {
    output_global_name: u32,
    logical_w: u32,
    logical_h: u32,
    phys_w: u32,
    phys_h: u32,
    scale: i32,
}

fn commit_pixels_inner(
    compositor: &WlCompositor,
    shm: &WlShm,
    surf: &mut LiveBackgroundSurface,
    pixels: &[u8],
    dims: FrameDims,
    qh: &QueueHandle<BackgroundWaylandState>,
) -> bool {
    let FrameDims {
        output_global_name,
        logical_w,
        logical_h,
        phys_w,
        phys_h,
        scale,
    } = dims;
    if checked_pixel_byte_len(phys_w, phys_h) != Some(pixels.len()) {
        tracing::warn!(
            phys_w,
            phys_h,
            pixel_bytes = pixels.len(),
            "skipping Layer 0 commit: pixel buffer length does not match target dimensions"
        );
        return false;
    }
    // Select a non-busy slot, preferring the inactive slot for tear-free double-buffering.
    let preferred = surf.active_slot.map_or(0, |idx| 1 - idx);
    let slot_idx = if surf.slots[preferred].as_ref().is_none_or(|s| !s.is_busy()) {
        preferred
    } else if surf.slots[1 - preferred]
        .as_ref()
        .is_none_or(|s| !s.is_busy())
    {
        1 - preferred
    } else {
        // Both slots are still held by compositor; replace inactive slot cleanly.
        preferred
    };

    let needs_alloc = surf.slots[slot_idx]
        .as_ref()
        .is_none_or(|s| s.width != phys_w || s.height != phys_h || s.is_busy());

    if needs_alloc {
        let Some(next_slot) = ShmBufferSlot::create(shm, qh, output_global_name, phys_w, phys_h)
        else {
            tracing::warn!(
                phys_w,
                phys_h,
                "failed to allocate Layer 0 wl_shm memfd slot"
            );
            return false;
        };
        if let Some(old) = surf.slots[slot_idx].replace(next_slot) {
            old.destroy();
        }
    }

    let Some(slot) = surf.slots[slot_idx].as_ref() else {
        return false;
    };
    if slot.byte_len() != Some(pixels.len()) {
        tracing::warn!(
            slot_bytes = ?slot.byte_len(),
            pixel_bytes = pixels.len(),
            "skipping Layer 0 commit: shm slot byte length mismatch"
        );
        return false;
    }
    if let Err(err) = slot.write_pixels(pixels) {
        tracing::warn!(error = %err, "failed to write Layer 0 wallpaper pixels to memfd");
        return false;
    }

    slot.busy.store(true, Ordering::Release);
    apply_empty_input_region(compositor, &surf.surface, qh);
    apply_opaque_region(compositor, &surf.surface, logical_w, logical_h, qh);
    if surf.surface.version() >= 3 {
        surf.surface.set_buffer_scale(scale.max(1));
    }
    surf.surface.attach(Some(&slot.buffer), 0, 0);
    if surf.surface.version() >= 4 {
        surf.surface.damage_buffer(
            0,
            0,
            i32::try_from(phys_w).unwrap_or(i32::MAX),
            i32::try_from(phys_h).unwrap_or(i32::MAX),
        );
    } else {
        surf.surface.damage(
            0,
            0,
            i32::try_from(logical_w).unwrap_or(i32::MAX),
            i32::try_from(logical_h).unwrap_or(i32::MAX),
        );
    }
    surf.surface.commit();
    surf.active_slot = Some(slot_idx);
    surf.committed_scale = scale.max(1);
    true
}

fn apply_empty_input_region(
    compositor: &WlCompositor,
    surface: &WlSurface,
    qh: &QueueHandle<BackgroundWaylandState>,
) {
    let region = compositor.create_region(qh, ());
    surface.set_input_region(Some(&region));
    region.destroy();
}

fn apply_opaque_region(
    compositor: &WlCompositor,
    surface: &WlSurface,
    logical_w: u32,
    logical_h: u32,
    qh: &QueueHandle<BackgroundWaylandState>,
) {
    let region = compositor.create_region(qh, ());
    region.add(
        0,
        0,
        i32::try_from(logical_w).unwrap_or(i32::MAX),
        i32::try_from(logical_h).unwrap_or(i32::MAX),
    );
    surface.set_opaque_region(Some(&region));
    region.destroy();
}

fn run_background_loop(
    conn: Connection,
    rx: channel::Channel<BackgroundCommand>,
    fallback_rgb: [u8; 3],
) -> anyhow::Result<()> {
    let mut event_queue = conn.new_event_queue::<BackgroundWaylandState>();
    let qh = event_queue.handle();

    let display = conn.display();
    let _registry = display.get_registry(&qh, ());

    let mut state = BackgroundWaylandState {
        compositor: None,
        shm: None,
        layer_shell: None,
        outputs: BTreeMap::new(),
        surfaces: BTreeMap::new(),
        current_path: None,
        fallback_rgb,
        displaying_fallback: true,
        suspended: false,
        reduce_motion: false,
        content_gen: 0,
        initialized: false,
        should_exit: false,
    };

    // Roundtrip 1 binds core globals + initial wl_output globals; Roundtrip 2 receives initial
    // wl_output mode/scale/done metadata.
    event_queue.roundtrip(&mut state)?;
    event_queue.roundtrip(&mut state)?;

    if state.compositor.is_none() || state.shm.is_none() || state.layer_shell.is_none() {
        tracing::warn!(
            "Wayland compositor is missing wl_compositor, wl_shm, or zwlr_layer_shell_v1; Layer 0 background disabled"
        );
        return Ok(());
    }

    state.initialized = true;
    state.ensure_surfaces_for_all_outputs(&qh);
    let _ = conn.flush();

    let mut event_loop: EventLoop<BackgroundWaylandState> = EventLoop::try_new()?;
    let loop_handle = event_loop.handle();
    let qh_cmd = qh.clone();

    loop_handle
        .insert_source(rx, move |event, _, state| match event {
            channel::Event::Msg(cmd) => {
                state.handle_command(cmd, &qh_cmd);
            }
            channel::Event::Closed => {
                state.destroy_all();
                state.should_exit = true;
            }
        })
        .map_err(|err| anyhow::anyhow!("failed to register background command channel: {err}"))?;

    WaylandSource::new(conn.clone(), event_queue)
        .insert(loop_handle)
        .map_err(|err| anyhow::anyhow!("failed to register background Wayland source: {err}"))?;

    while !state.should_exit {
        let _ = conn.flush();
        let timeout = state.has_active_transitions().then_some(CROSSFADE_TICK);
        event_loop.dispatch(timeout, &mut state)?;
        if state.has_active_transitions() && !state.should_exit {
            state.step_transitions(&qh);
        }
    }
    let _ = conn.flush();
    Ok(())
}

impl Dispatch<WlRegistry, ()> for BackgroundWaylandState {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => match interface.as_str() {
                "wl_compositor" if state.compositor.is_none() => {
                    state.compositor =
                        Some(registry.bind::<WlCompositor, _, _>(name, version.min(4), qh, ()));
                }
                "wl_shm" if state.shm.is_none() => {
                    state.shm = Some(registry.bind::<WlShm, _, _>(name, version.min(1), qh, ()));
                }
                "zwlr_layer_shell_v1" if state.layer_shell.is_none() => {
                    state.layer_shell =
                        Some(registry.bind::<ZwlrLayerShellV1, _, _>(name, version.min(4), qh, ()));
                }
                "wl_output" => {
                    let wl_output = registry.bind::<WlOutput, _, _>(name, version.min(4), qh, name);
                    state.outputs.insert(name, TrackedBgOutput::new(wl_output));
                    if state.initialized {
                        state.ensure_surface_for_output(name, qh);
                    }
                }
                _ => {}
            },
            wl_registry::Event::GlobalRemove { name } => {
                state.remove_surface_for_output(name);
                if let Some(removed) = state.outputs.remove(&name) {
                    removed.release();
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<WlOutput, u32> for BackgroundWaylandState {
    fn event(
        state: &mut Self,
        _: &WlOutput,
        event: wl_output::Event,
        global_name: &u32,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let Some(output) = state.outputs.get_mut(global_name) else {
            return;
        };

        match event {
            wl_output::Event::Geometry {
                transform: WEnum::Value(t),
                ..
            } => {
                output.transform = t;
            }
            wl_output::Event::Mode {
                flags,
                width,
                height,
                ..
            } => {
                let is_current = match flags {
                    WEnum::Value(mode) => mode.contains(wl_output::Mode::Current),
                    WEnum::Unknown(_) => false,
                };
                if is_current || output.mode_width == 0 {
                    output.mode_width = width;
                    output.mode_height = height;
                }
            }
            wl_output::Event::Scale { factor } => {
                output.scale = factor.max(1);
            }
            wl_output::Event::Done => {
                let new_scale = output.scale.max(1);
                let is_video = state.current_path.as_deref().is_some_and(is_video_path);
                let needs_rescale = !state.suspended
                    && !is_video
                    && state.surfaces.get(global_name).is_some_and(|surf| {
                        surf.logical_size.is_some() && surf.committed_scale != new_scale
                    });
                if needs_rescale {
                    let decoded = state.decode_current_still();
                    state.render_single_surface(*global_name, decoded.as_ref(), true, qh);
                    drop(decoded);
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwlrLayerSurfaceV1, u32> for BackgroundWaylandState {
    fn event(
        state: &mut Self,
        layer_surface: &ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        global_name: &u32,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_layer_surface_v1::Event::Configure {
                serial,
                width,
                height,
            } => {
                layer_surface.ack_configure(serial);

                let fallback_size = state
                    .outputs
                    .get(global_name)
                    .and_then(TrackedBgOutput::fallback_logical_size);
                let resolved_size = if width > 0 && height > 0 {
                    Some((width, height))
                } else {
                    fallback_size
                };

                let Some(next_size) = resolved_size else {
                    return;
                };

                let (size_changed, needs_initial_render) = match state.surfaces.get_mut(global_name)
                {
                    Some(surf) => {
                        let changed = surf.logical_size != Some(next_size);
                        surf.logical_size = Some(next_size);
                        let initial = surf.committed_gen != Some(state.content_gen);
                        (changed, initial)
                    }
                    None => return,
                };

                if state.suspended || state.current_path.as_deref().is_some_and(is_video_path) {
                    state.detach_single_surface(*global_name, qh);
                } else if size_changed || needs_initial_render {
                    let decoded = state.decode_current_still();
                    state.render_single_surface(*global_name, decoded.as_ref(), true, qh);
                    drop(decoded);
                }
            }
            zwlr_layer_surface_v1::Event::Closed => {
                state.remove_surface_for_output(*global_name);
            }
            _ => {}
        }
    }
}

impl Dispatch<WlBuffer, (u32, Arc<AtomicBool>)> for BackgroundWaylandState {
    fn event(
        state: &mut Self,
        _: &WlBuffer,
        event: wl_buffer::Event,
        (global_name, busy): &(u32, Arc<AtomicBool>),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, wl_buffer::Event::Release) {
            busy.store(false, Ordering::Release);
            if let Some(surf) = state.surfaces.get_mut(global_name)
                && surf.transition.is_none()
            {
                surf.prune_inactive_slot();
            }
        }
    }
}

delegate_noop!(BackgroundWaylandState: ignore WlCompositor);
delegate_noop!(BackgroundWaylandState: ignore WlSurface);
delegate_noop!(BackgroundWaylandState: ignore WlRegion);
delegate_noop!(BackgroundWaylandState: ignore WlShm);
delegate_noop!(BackgroundWaylandState: ignore WlShmPool);
delegate_noop!(BackgroundWaylandState: ignore ZwlrLayerShellV1);

#[cfg(test)]
mod tests {
    use std::fs;

    use image::{ImageBuffer, Rgb, Rgba};
    use tempfile::TempDir;

    use super::*;

    fn make_quadrant_rgb(w: u32, h: u32) -> DynamicImage {
        let img = ImageBuffer::from_fn(w, h, |x, y| {
            if x < w / 2 && y < h / 2 {
                Rgb([255, 0, 0]) // top-left: red
            } else if x >= w / 2 && y < h / 2 {
                Rgb([0, 255, 0]) // top-right: green
            } else if x < w / 2 && y >= h / 2 {
                Rgb([0, 0, 255]) // bottom-left: blue
            } else {
                Rgb([255, 255, 0]) // bottom-right: yellow
            }
        });
        DynamicImage::ImageRgb8(img)
    }

    fn pixel_at(buf: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
        let idx = ((y * width + x) * 4) as usize;
        [buf[idx], buf[idx + 1], buf[idx + 2], buf[idx + 3]]
    }

    #[test]
    fn cover_crop_math_for_landscape_portrait_ultrawide_and_square() {
        // Landscape 400x200 on portrait 100x200 -> center 100x200 slice at x=150.
        assert_eq!(
            compute_cover_crop_rect(400, 200, 100, 200),
            (150, 0, 100, 200)
        );

        // Portrait 200x400 on landscape 200x100 -> center 200x100 slice at y=150.
        assert_eq!(
            compute_cover_crop_rect(200, 400, 200, 100),
            (0, 150, 200, 100)
        );

        // Ultrawide 3440x1440 on 16:9 1920x1080 -> center 2560x1440 slice at x=440.
        assert_eq!(
            compute_cover_crop_rect(3440, 1440, 1920, 1080),
            (440, 0, 2560, 1440)
        );

        // 1:1 on 1:1 -> full source, no crop.
        assert_eq!(
            compute_cover_crop_rect(512, 512, 256, 256),
            (0, 0, 512, 512)
        );

        // 16:9 on ultrawide 3440x1440 -> vertical crop.
        let (x, y, cw, ch) = compute_cover_crop_rect(1920, 1080, 3440, 1440);
        assert_eq!(x, 0);
        assert_eq!(cw, 1920);
        assert!(ch < 1080 && ch > 0);
        assert_eq!(y, (1080 - ch) / 2);

        // Zero-size guards.
        assert_eq!(compute_cover_crop_rect(0, 100, 100, 100), (0, 0, 0, 0));
        assert_eq!(compute_cover_crop_rect(100, 100, 0, 100), (0, 0, 0, 0));
    }

    #[test]
    fn render_cover_argb8888_verifies_bgra_byte_order_and_center_crop() {
        // Horizontal 3-band landscape image (width 300, height 100):
        // x in [0..100): pure Red, [100..200): pure Green, [200..300): pure Blue.
        let bands = DynamicImage::ImageRgb8(ImageBuffer::from_fn(300, 100, |x, _| {
            if x < 100 {
                Rgb([0xAA, 0x00, 0x00])
            } else if x < 200 {
                Rgb([0x11, 0x22, 0x33])
            } else {
                Rgb([0x00, 0x00, 0xCC])
            }
        }));

        // Cropping 300x100 onto 1:1 100x100 must capture ONLY the middle band [100..200).
        let square = render_cover_argb8888(&bands, 100, 100);
        assert_eq!(square.len(), 100 * 100 * 4);
        // Wayland Xrgb8888 / Argb8888 little-endian byte order is [B, G, R, 0xFF].
        assert_eq!(pixel_at(&square, 100, 0, 0), [0x33, 0x22, 0x11, 0xFF]);
        assert_eq!(pixel_at(&square, 100, 99, 99), [0x33, 0x22, 0x11, 0xFF]);

        // Vertical 3-band portrait image (width 100, height 300) onto 100x100 captures middle band.
        let vbands = DynamicImage::ImageRgb8(ImageBuffer::from_fn(100, 300, |_, y| {
            if y < 100 {
                Rgb([255, 0, 0])
            } else if y < 200 {
                Rgb([0x44, 0x55, 0x66])
            } else {
                Rgb([0, 0, 255])
            }
        }));
        let cropped_v = render_cover_argb8888(&vbands, 50, 50);
        assert_eq!(cropped_v.len(), 50 * 50 * 4);
        assert_eq!(pixel_at(&cropped_v, 50, 25, 25), [0x66, 0x55, 0x44, 0xFF]);

        // 1:1 quadrant image resized down preserves exact quadrant colors in BGRA order.
        let quad = make_quadrant_rgb(100, 100);
        let scaled = render_cover_argb8888(&quad, 50, 50);
        assert_eq!(scaled.len(), 50 * 50 * 4);
        assert_eq!(pixel_at(&scaled, 50, 5, 5), [0, 0, 255, 0xFF]); // red -> B=0,G=0,R=255
        assert_eq!(pixel_at(&scaled, 50, 45, 5), [0, 255, 0, 0xFF]); // green -> B=0,G=255,R=0
        assert_eq!(pixel_at(&scaled, 50, 5, 45), [255, 0, 0, 0xFF]); // blue -> B=255,G=0,R=0
        assert_eq!(pixel_at(&scaled, 50, 45, 45), [0, 255, 255, 0xFF]); // yellow -> B=0,G=255,R=255

        // Zero-size target returns empty buffer safely.
        assert!(render_cover_argb8888(&quad, 0, 50).is_empty());
        assert!(render_cover_argb8888(&quad, 50, 0).is_empty());
    }

    #[test]
    fn render_cover_argb8888_handles_rgba_alpha_compositing_over_black() {
        let img =
            DynamicImage::ImageRgba8(ImageBuffer::from_pixel(8, 8, Rgba([200, 100, 50, 128])));
        let out = render_cover_argb8888(&img, 8, 8);
        assert_eq!(out.len(), 8 * 8 * 4);
        // 50% alpha composited over black with opaque 0xFF top byte.
        let px = pixel_at(&out, 8, 4, 4);
        assert_eq!(px[3], 0xFF);
        assert!((24..=26).contains(&px[0])); // B
        assert!((49..=51).contains(&px[1])); // G
        assert!((99..=101).contains(&px[2])); // R
    }

    #[test]
    fn blend_xrgb8888_boundary_and_midpoint_values() {
        let from = [0u8, 100, 200, 0xFF, 20, 40, 60, 0xFF];
        let to = [255u8, 200, 0, 0xFF, 220, 140, 160, 0xFF];
        let mut out = [0u8; 8];

        blend_xrgb8888(&from, &to, 0.0, &mut out);
        assert_eq!(out, from);

        blend_xrgb8888(&from, &to, 1.0, &mut out);
        assert_eq!(out, to);

        blend_xrgb8888(&from, &to, 0.5, &mut out);
        assert_eq!(out, [128, 150, 100, 0xFF, 120, 90, 110, 0xFF]);

        // Out-of-range & NaN clamping safety.
        blend_xrgb8888(&from, &to, -5.0, &mut out);
        assert_eq!(out, from);
        blend_xrgb8888(&from, &to, 5.0, &mut out);
        assert_eq!(out, to);
        blend_xrgb8888(&from, &to, f32::NAN, &mut out);
        assert_eq!(out, to);
    }

    #[test]
    fn solid_fallback_and_corrupt_image_graceful_fallback() {
        let fallback = [0x12, 0x34, 0x56];
        let solid = render_solid_xrgb8888(fallback, 4, 3);
        assert_eq!(solid.len(), 4 * 3 * 4);
        assert_eq!(pixel_at(&solid, 4, 2, 1), [0x56, 0x34, 0x12, 0xFF]);
        assert!(render_solid_xrgb8888(fallback, 0, 10).is_empty());

        let dir = TempDir::new().expect("tempdir");
        let corrupt = dir.path().join("corrupt.png");
        fs::write(&corrupt, b"not a valid png file at all").expect("write corrupt");

        let rendered = render_path_or_fallback_xrgb8888(Some(&corrupt), fallback, 6, 4);
        assert_eq!(rendered.len(), 6 * 4 * 4);
        assert_eq!(pixel_at(&rendered, 6, 0, 0), [0x56, 0x34, 0x12, 0xFF]);

        // Missing file & None path also fall back cleanly.
        let missing = dir.path().join("does-not-exist.jpg");
        assert_eq!(
            render_path_or_fallback_xrgb8888(Some(&missing), fallback, 4, 3),
            solid
        );
        assert_eq!(
            render_path_or_fallback_xrgb8888(None, fallback, 4, 3),
            solid
        );

        // Real encoded PNG decodes through bounded decoder and renders cleanly.
        let valid_png = dir.path().join("valid.png");
        let src = DynamicImage::ImageRgb8(ImageBuffer::from_pixel(16, 8, Rgb([0xAB, 0xCD, 0xEF])));
        src.save(&valid_png).expect("save png");
        let from_disk = render_path_or_fallback_xrgb8888(Some(&valid_png), fallback, 8, 8);
        assert_eq!(from_disk.len(), 8 * 8 * 4);
        assert_eq!(pixel_at(&from_disk, 8, 4, 4), [0xEF, 0xCD, 0xAB, 0xFF]);
    }

    fn png_crc32(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &byte in data {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
        !crc
    }

    #[test]
    fn decode_image_bytes_bounded_rejects_oversized_png_header() {
        // Minimal valid PNG signature + IHDR (with valid IEEE CRC-32) + IEND declaring a
        // 50_000 x 50_000 RGBA image (exceeds MAX_DECODE_DIMENSION = 16_384). Must be rejected
        // specifically by `image::ImageError::Limits` before allocating pixel memory.
        let mut fake_png = Vec::new();
        fake_png.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
        let mut ihdr = Vec::with_capacity(17);
        ihdr.extend_from_slice(b"IHDR");
        ihdr.extend_from_slice(&50_000u32.to_be_bytes());
        ihdr.extend_from_slice(&50_000u32.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA
        fake_png.extend_from_slice(&13u32.to_be_bytes());
        fake_png.extend_from_slice(&ihdr);
        fake_png.extend_from_slice(&png_crc32(&ihdr).to_be_bytes());

        fake_png.extend_from_slice(&0u32.to_be_bytes());
        fake_png.extend_from_slice(b"IEND");
        fake_png.extend_from_slice(&png_crc32(b"IEND").to_be_bytes());

        let err = decode_image_bytes_bounded(&fake_png).expect_err("oversized header must fail");
        let img_err = err.downcast_ref::<image::ImageError>();
        assert!(
            matches!(img_err, Some(image::ImageError::Limits(_))),
            "expected ImageError::Limits, got: {err:?}"
        );
    }

    #[test]
    fn noop_manager_handles_commands_and_drop_without_wayland() {
        let mgr = BackgroundLayerManager::noop();
        assert!(!mgr.is_active());
        assert!(!mgr.is_suspended());
        mgr.set_fallback_color([10, 20, 30]);
        mgr.set_image(Some(PathBuf::from("/tmp/wall.png")), true);
        mgr.set_suspended(true);
        assert!(mgr.is_suspended());
        mgr.set_suspended(false);
        assert!(!mgr.is_suspended());
        mgr.set_reduce_motion(true);
        mgr.shutdown();
        drop(mgr);
    }
}
