//! Safe interactive and headless PNG preview of RuneShell's native lock screen.
//!
//! Renders the exact [`LockScreenRenderer::render_pixmap`] output using the live Omarchy/RuneShell
//! theme palette and current desktop wallpaper inside a regular floating Rune window (or directly
//! to a PNG file via `--out`). Never acquires `ext-session-lock-v1`, never calls PAM, and never
//! locks the desktop session.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use chrono::{Local, Timelike};
use rune::{
    App, AppHandle, AppSpec, Cx, El, Key, KeyEvent, Pixels, SurfaceFit, Tx, col, el, row, spacer,
    text,
};
use runeshell_core::{
    APP_ID, LockRenderParams, LockRuntimeConfig, LockScreenRenderer, LockThemePalette,
    MAX_PASSWORD_CHARS, MAX_TARGET_RENDER_DIM, resolve_default_wallpaper_path, shell_fonts,
};
use runeshell_services::{BackgroundPaths, ShellTheme, current_username, is_video_path};

use crate::cli::DebugLockOptions;

/// Simulated PAM authentication latency in interactive preview mode.
pub const MOCK_AUTH_DELAY: Duration = Duration::from_millis(600);

/// Duration the mock `"Unlocked (preview)"` toast remains visible before auto-clearing.
pub const UNLOCKED_TOAST_DURATION: Duration = Duration::from_millis(2500);

/// Default mock error message toggled by `F2`.
pub const MOCK_ERROR_MESSAGE: &str = "Authentication failed";

/// Mock error message shown after simulated failed `Enter` submissions.
pub const MOCK_WRONG_PASSWORD_MESSAGE: &str = "Wrong password";

/// Mock toast message displayed when submitting `"unlock"` in preview mode.
pub const MOCK_UNLOCKED_TOAST: &str = "Unlocked (preview)";

/// Maximum texture side accepted by Rune's interactive `ImageAtlas` / `Pixels` surface.
///
/// Headless `--out` PNG export still honors [`MAX_TARGET_RENDER_DIM`], whereas interactive
/// window buffers aspect-clamp to `<= MAX_INTERACTIVE_PIXELS_DIM`.
pub const MAX_INTERACTIVE_PIXELS_DIM: u32 = 8192;

/// Converts premultiplied RGBA8888 pixels (as returned by `tiny_skia::Pixmap::data`) into
/// straight-alpha RGBA8888 pixels suitable for `rune::Pixels::set` and PNG encoding.
///
/// Uses a fast pass-through for opaque pixels (`a == 255`), zeroes RGB for fully transparent
/// pixels (`a == 0`), and rounds translucent channels via `(c * 255 + a / 2) / a` clamped to 255.
#[must_use]
pub fn unpremultiply_rgba(premul: &[u8]) -> Vec<u8> {
    let mut out = premul.to_vec();
    for px in out.as_chunks_mut::<4>().0 {
        let a = px[3];
        if a == 255 {
            continue;
        }
        if a == 0 {
            px[0] = 0;
            px[1] = 0;
            px[2] = 0;
            continue;
        }
        let a32 = u32::from(a);
        let half = a32 / 2;
        px[0] = ((u32::from(px[0]) * 255 + half) / a32).min(255) as u8;
        px[1] = ((u32::from(px[1]) * 255 + half) / a32).min(255) as u8;
        px[2] = ((u32::from(px[2]) * 255 + half) / a32).min(255) as u8;
    }
    out
}

/// Clamps interactive preview pixel dimensions to `1..=MAX_INTERACTIVE_PIXELS_DIM` while
/// preserving aspect ratio when either axis exceeds [`MAX_INTERACTIVE_PIXELS_DIM`].
#[must_use]
pub fn aspect_clamp_interactive_dims(width: u32, height: u32) -> (u32, u32) {
    let w = width.max(1);
    let h = height.max(1);
    if w <= MAX_INTERACTIVE_PIXELS_DIM && h <= MAX_INTERACTIVE_PIXELS_DIM {
        return (w, h);
    }
    let max_dim = f64::from(MAX_INTERACTIVE_PIXELS_DIM);
    let scale = (max_dim / f64::from(w)).min(max_dim / f64::from(h));
    let next_w = ((f64::from(w) * scale).round() as u32).clamp(1, MAX_INTERACTIVE_PIXELS_DIM);
    let next_h = ((f64::from(h) * scale).round() as u32).clamp(1, MAX_INTERACTIVE_PIXELS_DIM);
    (next_w, next_h)
}

/// Converts a Rune layout rect `[x, y, width, height]` and HiDPI display scale into clamped
/// interactive `Pixels` dimensions, returning `None` for non-finite or `< 1.0` layout boxes.
#[must_use]
pub fn layout_rect_to_interactive_dims(rect: [f32; 4], scale: f32) -> Option<(u32, u32)> {
    let w = rect[2];
    let h = rect[3];
    if !w.is_finite() || !h.is_finite() || !scale.is_finite() || w < 1.0 || h < 1.0 || scale <= 0.0
    {
        return None;
    }
    let clamped_scale = f64::from(scale.clamp(1.0, 2.0));
    let raw_w = (f64::from(w) * clamped_scale).round();
    let raw_h = (f64::from(h) * clamped_scale).round();
    if !raw_w.is_finite() || !raw_h.is_finite() || raw_w < 1.0 || raw_h < 1.0 {
        return None;
    }
    let px_w = raw_w.min(f64::from(u32::MAX)) as u32;
    let px_h = raw_h.min(f64::from(u32::MAX)) as u32;
    Some(aspect_clamp_interactive_dims(px_w, px_h))
}

/// Computes the sleep duration until the next wall-clock minute boundary from the current second
/// (`0..=59`) and subsecond millisecond (`0..=999`), floored at `10ms` to avoid busy spinning.
#[must_use]
pub fn duration_until_next_minute_from(secs_into_min: u32, subsec_millis: u32) -> Duration {
    let clamped_secs = u64::from(secs_into_min.min(59));
    let clamped_ms = u64::from(subsec_millis.min(999));
    let elapsed_ms = clamped_secs * 1000 + clamped_ms;
    let remaining_ms = 60_000u64.saturating_sub(elapsed_ms).max(10);
    Duration::from_millis(remaining_ms)
}

/// Resolves the live Omarchy still wallpaper path, preferring `BackgroundPaths::live()`
/// (`$XDG_STATE_HOME/omarchy/current/background` with fallback to
/// `~/.config/omarchy/current/background`) and falling back to [`resolve_default_wallpaper_path`].
///
/// Video/animated wallpapers are filtered out so the renderer degrades cleanly to the theme
/// gradient fallback.
#[must_use]
pub fn resolve_live_wallpaper_path() -> Option<PathBuf> {
    BackgroundPaths::live()
        .resolve_current()
        .filter(|path| !is_video_path(path))
        .or_else(resolve_default_wallpaper_path)
}

/// Resolves the [`LockRuntimeConfig`] and active [`ShellTheme`] for a debug-lock session.
#[must_use]
pub fn load_debug_lock_runtime(opts: &DebugLockOptions) -> (ShellTheme, LockRuntimeConfig) {
    let shell_theme = ShellTheme::load(&opts.theme);
    let wallpaper_path = if opts.no_wallpaper {
        None
    } else if let Some(explicit) = &opts.wallpaper {
        Some(explicit.clone())
    } else {
        resolve_live_wallpaper_path()
    };
    let username = opts
        .username
        .clone()
        .unwrap_or_else(|| current_username().unwrap_or_else(|| "user".to_owned()));
    let config = LockRuntimeConfig {
        palette: LockThemePalette::from_shell_theme(&shell_theme),
        wallpaper_path,
        username,
    };
    (shell_theme, config)
}

/// Formats the current local clock strings matching [`runeshell_core::session_lock`].
#[must_use]
pub fn current_lock_clock_strings() -> (String, String) {
    let now = Local::now();
    (
        now.format("%H:%M").to_string(),
        now.format("%A, %B %-d").to_string(),
    )
}

/// Renders a single native lock screen frame via [`LockScreenRenderer::render_pixmap`] and writes
/// it as a PNG file to `out_path` without touching Wayland or PAM.
///
/// Returns the rendered `(width, height)` in pixels.
///
/// # Errors
/// Returns an error if the target dimensions are out of bounds, rendering fails, parent
/// directories cannot be created, or PNG encoding fails.
pub fn render_debug_lock_png(opts: &DebugLockOptions, out_path: &Path) -> Result<(u32, u32)> {
    let (_theme, config) = load_debug_lock_runtime(opts);
    let (time_text, date_text) = current_lock_clock_strings();
    let mut renderer = LockScreenRenderer::new(config.wallpaper_path.clone());
    render_debug_lock_png_with(&mut renderer, opts, &config, time_text, date_text, out_path)
}

fn render_debug_lock_png_with(
    renderer: &mut LockScreenRenderer,
    opts: &DebugLockOptions,
    config: &LockRuntimeConfig,
    time_text: String,
    date_text: String,
    out_path: &Path,
) -> Result<(u32, u32)> {
    if opts.width == 0
        || opts.height == 0
        || opts.width > MAX_TARGET_RENDER_DIM
        || opts.height > MAX_TARGET_RENDER_DIM
    {
        bail!(
            "invalid render dimensions {}x{} (must be 1..={MAX_TARGET_RENDER_DIM})",
            opts.width,
            opts.height
        );
    }

    let params = LockRenderParams {
        width: opts.width,
        height: opts.height,
        is_primary: !opts.secondary,
        time_text,
        date_text,
        username: config.username.clone(),
        password_dot_count: opts.bullets.min(MAX_PASSWORD_CHARS),
        caps_lock: opts.caps_lock,
        verifying: opts.authenticating,
        error_message: opts.error.clone(),
        palette: config.palette.clone(),
    };

    let pixmap = renderer.render_pixmap(&params).ok_or_else(|| {
        anyhow!(
            "failed to rasterize {}x{} lock screen frame",
            opts.width,
            opts.height
        )
    })?;

    if let Some(parent) = out_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create output directory `{}`", parent.display()))?;
    }

    let straight_rgba = unpremultiply_rgba(pixmap.data());
    image::save_buffer_with_format(
        out_path,
        &straight_rgba,
        pixmap.width(),
        pixmap.height(),
        image::ColorType::Rgba8,
        image::ImageFormat::Png,
    )
    .with_context(|| {
        format!(
            "failed to write lock screen PNG to `{}`",
            out_path.display()
        )
    })?;

    Ok((pixmap.width(), pixmap.height()))
}

/// Entrypoint for `runeshell debug-lock`: exports a single headless PNG when `--out` is set, or
/// opens an interactive floating Rune preview window without locking the desktop.
///
/// # Errors
/// Returns an error if PNG export fails or the Rune preview window exits with an error.
pub fn run_debug_lock(opts: DebugLockOptions) -> Result<()> {
    if let Some(out_path) = opts.out.clone() {
        let (w, h) = render_debug_lock_png(&opts, &out_path)?;
        println!(
            "Wrote {}x{} lock screen preview to {}",
            w,
            h,
            out_path.display()
        );
        return Ok(());
    }

    run_interactive_debug_lock(opts)
}

/// Result of handling a keyboard event in [`DebugLockModel`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DebugLockKeyOutcome {
    /// Key was not handled or caused no state change.
    Ignored,
    /// Lock screen visual parameters changed; re-render the pixmap.
    Repaint,
    /// Only overlay chrome (help hint or toast) changed; no pixmap re-render needed.
    UiOnlyChanged,
    /// User submitted a mock password; repaint `"Verifying..."` and schedule a 600ms mock auth.
    ScheduleMockAuth {
        generation: u64,
        is_unlock_keyword: bool,
    },
    /// User pressed `Esc` or `Ctrl+Q`; close the preview window cleanly.
    Quit,
}

/// Result of completing a scheduled 600ms mock authentication in [`DebugLockModel`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MockAuthCompletion {
    /// Stale or cancelled timer; ignore.
    Ignored,
    /// Auth finished with error or clean reset; re-render pixmap.
    Repaint,
    /// User typed `"unlock"`; re-render clean card and show temporary toast.
    UnlockedToast { toast_generation: u64 },
}

/// Pure, headless-testable state machine driving the interactive `debug-lock` preview.
#[derive(Debug, Clone)]
pub struct DebugLockModel {
    pub width: u32,
    pub height: u32,
    pub is_primary: bool,
    pub username: String,
    pub time_text: String,
    pub date_text: String,
    password_chars: Vec<char>,
    pub authenticating: bool,
    pub caps_lock: bool,
    pub error_message: Option<String>,
    pub palette: LockThemePalette,
    pub toast_message: Option<String>,
    pub show_hint: bool,
    mock_auth_generation: u64,
    mock_auth_next_fails: bool,
    toast_generation: u64,
}

impl DebugLockModel {
    /// Builds a new [`DebugLockModel`] from parsed CLI options, resolved runtime config, and
    /// initial formatted clock strings.
    #[must_use]
    pub fn new(
        opts: &DebugLockOptions,
        config: &LockRuntimeConfig,
        time_text: String,
        date_text: String,
    ) -> Self {
        let initial_bullets = opts.bullets.min(MAX_PASSWORD_CHARS);
        let (width, height) = aspect_clamp_interactive_dims(opts.width, opts.height);
        Self {
            width,
            height,
            is_primary: !opts.secondary,
            username: config.username.clone(),
            time_text,
            date_text,
            password_chars: vec!['*'; initial_bullets],
            authenticating: opts.authenticating,
            caps_lock: opts.caps_lock,
            error_message: opts.error.clone(),
            palette: config.palette.clone(),
            toast_message: None,
            show_hint: true,
            mock_auth_generation: 0,
            mock_auth_next_fails: true,
            toast_generation: 0,
        }
    }

    /// Returns the number of currently entered mock password bullets.
    #[must_use]
    pub fn bullet_count(&self) -> usize {
        self.password_chars.len()
    }

    /// Builds [`LockRenderParams`] matching the real native lock screen renderer.
    #[must_use]
    pub fn render_params(&self) -> LockRenderParams {
        LockRenderParams {
            width: self.width,
            height: self.height,
            is_primary: self.is_primary,
            time_text: self.time_text.clone(),
            date_text: self.date_text.clone(),
            username: self.username.clone(),
            password_dot_count: self.password_chars.len(),
            caps_lock: self.caps_lock,
            verifying: self.authenticating,
            error_message: self.error_message.clone(),
            palette: self.palette.clone(),
        }
    }

    /// Updates the rendered interactive pixel dimensions (aspect-clamped to
    /// [`MAX_INTERACTIVE_PIXELS_DIM`]). Returns `true` if dimensions changed.
    pub fn resize(&mut self, width: u32, height: u32) -> bool {
        let (clamped_w, clamped_h) = aspect_clamp_interactive_dims(width, height);
        if self.width == clamped_w && self.height == clamped_h {
            return false;
        }
        self.width = clamped_w;
        self.height = clamped_h;
        true
    }

    /// Updates clock strings. Returns `true` if either `time_text` or `date_text` changed.
    pub fn update_clock(&mut self, time_text: String, date_text: String) -> bool {
        if self.time_text == time_text && self.date_text == date_text {
            return false;
        }
        self.time_text = time_text;
        self.date_text = date_text;
        true
    }

    /// Applies an interactive preview key event.
    pub fn handle_key(&mut self, ev: &KeyEvent) -> DebugLockKeyOutcome {
        if ev.key == Key::Escape {
            return DebugLockKeyOutcome::Quit;
        }

        if is_shortcut_letter(ev, 'q') {
            return DebugLockKeyOutcome::Quit;
        }

        match &ev.key {
            Key::Function(1) => {
                self.authenticating = !self.authenticating;
                self.mock_auth_generation = self.mock_auth_generation.wrapping_add(1);
                if self.authenticating {
                    self.error_message = None;
                    self.toast_message = None;
                }
                DebugLockKeyOutcome::Repaint
            }
            Key::Function(2) => {
                self.toast_message = None;
                if self.error_message.is_some() {
                    self.error_message = None;
                } else {
                    if self.authenticating {
                        self.authenticating = false;
                        self.mock_auth_generation = self.mock_auth_generation.wrapping_add(1);
                    }
                    self.error_message = Some(MOCK_ERROR_MESSAGE.to_owned());
                }
                DebugLockKeyOutcome::Repaint
            }
            Key::Function(3) => {
                self.caps_lock = !self.caps_lock;
                DebugLockKeyOutcome::Repaint
            }
            Key::Function(4) => {
                self.show_hint = !self.show_hint;
                DebugLockKeyOutcome::UiOnlyChanged
            }
            _ if is_shortcut_letter(ev, 'u') => {
                if self.authenticating {
                    return DebugLockKeyOutcome::Ignored;
                }
                let had_password = !self.password_chars.is_empty();
                let had_error = self.error_message.is_some();
                let had_toast = self.toast_message.take().is_some();
                self.password_chars.clear();
                self.error_message = None;
                if had_password || had_error {
                    DebugLockKeyOutcome::Repaint
                } else if had_toast {
                    DebugLockKeyOutcome::UiOnlyChanged
                } else {
                    DebugLockKeyOutcome::Ignored
                }
            }
            Key::Backspace => {
                if self.authenticating {
                    return DebugLockKeyOutcome::Ignored;
                }
                let had_toast = self.toast_message.take().is_some();
                if self.password_chars.pop().is_some() {
                    DebugLockKeyOutcome::Repaint
                } else if had_toast {
                    DebugLockKeyOutcome::UiOnlyChanged
                } else {
                    DebugLockKeyOutcome::Ignored
                }
            }
            Key::Enter => {
                if self.authenticating || self.password_chars.is_empty() {
                    return DebugLockKeyOutcome::Ignored;
                }
                let submitted: String = self.password_chars.drain(..).collect();
                self.authenticating = true;
                self.error_message = None;
                self.toast_message = None;
                self.mock_auth_generation = self.mock_auth_generation.wrapping_add(1);
                DebugLockKeyOutcome::ScheduleMockAuth {
                    generation: self.mock_auth_generation,
                    is_unlock_keyword: submitted == "unlock",
                }
            }
            Key::Text(s) if !ev.mods.ctrl && !ev.mods.alt && !ev.mods.cmd && !ev.mods.logo => {
                if self.authenticating {
                    return DebugLockKeyOutcome::Ignored;
                }
                let mut pushed = false;
                for ch in s.chars() {
                    if ch == '\0' || ch.is_control() {
                        continue;
                    }
                    if self.password_chars.len() >= MAX_PASSWORD_CHARS {
                        break;
                    }
                    self.password_chars.push(ch);
                    pushed = true;
                }
                if pushed {
                    self.error_message = None;
                    self.toast_message = None;
                    DebugLockKeyOutcome::Repaint
                } else {
                    DebugLockKeyOutcome::Ignored
                }
            }
            _ => DebugLockKeyOutcome::Ignored,
        }
    }

    /// Completes an in-flight mock authentication when its 600ms timer fires.
    pub fn complete_mock_auth(
        &mut self,
        generation: u64,
        is_unlock_keyword: bool,
    ) -> MockAuthCompletion {
        if generation != self.mock_auth_generation || !self.authenticating {
            return MockAuthCompletion::Ignored;
        }
        self.authenticating = false;
        if is_unlock_keyword {
            self.password_chars.clear();
            self.error_message = None;
            self.toast_message = Some(MOCK_UNLOCKED_TOAST.to_owned());
            self.toast_generation = self.toast_generation.wrapping_add(1);
            MockAuthCompletion::UnlockedToast {
                toast_generation: self.toast_generation,
            }
        } else {
            if self.mock_auth_next_fails {
                self.error_message = Some(MOCK_WRONG_PASSWORD_MESSAGE.to_owned());
            } else {
                self.error_message = None;
            }
            self.mock_auth_next_fails = !self.mock_auth_next_fails;
            MockAuthCompletion::Repaint
        }
    }

    /// Dismisses the temporary `"Unlocked (preview)"` toast if its generation matches.
    pub fn expire_toast(&mut self, generation: u64) -> bool {
        if generation != self.toast_generation || self.toast_message.is_none() {
            return false;
        }
        self.toast_message = None;
        true
    }
}

fn is_shortcut_letter(ev: &KeyEvent, target: char) -> bool {
    let lower = target.to_ascii_lowercase();
    match &ev.key {
        Key::Command(c) if !ev.mods.alt => c.to_ascii_lowercase() == lower,
        Key::Text(s) if (ev.mods.ctrl || ev.mods.cmd) && !ev.mods.alt => {
            s.len() == 1
                && s.chars()
                    .next()
                    .is_some_and(|c| c.to_ascii_lowercase() == lower)
        }
        _ => false,
    }
}

// ================================================================================================
// Interactive Floating Rune Preview Window
// ================================================================================================

struct TimerState {
    stop: bool,
    pending_auth: Option<(Instant, u64, bool)>,
    pending_toast_clear: Option<(Instant, u64)>,
}

#[derive(Clone)]
struct DebugLockTimerHandle {
    shared: Arc<(Mutex<TimerState>, Condvar)>,
}

impl DebugLockTimerHandle {
    fn schedule_mock_auth(&self, generation: u64, is_unlock_keyword: bool) {
        let (lock, cvar) = &*self.shared;
        let mut guard = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.pending_auth = Some((
            Instant::now() + MOCK_AUTH_DELAY,
            generation,
            is_unlock_keyword,
        ));
        cvar.notify_one();
    }

    fn schedule_toast_clear(&self, generation: u64) {
        let (lock, cvar) = &*self.shared;
        let mut guard = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.pending_toast_clear = Some((Instant::now() + UNLOCKED_TOAST_DURATION, generation));
        cvar.notify_one();
    }
}

struct DebugLockTimerWorker {
    shared: Arc<(Mutex<TimerState>, Condvar)>,
    join_handle: Option<JoinHandle<()>>,
}

impl DebugLockTimerWorker {
    fn spawn(
        app_handle: AppHandle<DebugLockAppState>,
        initial_clock: (String, String),
    ) -> (Self, DebugLockTimerHandle) {
        let shared = Arc::new((
            Mutex::new(TimerState {
                stop: false,
                pending_auth: None,
                pending_toast_clear: None,
            }),
            Condvar::new(),
        ));
        let worker_shared = Arc::clone(&shared);
        let handle = DebugLockTimerHandle {
            shared: Arc::clone(&shared),
        };

        let join_handle = thread::Builder::new()
            .name("runeshell-debug-lock-timer".to_owned())
            .spawn(move || {
                let mut last_clock = initial_clock;
                let (lock, cvar) = &*worker_shared;
                let mut guard = lock
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);

                loop {
                    if guard.stop {
                        break;
                    }

                    let now_inst = Instant::now();
                    let fired_auth = guard
                        .pending_auth
                        .filter(|(deadline, _, _)| *deadline <= now_inst)
                        .and_then(|_| guard.pending_auth.take());
                    let fired_toast = guard
                        .pending_toast_clear
                        .filter(|(deadline, _)| *deadline <= now_inst)
                        .and_then(|_| guard.pending_toast_clear.take());

                    // Compute next wakeup deadline before releasing lock.
                    let now_local = Local::now();
                    let next_clock = (
                        now_local.format("%H:%M").to_string(),
                        now_local.format("%A, %B %-d").to_string(),
                    );
                    let clock_changed = next_clock != last_clock;
                    if clock_changed {
                        last_clock = next_clock.clone();
                    }

                    let mut wait_dur = duration_until_next_minute_from(
                        now_local.second(),
                        now_local.timestamp_subsec_millis(),
                    );
                    if let Some((deadline, _, _)) = guard.pending_auth {
                        wait_dur = wait_dur.min(deadline.saturating_duration_since(now_inst));
                    }
                    if let Some((deadline, _)) = guard.pending_toast_clear {
                        wait_dur = wait_dur.min(deadline.saturating_duration_since(now_inst));
                    }

                    if fired_auth.is_some() || fired_toast.is_some() || clock_changed {
                        drop(guard);
                        if let Some((_, auth_gen, is_unlock)) = fired_auth {
                            app_handle.update(move |state, _| {
                                state.on_mock_auth_complete(auth_gen, is_unlock);
                            });
                        }
                        if let Some((_, toast_gen)) = fired_toast {
                            app_handle.update(move |state, _| {
                                state.on_toast_expired(toast_gen);
                            });
                        }
                        if clock_changed {
                            app_handle.update(move |state, _| {
                                state.on_clock_changed(next_clock.0, next_clock.1);
                            });
                        }
                        guard = lock
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        continue;
                    }

                    let (next_guard, _) = cvar
                        .wait_timeout(guard, wait_dur)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    guard = next_guard;
                }
            })
            .ok();

        (
            Self {
                shared,
                join_handle,
            },
            handle,
        )
    }
}

impl Drop for DebugLockTimerWorker {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.shared;
        {
            let mut guard = lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.stop = true;
            cvar.notify_one();
        }
        if let Some(jh) = self.join_handle.take() {
            let _ = jh.join();
        }
    }
}

struct DebugLockAppState {
    model: DebugLockModel,
    renderer: LockScreenRenderer,
    pixels: Pixels,
    theme: ShellTheme,
    timer: DebugLockTimerHandle,
}

impl DebugLockAppState {
    fn redraw_lock_frame(&mut self) {
        let params = self.model.render_params();
        if let Some(pixmap) = self.renderer.render_pixmap(&params) {
            self.pixels.set(
                pixmap.width(),
                pixmap.height(),
                unpremultiply_rgba(pixmap.data()),
            );
        }
    }

    fn on_clock_changed(&mut self, time_text: String, date_text: String) {
        if self.model.update_clock(time_text, date_text) {
            self.redraw_lock_frame();
        }
    }

    fn on_mock_auth_complete(&mut self, generation: u64, is_unlock_keyword: bool) {
        match self.model.complete_mock_auth(generation, is_unlock_keyword) {
            MockAuthCompletion::Ignored => {}
            MockAuthCompletion::Repaint => {
                self.redraw_lock_frame();
            }
            MockAuthCompletion::UnlockedToast { toast_generation } => {
                self.redraw_lock_frame();
                self.timer.schedule_toast_clear(toast_generation);
            }
        }
    }

    fn on_toast_expired(&mut self, generation: u64) {
        let _ = self.model.expire_toast(generation);
    }
}

fn run_interactive_debug_lock(opts: DebugLockOptions) -> Result<()> {
    rune::set_app_id(APP_ID);

    let (theme, config) = load_debug_lock_runtime(&opts);
    let (time_text, date_text) = current_lock_clock_strings();
    let initial_clock = (time_text.clone(), date_text.clone());

    let model = DebugLockModel::new(&opts, &config, time_text, date_text);
    let initial_window_size = (model.width as f32, model.height as f32);
    let mut renderer = LockScreenRenderer::new(config.wallpaper_path.clone());
    let pixels = Pixels::new();
    let initial_params = model.render_params();
    if let Some(pixmap) = renderer.render_pixmap(&initial_params) {
        pixels.set(
            pixmap.width(),
            pixmap.height(),
            unpremultiply_rgba(pixmap.data()),
        );
    }

    let fonts = shell_fonts();
    let app = App::new(AppSpec {
        fonts: strata_kit::fonts::FONTS,
        families: fonts.app_families(),
        min_size: Some((480.0, 320.0)),
        on_key: Some(on_debug_lock_key),
        ..AppSpec::new(
            "RuneShell Lock Screen (Debug Preview)",
            initial_window_size,
            unused_init,
            render_debug_lock_view,
        )
    })
    .float_on_open()
    .args(std::iter::empty::<String>());

    let handle = app.handle();
    let (_timer_worker, timer_handle) = DebugLockTimerWorker::spawn(handle, initial_clock);

    let app = app.init(move || DebugLockAppState {
        model,
        renderer,
        pixels,
        theme,
        timer: timer_handle,
    });

    let result = app.try_run();
    result.map_err(|err| anyhow!("debug-lock preview window exited with error: {err}"))
}

fn render_debug_lock_view(state: &DebugLockAppState, _cx: &mut Cx<DebugLockAppState>) -> El {
    let kit = &state.theme.look.kit;
    let mut overlay = col()
        .key("debug-lock-overlay")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .padding(14.0)
        .items_center();

    if let Some(toast) = &state.model.toast_message {
        overlay = overlay.child(
            el().key("debug-lock-toast")
                .px(14.0)
                .py(7.0)
                .radius(state.theme.look.round(8.0))
                .fill(kit.alpha(kit.c.bg_base, 0.90))
                .border(1.5, kit.c.bg_accent)
                .child(
                    text(toast)
                        .font(kit.ty.small_medium)
                        .color(kit.c.text_strong),
                ),
        );
    }

    overlay = overlay.child(spacer());

    if state.model.show_hint {
        let mut status_parts = vec!["DEBUG PREVIEW (desktop unlocked)".to_owned()];
        if state.model.authenticating {
            status_parts.push("AUTH".to_owned());
        }
        if state.model.caps_lock {
            status_parts.push("CAPS".to_owned());
        }
        if state.model.error_message.is_some() {
            status_parts.push("ERROR".to_owned());
        }
        let hint_line = format!(
            "{}  •  Type / \"unlock\" + Enter  •  Ctrl+U Clear  •  F1 Auth  •  F2 Error  •  F3 Caps  •  F4 Hint  •  Esc / Ctrl+Q Close",
            status_parts.join(" • ")
        );
        overlay = overlay.child(
            row()
                .key("debug-lock-hint-slot")
                .w_full()
                .min_w(0.0)
                .justify_center()
                .child(
                    row()
                        .key("debug-lock-hint")
                        .shrink()
                        .min_w(0.0)
                        .px(12.0)
                        .py(6.0)
                        .radius(state.theme.look.round(8.0))
                        .fill(kit.alpha(kit.c.bg_base, 0.78))
                        .border(1.0, kit.alpha(kit.c.border_muted, 0.75))
                        .child(
                            text(hint_line)
                                .font(kit.ty.small)
                                .color(kit.c.text_muted)
                                .truncate()
                                .min_w(0.0),
                        ),
                ),
        );
    }

    el().key("debug-lock-root")
        .w_full()
        .h_full()
        .fill(kit.c.bg_deep)
        .child(
            el().key("debug-lock-frame")
                .absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .pixels_fit(&state.pixels, SurfaceFit::Fill)
                .on_layout_tx(
                    |state: &mut DebugLockAppState, rect: [f32; 4], tx: &mut Tx| {
                        tx.live_only();
                        if let Some((next_w, next_h)) =
                            layout_rect_to_interactive_dims(rect, tx.scale())
                            && state.model.resize(next_w, next_h)
                        {
                            state.redraw_lock_frame();
                        }
                    },
                ),
        )
        .child(overlay)
}

fn on_debug_lock_key(state: &mut DebugLockAppState, key: &KeyEvent, tx: &mut Tx) -> bool {
    match state.model.handle_key(key) {
        DebugLockKeyOutcome::Ignored => false,
        DebugLockKeyOutcome::Repaint => {
            state.redraw_lock_frame();
            true
        }
        DebugLockKeyOutcome::UiOnlyChanged => true,
        DebugLockKeyOutcome::ScheduleMockAuth {
            generation,
            is_unlock_keyword,
        } => {
            state.redraw_lock_frame();
            state
                .timer
                .schedule_mock_auth(generation, is_unlock_keyword);
            true
        }
        DebugLockKeyOutcome::Quit => {
            tx.quit();
            true
        }
    }
}

fn unused_init() -> DebugLockAppState {
    unreachable!("DebugLockAppState is initialized via App::init")
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::Mods;
    use runeshell_services::ThemeSource;
    use tempfile::TempDir;

    fn key(k: Key) -> KeyEvent {
        KeyEvent {
            key: k,
            mods: Mods::default(),
        }
    }

    fn ctrl_key(k: Key) -> KeyEvent {
        KeyEvent {
            key: k,
            mods: Mods {
                ctrl: true,
                cmd: true,
                ..Mods::default()
            },
        }
    }

    fn test_model(opts: &DebugLockOptions) -> DebugLockModel {
        let cfg = LockRuntimeConfig {
            palette: LockThemePalette::dark_fallback(),
            wallpaper_path: None,
            username: "tester".to_owned(),
        };
        DebugLockModel::new(
            opts,
            &cfg,
            "14:32".to_owned(),
            "Monday, December 7".to_owned(),
        )
    }

    #[test]
    fn render_debug_lock_png_writes_valid_non_empty_png_offline() {
        let tmp = TempDir::new().expect("create TempDir");
        let out_path = tmp.path().join("nested/lock-preview.png");

        let opts = DebugLockOptions {
            width: 640,
            height: 360,
            bullets: 6,
            error: Some("Authentication failed".to_owned()),
            authenticating: false,
            caps_lock: true,
            out: Some(out_path.clone()),
            theme: ThemeSource::Bundled {
                id: "tokyo-night".to_owned(),
            },
            wallpaper: None,
            no_wallpaper: true,
            secondary: false,
            username: Some("preview-user".to_owned()),
        };

        let (w, h) = render_debug_lock_png(&opts, &out_path).expect("render PNG offline");
        assert_eq!((w, h), (640, 360));
        assert!(out_path.is_file(), "PNG file must be created");

        let raw_bytes = fs::read(&out_path).expect("read PNG bytes");
        assert!(raw_bytes.len() > 100, "PNG should be non-empty");
        assert_eq!(
            &raw_bytes[..8],
            &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A],
            "output must carry a valid PNG signature"
        );

        let decoded = image::open(&out_path)
            .expect("decode rendered PNG")
            .to_rgba8();
        assert_eq!(decoded.dimensions(), (640, 360));

        // Verify the rendered image has real visual contrast (not a blank/solid buffer).
        let first_px = decoded.get_pixel(0, 0).0;
        let has_variation = decoded.pixels().any(|p| p.0 != first_px);
        assert!(
            has_variation,
            "rendered lock screen must contain clock/card content"
        );
    }

    #[test]
    fn render_debug_lock_png_supports_custom_wallpaper_and_authenticating_and_secondary() {
        let tmp = TempDir::new().expect("create TempDir");
        let wp_path = tmp.path().join("wallpaper.png");
        let mut wp = image::RgbaImage::new(64, 36);
        for (x, y, px) in wp.enumerate_pixels_mut() {
            *px = image::Rgba([(x * 4) as u8, (y * 7) as u8, 180, 255]);
        }
        wp.save(&wp_path).expect("save synthetic wallpaper");

        let out_auth = tmp.path().join("auth.png");
        let auth_opts = DebugLockOptions {
            width: 480,
            height: 270,
            authenticating: true,
            wallpaper: Some(wp_path.clone()),
            theme: ThemeSource::Bundled {
                id: "tokyo-night".to_owned(),
            },
            ..DebugLockOptions::default()
        };
        let (w1, h1) = render_debug_lock_png(&auth_opts, &out_auth).expect("render auth PNG");
        assert_eq!((w1, h1), (480, 270));
        assert!(out_auth.is_file());

        let out_secondary = tmp.path().join("secondary.png");
        let secondary_opts = DebugLockOptions {
            width: 480,
            height: 270,
            secondary: true,
            wallpaper: Some(wp_path),
            theme: ThemeSource::Bundled {
                id: "tokyo-night".to_owned(),
            },
            ..DebugLockOptions::default()
        };
        let (w2, h2) =
            render_debug_lock_png(&secondary_opts, &out_secondary).expect("render secondary PNG");
        assert_eq!((w2, h2), (480, 270));

        let img_auth = image::open(&out_auth).expect("decode auth").to_rgba8();
        let img_sec = image::open(&out_secondary)
            .expect("decode secondary")
            .to_rgba8();
        assert_ne!(
            img_auth.as_raw(),
            img_sec.as_raw(),
            "primary auth card and secondary clock-only frames must differ"
        );
    }

    #[test]
    fn debug_lock_model_typing_backspace_ctrl_u_and_mock_auth_cycle() {
        let mut model = test_model(&DebugLockOptions::default());
        assert_eq!(model.bullet_count(), 0);

        // Typing characters adds bullets.
        assert_eq!(
            model.handle_key(&key(Key::Text("a".to_owned()))),
            DebugLockKeyOutcome::Repaint
        );
        assert_eq!(
            model.handle_key(&key(Key::Text("b".to_owned()))),
            DebugLockKeyOutcome::Repaint
        );
        assert_eq!(
            model.handle_key(&key(Key::Text("c".to_owned()))),
            DebugLockKeyOutcome::Repaint
        );
        assert_eq!(model.bullet_count(), 3);

        // Backspace removes one bullet.
        assert_eq!(
            model.handle_key(&key(Key::Backspace)),
            DebugLockKeyOutcome::Repaint
        );
        assert_eq!(model.bullet_count(), 2);

        // Enter starts mock auth (non-"unlock" -> first failure is "Wrong password").
        let outcome = model.handle_key(&key(Key::Enter));
        let DebugLockKeyOutcome::ScheduleMockAuth {
            generation: gen1,
            is_unlock_keyword: false,
        } = outcome
        else {
            panic!("expected ScheduleMockAuth, got {outcome:?}");
        };
        assert!(model.authenticating);
        assert_eq!(model.bullet_count(), 0);

        // Typing while authenticating is ignored.
        assert_eq!(
            model.handle_key(&key(Key::Text("z".to_owned()))),
            DebugLockKeyOutcome::Ignored
        );

        assert_eq!(
            model.complete_mock_auth(gen1, false),
            MockAuthCompletion::Repaint
        );
        assert!(!model.authenticating);
        assert_eq!(
            model.error_message.as_deref(),
            Some(MOCK_WRONG_PASSWORD_MESSAGE)
        );

        // Second non-"unlock" submit toggles to clean reset.
        assert_eq!(
            model.handle_key(&key(Key::Text("x".to_owned()))),
            DebugLockKeyOutcome::Repaint
        );
        assert_eq!(model.error_message, None);
        let DebugLockKeyOutcome::ScheduleMockAuth {
            generation: gen2,
            is_unlock_keyword: false,
        } = model.handle_key(&key(Key::Enter))
        else {
            panic!("expected second ScheduleMockAuth");
        };
        assert_eq!(
            model.complete_mock_auth(gen2, false),
            MockAuthCompletion::Repaint
        );
        assert!(!model.authenticating);
        assert_eq!(model.error_message, None);

        // Submitting "unlock" shows mock "Unlocked (preview)" toast and clean reset.
        for ch in "unlock".chars() {
            assert_eq!(
                model.handle_key(&key(Key::Text(ch.to_string()))),
                DebugLockKeyOutcome::Repaint
            );
        }
        let DebugLockKeyOutcome::ScheduleMockAuth {
            generation: gen3,
            is_unlock_keyword: true,
        } = model.handle_key(&key(Key::Enter))
        else {
            panic!("expected unlock ScheduleMockAuth");
        };
        let MockAuthCompletion::UnlockedToast { toast_generation } =
            model.complete_mock_auth(gen3, true)
        else {
            panic!("expected UnlockedToast");
        };
        assert!(!model.authenticating);
        assert_eq!(model.toast_message.as_deref(), Some(MOCK_UNLOCKED_TOAST));
        assert!(model.expire_toast(toast_generation));
        assert_eq!(model.toast_message, None);

        // Ctrl+U clears entered password bullets (both Command('u') and Text("u")+ctrl).
        let _ = model.handle_key(&key(Key::Text("pw".to_owned())));
        assert_eq!(model.bullet_count(), 2);
        assert_eq!(
            model.handle_key(&ctrl_key(Key::Command('u'))),
            DebugLockKeyOutcome::Repaint
        );
        assert_eq!(model.bullet_count(), 0);
    }

    #[test]
    fn debug_lock_model_hotkeys_f1_f2_f3_f4_esc_and_ctrl_q() {
        let mut model = test_model(&DebugLockOptions::default());

        // F1 toggles authenticating.
        assert_eq!(
            model.handle_key(&key(Key::Function(1))),
            DebugLockKeyOutcome::Repaint
        );
        assert!(model.authenticating);
        assert_eq!(
            model.handle_key(&key(Key::Function(1))),
            DebugLockKeyOutcome::Repaint
        );
        assert!(!model.authenticating);

        // F2 toggles mock error message ("Authentication failed").
        assert_eq!(
            model.handle_key(&key(Key::Function(2))),
            DebugLockKeyOutcome::Repaint
        );
        assert_eq!(model.error_message.as_deref(), Some(MOCK_ERROR_MESSAGE));
        assert_eq!(
            model.handle_key(&key(Key::Function(2))),
            DebugLockKeyOutcome::Repaint
        );
        assert_eq!(model.error_message, None);

        // F3 toggles caps_lock.
        assert_eq!(
            model.handle_key(&key(Key::Function(3))),
            DebugLockKeyOutcome::Repaint
        );
        assert!(model.caps_lock);
        assert_eq!(
            model.handle_key(&key(Key::Function(3))),
            DebugLockKeyOutcome::Repaint
        );
        assert!(!model.caps_lock);

        // F4 toggles help hint without pixmap repaint.
        assert!(model.show_hint);
        assert_eq!(
            model.handle_key(&key(Key::Function(4))),
            DebugLockKeyOutcome::UiOnlyChanged
        );
        assert!(!model.show_hint);

        // Esc and Ctrl+Q quit cleanly.
        assert_eq!(
            model.handle_key(&key(Key::Escape)),
            DebugLockKeyOutcome::Quit
        );
        assert_eq!(
            model.handle_key(&ctrl_key(Key::Command('q'))),
            DebugLockKeyOutcome::Quit
        );
        assert_eq!(
            model.handle_key(&ctrl_key(Key::Text("q".to_owned()))),
            DebugLockKeyOutcome::Quit
        );
    }

    #[test]
    fn debug_lock_model_enforces_password_cap_and_stale_auth_cancellation() {
        let opts = DebugLockOptions {
            bullets: MAX_PASSWORD_CHARS,
            ..DebugLockOptions::default()
        };
        let mut model = test_model(&opts);
        assert_eq!(model.bullet_count(), MAX_PASSWORD_CHARS);
        assert_eq!(
            model.handle_key(&key(Key::Text("x".to_owned()))),
            DebugLockKeyOutcome::Ignored
        );

        // Start mock auth, cancel via F1, ensure stale completion is ignored.
        let DebugLockKeyOutcome::ScheduleMockAuth { generation, .. } =
            model.handle_key(&key(Key::Enter))
        else {
            panic!("expected ScheduleMockAuth");
        };
        assert_eq!(
            model.handle_key(&key(Key::Function(1))),
            DebugLockKeyOutcome::Repaint
        );
        assert!(!model.authenticating);
        assert_eq!(
            model.complete_mock_auth(generation, false),
            MockAuthCompletion::Ignored
        );
    }

    #[test]
    fn unpremultiply_rgba_handles_opaque_transparent_translucent_and_clamped_channels() {
        let input = [
            // Opaque pixel (fast path, unchanged).
            12, 34, 56, 255, // Fully transparent pixel with non-zero RGB (must zero RGB).
            200, 150, 100, 0, // 50% translucent pixel: (64 * 255 + 64) / 128 = 128.
            64, 32, 128, 128,
            // Invalid over-bright premultiplied channel (c > a) must clamp cleanly to 255.
            250, 1, 0, 10,
        ];

        let out = unpremultiply_rgba(&input);
        assert_eq!(
            out,
            vec![
                12, 34, 56, 255, // opaque
                0, 0, 0, 0, // transparent
                128, 64, 255, 128, // 50% translucent
                255, 26, 0, 10, // clamped + rounded: (1*255 + 5)/10 = 26
            ]
        );
    }

    #[test]
    fn aspect_clamp_interactive_dims_and_layout_rect_guards_bounds_and_degenerate_rects() {
        // Under cap: preserved verbatim.
        assert_eq!(aspect_clamp_interactive_dims(1920, 1080), (1920, 1080));
        assert_eq!(aspect_clamp_interactive_dims(8192, 8192), (8192, 8192));
        assert_eq!(aspect_clamp_interactive_dims(0, 0), (1, 1));

        // Over 8192 cap: aspect-clamped down to <= 8192.
        assert_eq!(aspect_clamp_interactive_dims(16_384, 8192), (8192, 4096));
        assert_eq!(aspect_clamp_interactive_dims(4096, 16_384), (2048, 8192));

        // Model also applies the interactive 8192 cap on init and resize.
        let mut model = test_model(&DebugLockOptions {
            width: 12_000,
            height: 6000,
            ..DebugLockOptions::default()
        });
        assert_eq!((model.width, model.height), (8192, 4096));
        assert!(!model.resize(12_000, 6000));
        assert!(model.resize(1000, 500));
        assert_eq!((model.width, model.height), (1000, 500));

        // Degenerate or non-finite layout rects/scales are rejected cleanly.
        assert_eq!(
            layout_rect_to_interactive_dims([0.0, 0.0, 0.0, 720.0], 1.0),
            None
        );
        assert_eq!(
            layout_rect_to_interactive_dims([0.0, 0.0, 1280.0, 0.5], 1.0),
            None
        );
        assert_eq!(
            layout_rect_to_interactive_dims([0.0, 0.0, f32::NAN, 720.0], 1.0),
            None
        );
        assert_eq!(
            layout_rect_to_interactive_dims([0.0, 0.0, 1280.0, f32::INFINITY], 1.0),
            None
        );
        assert_eq!(
            layout_rect_to_interactive_dims([0.0, 0.0, 1280.0, 720.0], 0.0),
            None
        );
        assert_eq!(
            layout_rect_to_interactive_dims([0.0, 0.0, 1280.0, 720.0], f32::NAN),
            None
        );

        // Valid HiDPI layout rects scale and clamp to <= 8192.
        assert_eq!(
            layout_rect_to_interactive_dims([0.0, 0.0, 1280.0, 720.0], 2.0),
            Some((2560, 1440))
        );
        assert_eq!(
            layout_rect_to_interactive_dims([0.0, 0.0, 6000.0, 3000.0], 2.0),
            Some((8192, 4096))
        );
    }

    #[test]
    fn duration_until_next_minute_from_aligns_to_minute_boundary_with_floor() {
        assert_eq!(
            duration_until_next_minute_from(0, 0),
            Duration::from_millis(60_000)
        );
        assert_eq!(
            duration_until_next_minute_from(30, 250),
            Duration::from_millis(29_750)
        );
        assert_eq!(
            duration_until_next_minute_from(59, 995),
            Duration::from_millis(10)
        );
        // Leap-second / out-of-range values clamp safely.
        assert_eq!(
            duration_until_next_minute_from(60, 1500),
            Duration::from_millis(10)
        );
    }

    #[test]
    fn debug_lock_view_narrow_window_truncates_hint_and_resize_uses_live_only() {
        let opts = DebugLockOptions {
            width: 480,
            height: 320,
            authenticating: true,
            caps_lock: true,
            error: Some("Authentication failed".to_owned()),
            no_wallpaper: true,
            ..DebugLockOptions::default()
        };
        let theme = ShellTheme::load_from_dir(
            &ThemeSource::Bundled {
                id: "tokyo-night".to_owned(),
            },
            Path::new("/nonexistent-omarchy-dir"),
        );
        let cfg = LockRuntimeConfig {
            palette: LockThemePalette::from_shell_theme(&theme),
            wallpaper_path: None,
            username: "tester".to_owned(),
        };
        let model = DebugLockModel::new(
            &opts,
            &cfg,
            "14:32".to_owned(),
            "Monday, December 7".to_owned(),
        );
        let timer = DebugLockTimerHandle {
            shared: Arc::new((
                Mutex::new(TimerState {
                    stop: false,
                    pending_auth: None,
                    pending_toast_clear: None,
                }),
                Condvar::new(),
            )),
        };
        let state = DebugLockAppState {
            model,
            renderer: LockScreenRenderer::deterministic(None),
            pixels: Pixels::new(),
            theme,
            timer,
        };

        let mut rt = rune::Runtime::new(
            state,
            render_debug_lock_view,
            (480.0, 320.0),
            rune::Env::new(true, 1.0),
        );
        rt.frame(0.0);

        let (hint_rect, _) = rt
            .presented("debug-lock-hint")
            .expect("debug-lock-hint must be laid out");
        assert!(
            hint_rect[0] >= 0.0,
            "hint pill left edge must stay inside viewport: {hint_rect:?}"
        );
        assert!(
            hint_rect[0] + hint_rect[2] <= 480.5,
            "hint pill must not overflow narrow 480px window: {hint_rect:?}"
        );

        // Simulate 60fps drag-resize steps and verify `on_layout_tx` updates model dimensions via
        // `tx.live_only()` without tripping layout-feedback echoes or stale-view warnings.
        for (idx, (w, h)) in [
            (520.0, 340.0),
            (600.0, 380.0),
            (640.0, 400.0),
            (700.0, 420.0),
            (760.0, 440.0),
        ]
        .into_iter()
        .enumerate()
        {
            rt.set_viewport((w, h), 1.0);
            rt.frame(0.016 * (idx + 1) as f64);
        }
        // Flush the final layout-observer callback queued during the last resize frame.
        rt.frame(0.5);
        assert_eq!((rt.state.model.width, rt.state.model.height), (760, 440));
        assert!(
            rt.live_only_warnings().is_empty(),
            "on_layout_tx live_only() should emit zero stale-view warnings: {:?}",
            rt.live_only_warnings()
        );
    }
}
