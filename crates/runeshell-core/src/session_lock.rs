//! Native Wayland `ext-session-lock-v1` + Linux-PAM session locker (`runeshell.lock`).
//!
//! Replaces any external locker (`hyprlock`) with an in-process Wayland session locker that:
//! - Implements the `omarchy-system-sleep-lock` readiness contract (`"secure": true` ONLY after
//!   the compositor emits `ext_session_lock_v1::Event::Locked` AND every connected output's
//!   `ext_session_lock_surface_v1` has committed a rendered buffer).
//! - Renders crisp, theme-matched Omarchy/Strata lock surfaces via `tiny-skia` + `swash` +
//!   `image` onto `wl_shm` (`Xrgb8888`) buffers (zero `unsafe` code).
//! - Runs PAM authentication on a dedicated worker thread with automatic secret zeroization via
//!   [`SecretBuffer`] so the Wayland event loop stays 100% responsive.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs::File;
use std::io::{Seek, SeekFrom, Write};
use std::os::fd::AsFd;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use calloop::channel::{self, Sender};
use calloop::timer::{TimeoutAction, Timer};
use calloop::{EventLoop, LoopHandle, RegistrationToken};
use calloop_wayland_source::WaylandSource;
use chrono::Local;
use image::{GenericImageView, ImageReader, Limits as ImageLimits};
use runeshell_services::{
    PamAuthResult, PamAuthenticator, SecretBuffer, ShellTheme, SystemPamAuthenticator,
    current_username, zeroize_bytes,
};
use rustix::fs::{MemfdFlags, memfd_create};
use serde::{Deserialize, Serialize};
use startmenu_omarchy::SessionInfo;
use startmenu_style::HyprlandBorder;
use swash::scale::{Render, ScaleContext, Source, StrikeWith};
use swash::zeno::Format;
use swash::{FontRef, Metrics};
use tiny_skia::{
    Color as SkiaColor, FillRule, GradientStop, LineCap, LineJoin, LinearGradient, Paint,
    Path as SkiaPath, PathBuilder, Pixmap, Point, SpreadMode, Stroke, Transform,
};
use wayland_client::protocol::wl_buffer::{self, WlBuffer};
use wayland_client::protocol::wl_callback::{self, WlCallback};
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_keyboard::{self, KeyState, KeymapFormat, WlKeyboard};
use wayland_client::protocol::wl_output::{self, WlOutput};
use wayland_client::protocol::wl_pointer::{self, WlPointer};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::{self, Capability, WlSeat};
use wayland_client::protocol::wl_shm::{self, WlShm};
use wayland_client::protocol::wl_shm_pool::WlShmPool;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::ext::session_lock::v1::client::ext_session_lock_manager_v1::ExtSessionLockManagerV1;
use wayland_protocols::ext::session_lock::v1::client::ext_session_lock_surface_v1::{
    self, ExtSessionLockSurfaceV1,
};
use wayland_protocols::ext::session_lock::v1::client::ext_session_lock_v1::{
    self, ExtSessionLockV1,
};
use xkbcommon::xkb;

/// Maximum number of password characters accepted in a single entry attempt.
pub const MAX_PASSWORD_CHARS: usize = 256;

/// Maximum masked password dots rendered in the auth card before capping display count.
pub const MAX_DISPLAYED_PASSWORD_DOTS: usize = 32;

/// Lifecycle phase of the native session locker state machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LockPhase {
    /// Session is unlocked and no lock request is active.
    Unlocked,
    /// Lock has been requested; awaiting compositor `ext_session_lock_v1::Event::Locked`.
    Requesting,
    /// Compositor confirmed lock, awaiting first buffer commit on every connected output.
    LockedPendingSurfaces,
    /// Compositor confirmed lock AND all connected outputs have committed rendered frames.
    LockedSecure,
    /// PAM authentication worker is actively verifying submitted credentials.
    Verifying,
    /// Last authentication attempt failed (wrong password, faillock lockout, or PAM error).
    Failed { message: String, retry_count: u32 },
    /// Lock attempt failed (e.g. compositor denied lock via `Finished` before `Locked`).
    Error(String),
}

/// Per-output surface readiness record tracked by [`LockStateMachine`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockOutputRecord {
    pub output_id: u32,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub committed: bool,
    pub focused: bool,
}

/// JSON payload returned by `omarchy-shell lock status` (compatible with `omarchy-system-sleep-lock`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockStatusSnapshot {
    pub locked: bool,
    pub secure: bool,
    pub requested: bool,
    pub authenticating: bool,
    pub error: Option<String>,
    pub surfaces: Vec<LockOutputRecord>,
    #[serde(rename = "sessionLocked")]
    pub session_locked: bool,
    #[serde(rename = "passwordPam")]
    pub password_pam: bool,
    #[serde(rename = "failedAttempts")]
    pub failed_attempts: u32,
    #[serde(rename = "lastEvent")]
    pub last_event: String,
}

/// Result of calling [`LockStateMachine::request_lock`] / [`NativeSessionLocker::lock`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockRequestReply {
    /// New lock transition started.
    Started,
    /// Session was already locked or locking (idempotent).
    AlreadyLocked,
    /// PAM password configuration is unavailable (`"missing-pam"`).
    MissingPam,
    /// Lock startup failed before acquiring the Wayland session lock (`"failed"`).
    Failed,
}

impl LockRequestReply {
    /// Wire reply string expected by `omarchy-system-sleep-lock` and `omarchy-system-lock`.
    #[must_use]
    pub const fn as_ipc_str(self) -> &'static str {
        match self {
            Self::Started | Self::AlreadyLocked => "ok",
            Self::MissingPam => "missing-pam",
            Self::Failed => "failed",
        }
    }
}

/// High-level action resulting from applying a [`PamAuthResult`] to [`LockStateMachine`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockAuthOutcome {
    /// State machine was not verifying; result ignored.
    Ignored,
    /// Authentication succeeded; caller MUST send `ext_session_lock_v1::unlock_and_destroy`.
    Unlock,
    /// Credentials were denied; stay locked and show failure feedback.
    Failed,
    /// Account is locked out (e.g. `pam_faillock`); stay locked and show lockout message.
    LockedOut,
    /// PAM returned an internal error; stay locked and show error message.
    Error,
}

/// Pure, headless-testable session lock state machine.
///
/// Guarantees that [`Self::is_secure`] never returns `true` until BOTH:
/// 1. `on_compositor_locked()` has been called (`ext_session_lock_v1::Event::Locked`), AND
/// 2. every known output has committed a rendered lock surface buffer via
///    `on_surface_committed(output_id)` (with at least one output present).
pub struct LockStateMachine {
    phase: LockPhase,
    compositor_locked: bool,
    outputs: BTreeMap<u32, LockOutputRecord>,
    focused_output_id: Option<u32>,
    password: SecretBuffer,
    caps_lock: bool,
    pam_configured: bool,
    failed_attempts: u32,
    last_event: String,
    wake_count: u64,
}

impl LockStateMachine {
    /// Creates a new unlocked [`LockStateMachine`].
    #[must_use]
    pub fn new(pam_configured: bool) -> Self {
        Self {
            phase: LockPhase::Unlocked,
            compositor_locked: false,
            outputs: BTreeMap::new(),
            focused_output_id: None,
            password: SecretBuffer::new(),
            caps_lock: false,
            pam_configured,
            failed_attempts: 0,
            last_event: "init".to_owned(),
            wake_count: 0,
        }
    }

    /// Returns the current [`LockPhase`].
    #[must_use]
    pub const fn phase(&self) -> &LockPhase {
        &self.phase
    }

    /// Updates whether PAM password authentication is configured on the host.
    pub fn set_pam_configured(&mut self, configured: bool) {
        self.pam_configured = configured;
    }

    /// Returns `true` whenever a lock is requested or active (matches `lock isLocked`).
    #[must_use]
    pub const fn is_locked(&self) -> bool {
        matches!(
            self.phase,
            LockPhase::Requesting
                | LockPhase::LockedPendingSurfaces
                | LockPhase::LockedSecure
                | LockPhase::Verifying
                | LockPhase::Failed { .. }
        )
    }

    /// Returns `true` ONLY when compositor `Event::Locked` has been received AND every known
    /// output has committed at least one rendered lock surface buffer.
    #[must_use]
    pub fn is_secure(&self) -> bool {
        self.compositor_locked
            && matches!(
                self.phase,
                LockPhase::LockedSecure | LockPhase::Verifying | LockPhase::Failed { .. }
            )
            && !self.outputs.is_empty()
            && self.outputs.values().all(|o| o.committed)
    }

    /// Returns `true` when PAM authentication is currently in flight.
    #[must_use]
    pub const fn is_authenticating(&self) -> bool {
        matches!(self.phase, LockPhase::Verifying)
    }

    /// Returns the number of entered password characters (for rendering masked dots).
    #[must_use]
    pub fn password_char_count(&self) -> usize {
        self.password.char_count()
    }

    /// Returns whether Caps Lock is currently active.
    #[must_use]
    pub const fn caps_lock(&self) -> bool {
        self.caps_lock
    }

    /// Returns the number of consecutive failed auth attempts during this lock session.
    #[must_use]
    pub const fn failed_attempts(&self) -> u32 {
        self.failed_attempts
    }

    /// Returns the currently displayed error/lockout message, if any.
    #[must_use]
    pub fn error_message(&self) -> Option<&str> {
        match &self.phase {
            LockPhase::Failed { message, .. } | LockPhase::Error(message) => Some(message.as_str()),
            _ => None,
        }
    }

    /// Returns the output ID that should display the interactive password card.
    #[must_use]
    pub fn primary_output_id(&self) -> Option<u32> {
        if let Some(focused) = self.focused_output_id
            && self.outputs.contains_key(&focused)
        {
            return Some(focused);
        }
        self.outputs.keys().next().copied()
    }

    /// Returns how many times [`Self::on_wake`] fired while locked.
    #[must_use]
    pub const fn wake_count(&self) -> u64 {
        self.wake_count
    }

    /// Returns the IPC reply string for `omarchy-shell lock isLocked`.
    #[must_use]
    pub const fn is_locked_reply(&self) -> &'static str {
        if self.is_locked() { "true" } else { "false" }
    }

    /// Builds a structured [`LockStatusSnapshot`] matching `omarchy-shell lock status`.
    #[must_use]
    pub fn status_snapshot(&self) -> LockStatusSnapshot {
        let locked = self.is_locked();
        let secure = self.is_secure();
        let requested = locked;
        let authenticating = self.is_authenticating();
        let primary = self.primary_output_id();
        let surfaces = self
            .outputs
            .values()
            .map(|o| {
                let mut rec = o.clone();
                rec.focused = Some(rec.output_id) == primary;
                rec
            })
            .collect();

        LockStatusSnapshot {
            locked,
            secure,
            requested,
            authenticating,
            error: self.error_message().map(str::to_owned),
            surfaces,
            session_locked: self.compositor_locked,
            password_pam: self.pam_configured,
            failed_attempts: self.failed_attempts,
            last_event: self.last_event.clone(),
        }
    }

    /// Serializes [`Self::status_snapshot`] to JSON for `omarchy-shell lock status`.
    #[must_use]
    pub fn status_json(&self) -> String {
        serde_json::to_string(&self.status_snapshot()).unwrap_or_else(|_| {
            r#"{"locked":false,"secure":false,"requested":false,"authenticating":false,"error":"serialization failed","surfaces":[]}"#
                .to_owned()
        })
    }

    /// Requests a session lock transition (`Unlocked | Error -> Requesting`).
    pub fn request_lock(&mut self) -> LockRequestReply {
        if !self.pam_configured {
            self.last_event = "lock-denied: missing-pam".to_owned();
            return LockRequestReply::MissingPam;
        }
        if self.is_locked() {
            return LockRequestReply::AlreadyLocked;
        }

        self.password.clear();
        self.compositor_locked = false;
        self.failed_attempts = 0;
        for out in self.outputs.values_mut() {
            out.committed = false;
        }
        self.phase = LockPhase::Requesting;
        self.last_event = "lock-requested".to_owned();
        LockRequestReply::Started
    }

    /// Records `ext_session_lock_v1::Event::Locked` from the Wayland compositor.
    pub fn on_compositor_locked(&mut self) {
        if !self.is_locked() {
            return;
        }
        self.compositor_locked = true;
        self.last_event = "compositor-locked".to_owned();
        self.reconcile_secure_phase();
    }

    /// Records `ext_session_lock_v1::Event::Finished` from the Wayland compositor.
    ///
    /// - No-op if the session is already unlocked or in an error state.
    /// - If received before `Event::Locked`, transitions cleanly to [`LockPhase::Error`] so
    ///   `omarchy-system-sleep-lock` immediately sees `secure == false` and `requested == false`.
    /// - If received after `Event::Locked`, cleans up and transitions to [`LockPhase::Unlocked`].
    pub fn on_compositor_finished(&mut self) {
        if !self.is_locked() {
            return;
        }
        let was_locked = self.compositor_locked;
        self.password.clear();
        self.compositor_locked = false;
        self.failed_attempts = 0;
        for out in self.outputs.values_mut() {
            out.committed = false;
        }
        if was_locked {
            self.phase = LockPhase::Unlocked;
            self.last_event = "compositor-finished".to_owned();
        } else {
            self.phase =
                LockPhase::Error("compositor rejected or finished lock before locking".to_owned());
            self.last_event = "compositor-finished-before-lock".to_owned();
        }
    }

    /// Records a fatal runtime/protocol error (for example missing `ext_session_lock_manager_v1`).
    pub fn on_runtime_error(&mut self, message: impl Into<String>) {
        self.password.clear();
        self.compositor_locked = false;
        self.failed_attempts = 0;
        for out in self.outputs.values_mut() {
            out.committed = false;
        }
        self.phase = LockPhase::Error(message.into());
        self.last_event = "runtime-error".to_owned();
    }

    /// Records that `output_id` committed a rendered buffer in response to `configure`.
    pub fn on_surface_committed(&mut self, output_id: u32) {
        if let Some(output) = self.outputs.get_mut(&output_id) {
            output.committed = true;
        }
        self.last_event = format!("surface-committed:{output_id}");
        self.reconcile_secure_phase();
    }

    /// Registers or updates a connected `wl_output`.
    pub fn on_output_added(&mut self, output_id: u32, name: String, width: u32, height: u32) {
        let entry = self
            .outputs
            .entry(output_id)
            .or_insert_with(|| LockOutputRecord {
                output_id,
                name: name.clone(),
                width,
                height,
                committed: false,
                focused: false,
            });
        entry.name = name;
        entry.width = width;
        entry.height = height;

        if self.focused_output_id.is_none() {
            self.focused_output_id = Some(output_id);
        }
        self.reconcile_secure_phase();
    }

    /// Removes a disconnected `wl_output` and re-evaluates surface readiness.
    pub fn on_output_removed(&mut self, output_id: u32) {
        self.outputs.remove(&output_id);
        if self.focused_output_id == Some(output_id) {
            self.focused_output_id = self.outputs.keys().next().copied();
        }
        self.reconcile_secure_phase();
    }

    /// Clears all tracked `wl_output` records (called at Wayland lock session start and teardown
    /// so stale global IDs from a previous connection never block `"secure": true`).
    pub fn clear_outputs(&mut self) {
        self.outputs.clear();
        self.focused_output_id = None;
        self.reconcile_secure_phase();
    }

    /// Moves interactive auth-card focus to `output_id` (e.g. when pointer enters another monitor).
    /// Returns `true` if the active primary output changed.
    pub fn on_output_focused(&mut self, output_id: u32) -> bool {
        if !self.outputs.contains_key(&output_id) {
            return false;
        }
        let prev = self.primary_output_id();
        self.focused_output_id = Some(output_id);
        self.primary_output_id() != prev
    }

    /// Updates Caps Lock indicator state. Returns `true` if the value changed.
    pub fn on_caps_lock_changed(&mut self, active: bool) -> bool {
        if self.caps_lock == active {
            return false;
        }
        self.caps_lock = active;
        true
    }

    /// Handles a printable Unicode character typed on the lock screen.
    /// Returns `true` if visible state changed and requires repaint.
    pub fn on_char(&mut self, ch: char) -> bool {
        if !self.accepts_input() || ch == '\0' || ch.is_control() {
            return false;
        }
        if self.password.char_count() >= MAX_PASSWORD_CHARS {
            return false;
        }
        if matches!(self.phase, LockPhase::Failed { .. }) {
            self.phase = if self.compositor_locked && self.all_outputs_committed() {
                LockPhase::LockedSecure
            } else if self.compositor_locked {
                LockPhase::LockedPendingSurfaces
            } else {
                LockPhase::Requesting
            };
        }
        self.password.push_char(ch);
        true
    }

    /// Removes the last entered UTF-8 password character (zeroizing its bytes).
    /// Returns `true` if visible state changed.
    pub fn on_backspace(&mut self) -> bool {
        if !self.accepts_input() {
            return false;
        }
        self.password.pop_char()
    }

    /// Clears and zeroizes the entered password (Escape / Ctrl+U).
    /// Returns `true` if visible state changed.
    pub fn on_clear(&mut self) -> bool {
        if !self.accepts_input() {
            return false;
        }
        let had_password = !self.password.is_empty();
        let had_failure = matches!(self.phase, LockPhase::Failed { .. });
        self.password.clear();
        if had_failure {
            self.phase = if self.compositor_locked && self.all_outputs_committed() {
                LockPhase::LockedSecure
            } else if self.compositor_locked {
                LockPhase::LockedPendingSurfaces
            } else {
                LockPhase::Requesting
            };
        }
        had_password || had_failure
    }

    /// Submits the entered password for asynchronous PAM verification.
    ///
    /// Ignores empty submissions and duplicate Enter presses while already [`LockPhase::Verifying`].
    /// Returns `Some(SecretBuffer)` containing the moved password bytes (leaving internal input empty).
    #[must_use]
    pub fn on_submit(&mut self) -> Option<SecretBuffer> {
        if !self.accepts_input() || self.password.is_empty() {
            return None;
        }
        let secret = self.password.take_secret();
        self.phase = LockPhase::Verifying;
        self.last_event = "auth-verifying".to_owned();
        Some(secret)
    }

    /// Applies the completed [`PamAuthResult`] from the PAM worker thread.
    pub fn on_pam_result(&mut self, result: PamAuthResult) -> LockAuthOutcome {
        if !matches!(self.phase, LockPhase::Verifying) {
            return LockAuthOutcome::Ignored;
        }
        self.password.clear();

        match result {
            PamAuthResult::Authenticated => {
                self.compositor_locked = false;
                self.failed_attempts = 0;
                for out in self.outputs.values_mut() {
                    out.committed = false;
                }
                self.phase = LockPhase::Unlocked;
                self.last_event = "unlocked".to_owned();
                LockAuthOutcome::Unlock
            }
            PamAuthResult::Denied { message } => {
                self.failed_attempts = self.failed_attempts.saturating_add(1);
                let msg = if message.trim().is_empty() {
                    format!("Authentication failed (attempt {})", self.failed_attempts)
                } else {
                    message
                };
                self.phase = LockPhase::Failed {
                    message: msg,
                    retry_count: self.failed_attempts,
                };
                self.last_event = "auth-denied".to_owned();
                LockAuthOutcome::Failed
            }
            PamAuthResult::LockedOut { message } => {
                self.failed_attempts = self.failed_attempts.saturating_add(1);
                let msg = if message.trim().is_empty() {
                    "Account temporarily locked".to_owned()
                } else {
                    message
                };
                self.phase = LockPhase::Failed {
                    message: msg,
                    retry_count: self.failed_attempts,
                };
                self.last_event = "auth-locked-out".to_owned();
                LockAuthOutcome::LockedOut
            }
            PamAuthResult::Error(message) => {
                self.failed_attempts = self.failed_attempts.saturating_add(1);
                let msg = if message.trim().is_empty() {
                    "Authentication error".to_owned()
                } else {
                    message
                };
                self.phase = LockPhase::Failed {
                    message: msg,
                    retry_count: self.failed_attempts,
                };
                self.last_event = "auth-error".to_owned();
                LockAuthOutcome::Error
            }
        }
    }

    /// Handles `omarchy-shell lock wake` (e.g. laptop lid open).
    /// Returns `true` if locked (meaning caller should wake/repaint surfaces and reply `"ok"`).
    pub fn on_wake(&mut self) -> bool {
        if !self.is_locked() {
            return false;
        }
        self.wake_count = self.wake_count.saturating_add(1);
        self.last_event = "wake".to_owned();
        true
    }

    /// Returns `"ok"` if locked after wake, `"unlocked"` otherwise.
    #[must_use]
    pub fn wake_reply(&mut self) -> &'static str {
        if self.on_wake() { "ok" } else { "unlocked" }
    }

    fn accepts_input(&self) -> bool {
        self.compositor_locked
            && matches!(
                self.phase,
                LockPhase::LockedPendingSurfaces
                    | LockPhase::LockedSecure
                    | LockPhase::Failed { .. }
            )
    }

    fn all_outputs_committed(&self) -> bool {
        !self.outputs.is_empty() && self.outputs.values().all(|o| o.committed)
    }

    fn reconcile_secure_phase(&mut self) {
        if !self.compositor_locked {
            return;
        }
        match self.phase {
            LockPhase::Requesting | LockPhase::LockedPendingSurfaces => {
                if self.all_outputs_committed() {
                    self.phase = LockPhase::LockedSecure;
                    self.last_event = "secure".to_owned();
                } else {
                    self.phase = LockPhase::LockedPendingSurfaces;
                }
            }
            LockPhase::LockedSecure => {
                if !self.all_outputs_committed() {
                    self.phase = LockPhase::LockedPendingSurfaces;
                }
            }
            LockPhase::Verifying
            | LockPhase::Failed { .. }
            | LockPhase::Unlocked
            | LockPhase::Error(_) => {}
        }
    }
}

// ================================================================================================
// Theme-Matched Lock Screen Renderer (`tiny-skia` + `swash` + `image`)
// ================================================================================================

/// Resolved sRGB color tokens and corner geometry for rendering lock surfaces,
/// derived from RuneShell's Super+Space Start Menu / Strata visual language.
#[derive(Clone, Debug, PartialEq)]
pub struct LockThemePalette {
    pub is_light: bool,
    pub bg_deep: [u8; 4],
    pub card_bg: [u8; 4],
    pub field_bg: [u8; 4],
    pub fg_primary: [u8; 4],
    pub fg_muted: [u8; 4],
    pub text_weak: [u8; 4],
    pub text_inverse: [u8; 4],
    pub accent: [u8; 4],
    pub accent_tint: [u8; 4],
    pub hairline: [u8; 4],
    pub border_subtle: [u8; 4],
    pub error: [u8; 4],
    pub error_bg: [u8; 4],
    pub error_border: [u8; 4],
    pub warning: [u8; 4],
    pub warning_bg: [u8; 4],
    pub warning_border: [u8; 4],
    pub panel_border: bool,
    pub hyprland_border: Option<HyprlandBorder>,
    pub shadow_on: bool,
    pub glow_on: bool,
    pub glow_color: [u8; 4],
    pub corner_radius: f32,
    pub chip_radius: f32,
    pub border_width: f32,
    pub backdrop_dim: u8,
}

impl Default for LockThemePalette {
    fn default() -> Self {
        Self::dark_fallback()
    }
}

impl LockThemePalette {
    /// Default dark Strata/Omarchy palette used when no [`ShellTheme`] is supplied.
    #[must_use]
    pub const fn dark_fallback() -> Self {
        Self {
            is_light: false,
            bg_deep: [8, 14, 17, 255],
            card_bg: [9, 15, 18, 242],
            field_bg: [16, 26, 31, 236],
            fg_primary: [228, 238, 242, 255],
            fg_muted: [148, 166, 174, 255],
            text_weak: [116, 134, 142, 255],
            text_inverse: [8, 14, 17, 255],
            accent: [62, 224, 232, 255],
            accent_tint: [62, 224, 232, 34],
            hairline: [62, 86, 96, 86],
            border_subtle: [62, 86, 96, 155],
            error: [242, 117, 74, 255],
            error_bg: [242, 117, 74, 34],
            error_border: [242, 117, 74, 128],
            warning: [224, 175, 104, 255],
            warning_bg: [224, 175, 104, 34],
            warning_border: [224, 175, 104, 128],
            panel_border: true,
            hyprland_border: None,
            shadow_on: true,
            glow_on: true,
            glow_color: [62, 224, 232, 255],
            corner_radius: 0.0,
            chip_radius: 0.0,
            border_width: 1.5,
            backdrop_dim: 42,
        }
    }

    /// Default light Strata/Omarchy palette for tests or light fallback.
    #[must_use]
    pub const fn light_fallback() -> Self {
        Self {
            is_light: true,
            bg_deep: [232, 236, 242, 255],
            card_bg: [246, 248, 252, 244],
            field_bg: [234, 238, 245, 240],
            fg_primary: [24, 30, 42, 255],
            fg_muted: [88, 100, 122, 255],
            text_weak: [108, 120, 140, 255],
            text_inverse: [246, 248, 252, 255],
            accent: [46, 108, 220, 255],
            accent_tint: [46, 108, 220, 28],
            hairline: [164, 174, 192, 105],
            border_subtle: [164, 174, 192, 185],
            error: [204, 48, 68, 255],
            error_bg: [204, 48, 68, 26],
            error_border: [204, 48, 68, 115],
            warning: [184, 120, 24, 255],
            warning_bg: [184, 120, 24, 26],
            warning_border: [184, 120, 24, 115],
            panel_border: true,
            hyprland_border: None,
            shadow_on: true,
            glow_on: false,
            glow_color: [46, 108, 220, 255],
            corner_radius: 0.0,
            chip_radius: 0.0,
            border_width: 1.5,
            backdrop_dim: 28,
        }
    }

    /// Derives a [`LockThemePalette`] directly from RuneShell's active [`ShellTheme`],
    /// preserving the Super+Space Start Menu's exact surface colors, hairlines, and
    /// multi-stop angled [`HyprlandBorder`] gradient.
    #[must_use]
    pub fn from_shell_theme(theme: &ShellTheme) -> Self {
        let c = &theme.look.kit.c;
        let bg_deep = linear_color_to_srgb_opaque(c.bg_deep.r, c.bg_deep.g, c.bg_deep.b);
        let base_rgb = linear_color_to_srgb_opaque(c.bg_base.r, c.bg_base.g, c.bg_base.b);
        let base_alpha = linear_alpha_u8(c.bg_base.a).max(if theme.is_light { 242 } else { 238 });
        let field_rgb = linear_color_to_srgb_opaque(c.layer_01.r, c.layer_01.g, c.layer_01.b);
        let field_alpha = linear_alpha_u8(c.layer_01.a).max(if theme.is_light { 232 } else { 226 });
        let fg_primary = linear_color_to_srgb_opaque(c.text_base.r, c.text_base.g, c.text_base.b);
        let fg_muted = linear_color_to_srgb_opaque(c.text_muted.r, c.text_muted.g, c.text_muted.b);
        let text_weak = linear_color_to_srgb_opaque(c.text_weak.r, c.text_weak.g, c.text_weak.b);
        let text_inverse =
            linear_color_to_srgb_opaque(c.text_inverse.r, c.text_inverse.g, c.text_inverse.b);
        let accent = linear_color_to_srgb_opaque(c.text_accent.r, c.text_accent.g, c.text_accent.b);
        let accent_tint = [
            accent[0],
            accent[1],
            accent[2],
            if theme.is_light { 28 } else { 36 },
        ];

        let hairline_rgb =
            linear_color_to_srgb_opaque(c.border_muted.r, c.border_muted.g, c.border_muted.b);
        let hairline_alpha = linear_alpha_u8(c.border_muted.a).clamp(58, 128);
        let border_subtle_rgb =
            linear_color_to_srgb_opaque(c.border_base.r, c.border_base.g, c.border_base.b);
        let border_subtle_alpha = linear_alpha_u8(c.border_base.a).clamp(110, 210);

        let error = linear_color_to_srgb_opaque(c.danger.fg.r, c.danger.fg.g, c.danger.fg.b);
        let error_bg = [
            error[0],
            error[1],
            error[2],
            linear_alpha_u8(c.danger.bg.a).clamp(26, 48),
        ];
        let error_border = [
            error[0],
            error[1],
            error[2],
            linear_alpha_u8(c.danger.border.a).clamp(96, 168),
        ];

        let warning = linear_color_to_srgb_opaque(c.warning.fg.r, c.warning.fg.g, c.warning.fg.b);
        let warning_bg = [
            warning[0],
            warning[1],
            warning[2],
            if theme.is_light { 28 } else { 36 },
        ];
        let warning_border = [
            warning[0],
            warning[1],
            warning[2],
            if theme.is_light { 120 } else { 138 },
        ];

        let border_width = theme
            .hyprland_border
            .as_ref()
            .map_or(1.5, |b| b.width.clamp(1.0, 3.5));

        let glow_color = linear_color_to_srgb_opaque(
            theme.effects.glow_color.r,
            theme.effects.glow_color.g,
            theme.effects.glow_color.b,
        );

        let corner_radius = theme.look.kit.radius.lg.clamp(0.0, 28.0);
        let chip_radius = theme.look.kit.radius.sm.clamp(0.0, 10.0);

        Self {
            is_light: theme.is_light,
            bg_deep,
            card_bg: [base_rgb[0], base_rgb[1], base_rgb[2], base_alpha],
            field_bg: [field_rgb[0], field_rgb[1], field_rgb[2], field_alpha],
            fg_primary,
            fg_muted,
            text_weak,
            text_inverse,
            accent,
            accent_tint,
            hairline: [
                hairline_rgb[0],
                hairline_rgb[1],
                hairline_rgb[2],
                hairline_alpha,
            ],
            border_subtle: [
                border_subtle_rgb[0],
                border_subtle_rgb[1],
                border_subtle_rgb[2],
                border_subtle_alpha,
            ],
            error,
            error_bg,
            error_border,
            warning,
            warning_bg,
            warning_border,
            panel_border: theme.effects.panel_border,
            hyprland_border: theme.hyprland_border.clone(),
            shadow_on: theme.effects.shadow_on,
            glow_on: theme.effects.glow_on,
            glow_color,
            corner_radius,
            chip_radius,
            border_width,
            backdrop_dim: theme.menu_backdrop_dim,
        }
    }
}

fn linear_alpha_u8(a: f32) -> u8 {
    if !a.is_finite() {
        return 255;
    }
    (a.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn linear_to_srgb_u8(v: f32) -> u8 {
    if !v.is_finite() {
        return 0;
    }
    let c = v.clamp(0.0, 1.0);
    let srgb = if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    };
    (srgb.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn linear_color_to_srgb_opaque(r: f32, g: f32, b: f32) -> [u8; 4] {
    [
        linear_to_srgb_u8(r),
        linear_to_srgb_u8(g),
        linear_to_srgb_u8(b),
        255,
    ]
}

/// Parameters controlling a single lock surface render pass.
#[derive(Clone, Debug)]
pub struct LockRenderParams {
    pub width: u32,
    pub height: u32,
    pub is_primary: bool,
    pub time_text: String,
    pub date_text: String,
    pub username: String,
    pub password_dot_count: usize,
    pub caps_lock: bool,
    pub verifying: bool,
    pub error_message: Option<String>,
    pub palette: LockThemePalette,
}

/// Font face container backed by an optional system font or Strata's bundled `JetBrainsMono[wght].ttf`.
pub struct LockFontEngine {
    font_bytes: Vec<u8>,
    scale_ctx: ScaleContext,
}

impl LockFontEngine {
    /// Creates a font engine using Strata's variable-weight `JetBrainsMono[wght].ttf`, matching
    /// the Super+Space Start Menu's `JetBrainsMono` typography with full continuous weight support.
    #[must_use]
    pub fn load_system_or_bundled() -> Self {
        Self::bundled()
    }

    /// Creates a deterministic font engine backed strictly by Strata's embedded variable
    /// `JetBrainsMono[wght].ttf` font bytes.
    #[must_use]
    pub fn bundled() -> Self {
        Self {
            font_bytes: strata_kit::fonts::JETBRAINS_MONO.to_vec(),
            scale_ctx: ScaleContext::new(),
        }
    }

    fn font_ref(&self) -> Option<FontRef<'_>> {
        FontRef::from_index(&self.font_bytes, 0)
    }

    /// Measures the horizontal advance width (in pixels) of `text` at `size_px`.
    #[must_use]
    pub fn measure_text(&self, text: &str, size_px: f32) -> f32 {
        self.measure_text_tracked(text, size_px, 0.0)
    }

    /// Measures the horizontal advance width (in pixels) of `text` at `size_px` with `tracking`
    /// extra pixels inserted between adjacent characters.
    #[must_use]
    pub fn measure_text_tracked(&self, text: &str, size_px: f32, tracking: f32) -> f32 {
        let Some(font) = self.font_ref() else {
            return 0.0;
        };
        let charmap = font.charmap();
        let glyph_metrics = font.glyph_metrics(&[]).scale(size_px);
        let mut width = 0.0f32;
        let mut count = 0usize;
        for ch in text.chars() {
            let gid = charmap.map(ch);
            width += glyph_metrics.advance_width(gid);
            count += 1;
        }
        if count > 1 && tracking.is_finite() {
            width += tracking * (count - 1) as f32;
        }
        width
    }

    /// Draws `text` horizontally centered at `center_x` with baseline `baseline_y` onto `pixmap`.
    #[expect(
        clippy::too_many_arguments,
        reason = "text rasterization takes explicit position, size, weight, and RGBA color"
    )]
    pub fn draw_text_centered(
        &mut self,
        pixmap: &mut Pixmap,
        text: &str,
        center_x: f32,
        baseline_y: f32,
        size_px: f32,
        weight: f32,
        color: [u8; 4],
    ) {
        let total_w = self.measure_text(text, size_px);
        let start_x = center_x - total_w * 0.5;
        self.draw_text_tracked(
            pixmap, text, start_x, baseline_y, size_px, weight, 0.0, color,
        );
    }

    /// Draws `text` right-aligned so its trailing edge lands at `right_x`.
    #[expect(
        clippy::too_many_arguments,
        reason = "text rasterization takes explicit position, size, weight, tracking, and RGBA color"
    )]
    pub fn draw_text_right(
        &mut self,
        pixmap: &mut Pixmap,
        text: &str,
        right_x: f32,
        baseline_y: f32,
        size_px: f32,
        weight: f32,
        tracking: f32,
        color: [u8; 4],
    ) {
        let total_w = self.measure_text_tracked(text, size_px, tracking);
        self.draw_text_tracked(
            pixmap,
            text,
            right_x - total_w,
            baseline_y,
            size_px,
            weight,
            tracking,
            color,
        );
    }

    /// Draws `text` starting at `(start_x, baseline_y)` onto `pixmap` via `swash` alpha masks.
    #[expect(
        clippy::too_many_arguments,
        reason = "text rasterization takes explicit position, size, weight, and RGBA color"
    )]
    pub fn draw_text(
        &mut self,
        pixmap: &mut Pixmap,
        text: &str,
        start_x: f32,
        baseline_y: f32,
        size_px: f32,
        weight: f32,
        color: [u8; 4],
    ) {
        self.draw_text_tracked(
            pixmap, text, start_x, baseline_y, size_px, weight, 0.0, color,
        );
    }

    /// Draws `text` starting at `(start_x, baseline_y)` with optional inter-character `tracking`.
    #[expect(
        clippy::too_many_arguments,
        reason = "text rasterization takes explicit position, size, weight, tracking, and RGBA color"
    )]
    pub fn draw_text_tracked(
        &mut self,
        pixmap: &mut Pixmap,
        text: &str,
        start_x: f32,
        baseline_y: f32,
        size_px: f32,
        weight: f32,
        tracking: f32,
        color: [u8; 4],
    ) {
        if text.is_empty() || size_px <= 0.5 {
            return;
        }
        let Some(font) = FontRef::from_index(&self.font_bytes, 0) else {
            return;
        };
        let charmap = font.charmap();
        let glyph_metrics = font.glyph_metrics(&[]).scale(size_px);

        let mut scaler = self
            .scale_ctx
            .builder(font)
            .size(size_px)
            .hint(true)
            .variations(&[("wght", weight)])
            .build();

        let pm_w = pixmap.width() as i32;
        let pm_h = pixmap.height() as i32;
        let data = pixmap.data_mut();
        let mut pen_x = start_x;
        let extra = if tracking.is_finite() { tracking } else { 0.0 };

        for ch in text.chars() {
            let gid = charmap.map(ch);
            let advance = glyph_metrics.advance_width(gid);

            if !ch.is_whitespace()
                && let Some(image) = Render::new(&[
                    Source::Outline,
                    Source::Bitmap(StrikeWith::BestFit),
                    Source::ColorBitmap(StrikeWith::BestFit),
                ])
                .format(Format::Alpha)
                .render(&mut scaler, gid)
            {
                let gx = pen_x.round() as i32 + image.placement.left;
                let gy = baseline_y.round() as i32 - image.placement.top;
                let gw = image.placement.width as i32;
                let gh = image.placement.height as i32;

                for row in 0..gh {
                    let dy = gy + row;
                    if dy < 0 || dy >= pm_h {
                        continue;
                    }
                    let src_row = (row as usize) * (gw as usize);
                    let dst_row = (dy as usize) * (pm_w as usize);
                    for col in 0..gw {
                        let dx = gx + col;
                        if dx < 0 || dx >= pm_w {
                            continue;
                        }
                        let cov = image.data.get(src_row + col as usize).copied().unwrap_or(0);
                        if cov == 0 {
                            continue;
                        }
                        let alpha = (u32::from(cov) * u32::from(color[3])) / 255;
                        if alpha == 0 {
                            continue;
                        }
                        let idx = (dst_row + dx as usize) * 4;
                        blend_rgba_premul(
                            &mut data[idx..idx + 4],
                            color[0],
                            color[1],
                            color[2],
                            alpha as u8,
                        );
                    }
                }
            }
            pen_x += advance + extra;
        }
    }

    fn metrics(&self, size_px: f32) -> Metrics {
        self.font_ref()
            .map(|f| f.metrics(&[]).scale(size_px))
            .unwrap_or_default()
    }

    fn cap_center_offset(&self, size_px: f32) -> f32 {
        let m = self.metrics(size_px);
        if m.cap_height > 0.5 {
            m.cap_height * 0.5
        } else {
            m.ascent * 0.36
        }
    }
}

fn blend_rgba_premul(dst: &mut [u8], sr: u8, sg: u8, sb: u8, sa: u8) {
    let a = u32::from(sa);
    let inv = 255 - a;
    let src_r = (u32::from(sr) * a) / 255;
    let src_g = (u32::from(sg) * a) / 255;
    let src_b = (u32::from(sb) * a) / 255;

    dst[0] = (src_r + (u32::from(dst[0]) * inv) / 255).min(255) as u8;
    dst[1] = (src_g + (u32::from(dst[1]) * inv) / 255).min(255) as u8;
    dst[2] = (src_b + (u32::from(dst[2]) * inv) / 255).min(255) as u8;
    dst[3] = (a + (u32::from(dst[3]) * inv) / 255).min(255) as u8;
}

/// Resolves Omarchy's current wallpaper path (`$XDG_STATE_HOME/omarchy/current/background`),
/// returning `None` if unreadable or if the file is a video rather than a still image.
#[must_use]
pub fn resolve_default_wallpaper_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|h| PathBuf::from(h).join(".local/state"))
        })?;
    let link = base.join("omarchy/current/background");
    let resolved = std::fs::canonicalize(&link).unwrap_or(link);
    if !resolved.is_file() || is_video_extension(&resolved) {
        return None;
    }
    Some(resolved)
}

fn is_video_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "mp4" | "webm" | "mkv" | "mov" | "avi" | "m4v"
            )
        })
}

/// Maximum wallpaper file size accepted on disk (64 MiB) to guard against image bombs.
pub const MAX_WALLPAPER_FILE_BYTES: u64 = 64 * 1024 * 1024;

/// Maximum wallpaper image width or height accepted during decode (16384 px).
pub const MAX_WALLPAPER_DIM: u32 = 16_384;

/// Maximum allocation budget for decoding a wallpaper image (256 MiB).
pub const MAX_WALLPAPER_DECODE_ALLOC: u64 = 256 * 1024 * 1024;

/// Maximum target output render dimension accepted for blurred wallpaper preparation.
pub const MAX_TARGET_RENDER_DIM: u32 = 16_384;

/// Maximum cached scaled/blurred wallpaper resolutions kept in memory per renderer.
const MAX_WALLPAPER_CACHE_ENTRIES: usize = 8;

/// Pre-blurred, cropped wallpaper pixmap cache keyed by `(width, height)`.
#[derive(Default)]
pub struct WallpaperBackdrop {
    source_path: Option<PathBuf>,
    decoded: Option<image::DynamicImage>,
    scaled_cache: HashMap<(u32, u32), Pixmap>,
    cache_order: VecDeque<(u32, u32)>,
}

impl WallpaperBackdrop {
    /// Creates an empty backdrop (always uses theme gradient fallback).
    #[must_use]
    pub fn empty() -> Self {
        Self::default()
    }

    /// Loads and caches a still wallpaper image from `path` with strict file-size, dimension, and
    /// decode allocation limits (gracefully degrades to theme gradient on any error or limit).
    #[must_use]
    pub fn from_path(path: Option<PathBuf>) -> Self {
        let Some(p) = path else {
            return Self::empty();
        };
        let Ok(meta) = std::fs::metadata(&p) else {
            return Self::empty();
        };
        if !meta.is_file()
            || meta.len() == 0
            || meta.len() > MAX_WALLPAPER_FILE_BYTES
            || is_video_extension(&p)
        {
            return Self::empty();
        }
        let decoded = decode_bounded_wallpaper(&p);
        Self {
            source_path: Some(p),
            decoded,
            scaled_cache: HashMap::new(),
            cache_order: VecDeque::new(),
        }
    }

    /// Returns `true` if a wallpaper image was successfully decoded within safety limits.
    #[must_use]
    pub const fn is_loaded(&self) -> bool {
        self.decoded.is_some()
    }

    /// Returns the number of cached scaled wallpaper resolutions currently retained.
    #[must_use]
    pub fn cached_resolution_count(&self) -> usize {
        self.scaled_cache.len()
    }

    /// Returns the loaded source path, if any.
    #[must_use]
    pub fn source_path(&self) -> Option<&Path> {
        self.source_path.as_deref()
    }

    /// Returns a blurred, cover-cropped [`Pixmap`] sized to `(width, height)` if a wallpaper was loaded.
    pub fn get_or_prepare(&mut self, width: u32, height: u32) -> Option<&Pixmap> {
        if width == 0
            || height == 0
            || width > MAX_TARGET_RENDER_DIM
            || height > MAX_TARGET_RENDER_DIM
        {
            return None;
        }
        let key = (width, height);
        if !self.scaled_cache.contains_key(&key) {
            let img = self.decoded.as_ref()?;
            let pixmap = build_blurred_wallpaper_pixmap(img, key.0, key.1)?;
            while self.scaled_cache.len() >= MAX_WALLPAPER_CACHE_ENTRIES {
                if let Some(oldest) = self.cache_order.pop_front() {
                    self.scaled_cache.remove(&oldest);
                } else {
                    break;
                }
            }
            self.scaled_cache.insert(key, pixmap);
            self.cache_order.push_back(key);
        }
        self.scaled_cache.get(&key)
    }
}

fn decode_bounded_wallpaper(path: &Path) -> Option<image::DynamicImage> {
    let mut reader = ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    let mut limits = ImageLimits::default();
    limits.max_image_width = Some(MAX_WALLPAPER_DIM);
    limits.max_image_height = Some(MAX_WALLPAPER_DIM);
    limits.max_alloc = Some(MAX_WALLPAPER_DECODE_ALLOC);
    reader.limits(limits);
    let img = reader.decode().ok()?;
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 || w > MAX_WALLPAPER_DIM || h > MAX_WALLPAPER_DIM {
        return None;
    }
    Some(img)
}

fn build_blurred_wallpaper_pixmap(
    img: &image::DynamicImage,
    target_w: u32,
    target_h: u32,
) -> Option<Pixmap> {
    let (src_w, src_h) = img.dimensions();
    if src_w == 0 || src_h == 0 || target_w == 0 || target_h == 0 {
        return None;
    }

    // Center-crop to match target aspect ratio (`PreserveAspectCrop`).
    let target_ratio = f64::from(target_w) / f64::from(target_h);
    let src_ratio = f64::from(src_w) / f64::from(src_h);
    let (crop_x, crop_y, crop_w, crop_h) = if src_ratio > target_ratio {
        let cw = ((f64::from(src_h) * target_ratio).round() as u32).clamp(1, src_w);
        ((src_w - cw) / 2, 0, cw, src_h)
    } else {
        let ch = ((f64::from(src_w) / target_ratio).round() as u32).clamp(1, src_h);
        (0, (src_h - ch) / 2, src_w, ch)
    };

    let cropped = img.crop_imm(crop_x, crop_y, crop_w, crop_h);

    // Downscale to 1/4 resolution for fast multi-pass box blur, then smoothly upscale.
    let small_w = (target_w / 4).clamp(64, 480);
    let small_h = (target_h / 4).clamp(36, 270);
    let mut small = cropped
        .resize_exact(small_w, small_h, image::imageops::FilterType::Triangle)
        .to_rgba8();

    box_blur_rgba(&mut small, 4);
    box_blur_rgba(&mut small, 4);
    box_blur_rgba(&mut small, 3);

    let full = image::imageops::resize(
        &small,
        target_w,
        target_h,
        image::imageops::FilterType::Triangle,
    );

    let mut pixmap = Pixmap::new(target_w, target_h)?;
    let dst = pixmap.data_mut();
    let src = full.as_raw();
    for (dst_px, src_px) in dst
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(src.as_chunks::<4>().0.iter())
    {
        // Slightly lower contrast and premultiply opaque pixels (`a = 255`).
        dst_px[0] = src_px[0];
        dst_px[1] = src_px[1];
        dst_px[2] = src_px[2];
        dst_px[3] = 255;
    }
    Some(pixmap)
}

fn box_blur_rgba(img: &mut image::RgbaImage, radius: usize) {
    let w = img.width() as usize;
    let h = img.height() as usize;
    if w == 0 || h == 0 || radius == 0 {
        return;
    }
    let window = (radius * 2 + 1) as u32;
    let mut temp = vec![0u8; w * h * 4];
    let src = img.as_raw();

    // Horizontal pass.
    for y in 0..h {
        let row = y * w * 4;
        for x in 0..w {
            let mut sum = [0u32; 3];
            for dx in -(radius as isize)..=(radius as isize) {
                let sx = (x as isize + dx).clamp(0, (w - 1) as isize) as usize;
                let off = row + sx * 4;
                sum[0] += u32::from(src[off]);
                sum[1] += u32::from(src[off + 1]);
                sum[2] += u32::from(src[off + 2]);
            }
            let out = row + x * 4;
            temp[out] = (sum[0] / window) as u8;
            temp[out + 1] = (sum[1] / window) as u8;
            temp[out + 2] = (sum[2] / window) as u8;
            temp[out + 3] = 255;
        }
    }

    // Vertical pass.
    let dst: &mut [u8] = img.as_mut();
    for y in 0..h {
        for x in 0..w {
            let mut sum = [0u32; 3];
            for dy in -(radius as isize)..=(radius as isize) {
                let sy = (y as isize + dy).clamp(0, (h - 1) as isize) as usize;
                let off = (sy * w + x) * 4;
                sum[0] += u32::from(temp[off]);
                sum[1] += u32::from(temp[off + 1]);
                sum[2] += u32::from(temp[off + 2]);
            }
            let out = (y * w + x) * 4;
            dst[out] = (sum[0] / window) as u8;
            dst[out + 1] = (sum[1] / window) as u8;
            dst[out + 2] = (sum[2] / window) as u8;
            dst[out + 3] = 255;
        }
    }
}

/// Stateful lock screen renderer holding cached font scaler, session identity subtitle, and
/// pre-blurred wallpaper frames.
pub struct LockScreenRenderer {
    fonts: LockFontEngine,
    wallpaper: WallpaperBackdrop,
    session_subtitle: String,
}

impl LockScreenRenderer {
    /// Creates a renderer using Strata's variable JetBrains Mono font, live host/distro session
    /// identity (`hostname · Omarchy`), and an optional wallpaper path.
    #[must_use]
    pub fn new(wallpaper_path: Option<PathBuf>) -> Self {
        Self {
            fonts: LockFontEngine::load_system_or_bundled(),
            wallpaper: WallpaperBackdrop::from_path(wallpaper_path),
            session_subtitle: SessionInfo::discover().subtitle(),
        }
    }

    /// Creates a deterministic renderer using Strata's bundled font and an explicit wallpaper path
    /// (ideal for offline unit tests).
    #[must_use]
    pub fn deterministic(wallpaper_path: Option<PathBuf>) -> Self {
        Self {
            fonts: LockFontEngine::bundled(),
            wallpaper: WallpaperBackdrop::from_path(wallpaper_path),
            session_subtitle: "omarchy · Omarchy".to_owned(),
        }
    }

    /// Replaces the cached wallpaper source.
    pub fn set_wallpaper_path(&mut self, path: Option<PathBuf>) {
        self.wallpaper = WallpaperBackdrop::from_path(path);
    }

    /// Renders a lock surface frame into a [`tiny_skia::Pixmap`] (RGBA8888 premultiplied).
    pub fn render_pixmap(&mut self, params: &LockRenderParams) -> Option<Pixmap> {
        let w = params.width.max(1);
        let h = params.height.max(1);
        let mut pixmap = Pixmap::new(w, h)?;

        self.draw_backdrop(&mut pixmap, w, h, &params.palette);

        let wf = w as f32;
        let hf = h as f32;

        // Responsive sizing tuned so 720p..5K displays match the Super+Space Start Menu's scale.
        let scale = (hf / 1080.0).clamp(0.84, 1.75);

        if params.is_primary {
            self.draw_primary_panel(&mut pixmap, wf, hf, scale, params);
        } else {
            self.draw_secondary_panel(&mut pixmap, wf, hf, scale, params);
        }

        Some(pixmap)
    }

    /// Renders a lock surface frame directly into Wayland `wl_shm::Format::Xrgb8888` bytes
    /// (little-endian `[B, G, R, 0xFF]`).
    pub fn render_xrgb8888(&mut self, params: &LockRenderParams) -> Option<Vec<u8>> {
        let pixmap = self.render_pixmap(params)?;
        Some(rgba_to_xrgb8888(pixmap.data()))
    }

    fn draw_backdrop(&mut self, pixmap: &mut Pixmap, w: u32, h: u32, palette: &LockThemePalette) {
        let wf = w as f32;
        let hf = h as f32;

        if let Some(bg) = self.wallpaper.get_or_prepare(w, h) {
            pixmap.data_mut().copy_from_slice(bg.data());

            // Disciplined tinted scrim matching Super+Space's backdrop dim.
            let base_dim = f32::from(palette.backdrop_dim.clamp(24, 72)) / 100.0;
            let scrim_alpha = if palette.is_light {
                (base_dim * 165.0).round().clamp(52.0, 128.0) as u8
            } else {
                (base_dim * 255.0).round().clamp(112.0, 184.0) as u8
            };
            let scrim = [
                palette.bg_deep[0],
                palette.bg_deep[1],
                palette.bg_deep[2],
                scrim_alpha,
            ];
            fill_rect(pixmap, 0.0, 0.0, wf, hf, scrim);
            return;
        }

        // Theme-matched fallback gradient when wallpaper is missing or video.
        let top = palette.bg_deep;
        let bottom = if palette.is_light {
            mix_rgb(palette.bg_deep, palette.accent, 0.08)
        } else {
            mix_rgb(palette.bg_deep, palette.accent, 0.11)
        };
        if let Some(shader) = LinearGradient::new(
            Point::from_xy(0.0, 0.0),
            Point::from_xy(wf * 0.4, hf),
            vec![
                GradientStop::new(0.0, skia_color(top)),
                GradientStop::new(1.0, skia_color(bottom)),
            ],
            SpreadMode::Pad,
            Transform::identity(),
        ) {
            let paint = Paint {
                shader,
                anti_alias: false,
                ..Paint::default()
            };
            if let Some(rect) = tiny_skia::Rect::from_xywh(0.0, 0.0, wf, hf) {
                pixmap.fill_rect(rect, &paint, Transform::identity(), None);
            }
        } else {
            fill_rect(pixmap, 0.0, 0.0, wf, hf, top);
        }
    }

    /// Renders the Super+Space-styled primary lock panel:
    /// 1. Clock & status band (tracked `OMARCHY` micro-header + status/CAPS chip, hero mono clock + date)
    /// 2. 1px `border_muted` hairline
    /// 3. Identity band (`[W]` accent monogram square, username, `hostname · Omarchy`, and subtle
    ///    key hint / lock status)
    /// 4. 1px `border_muted` hairline
    /// 5. Password input bar (lock icon, accent caret, masked bullets/placeholder, Enter chip, plus
    ///    optional `danger` alert banner directly beneath when PAM reports an error)
    fn draw_primary_panel(
        &mut self,
        pixmap: &mut Pixmap,
        wf: f32,
        hf: f32,
        scale: f32,
        params: &LockRenderParams,
    ) {
        let pal = &params.palette;
        let has_error = params.error_message.is_some();

        let panel_w = (560.0 * scale).min(wf - 36.0).max(280.0);
        let pad_x = (20.0 * scale).round();

        let identity_h = (54.0 * scale).round();
        let input_row_h = (56.0 * scale).round();
        let micro_size = (11.0 * scale).round().max(9.0);
        let time_size = (64.0 * scale).round().max(32.0);
        let date_size = (14.5 * scale).round().max(11.0);
        let error_banner_h = (36.0 * scale).round();
        let error_bottom_pad = (16.0 * scale).round();

        let body_pad_top = (16.0 * scale).round();
        let body_pad_bottom = (20.0 * scale).round();
        let micro_row_h = (22.0 * scale).round();
        let clock_top_gap = (12.0 * scale).round();
        let date_gap = (12.0 * scale).round();

        let time_metrics = self.fonts.metrics(time_size);
        let time_cap_h = if time_metrics.cap_height > 1.0 {
            time_metrics.cap_height
        } else {
            time_size * 0.72
        };
        let date_metrics = self.fonts.metrics(date_size);
        let date_h = (date_metrics.ascent + date_metrics.descent).max(date_size);

        let clock_band_h = (body_pad_top
            + micro_row_h
            + clock_top_gap
            + time_cap_h
            + date_gap
            + date_h
            + body_pad_bottom)
            .round();

        let input_band_h = if has_error {
            (input_row_h + error_banner_h + error_bottom_pad).round()
        } else {
            input_row_h
        };

        let panel_h = (clock_band_h + 1.0 + identity_h + 1.0 + input_band_h).min(hf - 28.0);
        let x = ((wf - panel_w) * 0.5).round();
        let y = ((hf - panel_h) * 0.47).max(14.0).round();

        // Outer shell: feathered drop shadow, subtle ambient glow, solid bg_base plane.
        draw_panel_surface(pixmap, x, y, panel_w, panel_h, pal);

        let inner_left = x + pad_x;
        let inner_right = x + panel_w - pad_x;
        let inner_w = (inner_right - inner_left).max(40.0);

        // --- Zone 1: Clock & status band ---
        let micro_cy = y + body_pad_top + micro_row_h * 0.5;
        let micro_baseline = micro_cy + self.fonts.cap_center_offset(micro_size);
        let micro_tracking = 1.4 * scale;

        self.fonts.draw_text_tracked(
            pixmap,
            "OMARCHY",
            inner_left,
            micro_baseline,
            micro_size,
            600.0,
            micro_tracking,
            pal.text_weak,
        );

        if params.caps_lock {
            self.draw_chip_right(
                pixmap,
                inner_right,
                micro_cy,
                "CAPS LOCK",
                (10.5 * scale).round().max(8.5),
                600.0,
                0.8 * scale,
                pal.warning,
                pal.warning_bg,
                pal.warning_border,
                pal.chip_radius,
                scale,
            );
        } else {
            let (status_label, status_color) = if params.verifying {
                ("AUTHENTICATING", pal.accent)
            } else if has_error {
                ("ACCESS DENIED", pal.error)
            } else {
                ("SESSION LOCKED", pal.text_weak)
            };
            self.fonts.draw_text_right(
                pixmap,
                status_label,
                inner_right,
                micro_baseline,
                micro_size,
                500.0,
                1.0 * scale,
                status_color,
            );
        }

        // Hero monospace time + date aligned cleanly to the left structural axis.
        let time_baseline = y + body_pad_top + micro_row_h + clock_top_gap + time_cap_h;
        self.fonts.draw_text(
            pixmap,
            &params.time_text,
            inner_left,
            time_baseline,
            time_size,
            600.0,
            pal.fg_primary,
        );

        let date_baseline = time_baseline + date_gap + date_metrics.ascent;
        self.fonts.draw_text(
            pixmap,
            &params.date_text,
            inner_left,
            date_baseline,
            date_size,
            400.0,
            pal.fg_muted,
        );

        // --- Hairline 1 ---
        let div1_y = y + clock_band_h;
        fill_rect(pixmap, x, div1_y, panel_w, 1.0, pal.hairline);

        // --- Zone 2: Identity band (pixel-matched to Super+Space user identity bar) ---
        let identity_y = div1_y + 1.0;
        let identity_cy = identity_y + identity_h * 0.5;
        let avatar_size = (28.0 * scale).round();
        let avatar_y = (identity_cy - avatar_size * 0.5).round();
        let display_user = if params.username.trim().is_empty() {
            "user"
        } else {
            params.username.trim()
        };
        let initial = display_user
            .chars()
            .next()
            .map(|c| c.to_uppercase().to_string())
            .unwrap_or_else(|| "U".to_owned());

        if let Some(avatar_path) = rounded_rect_path(
            inner_left,
            avatar_y,
            avatar_size,
            avatar_size,
            pal.chip_radius.min(avatar_size * 0.4),
        ) {
            fill_path(pixmap, &avatar_path, pal.accent);
        }
        let initial_size = (12.5 * scale).round().max(9.0);
        self.fonts.draw_text_centered(
            pixmap,
            &initial,
            inner_left + avatar_size * 0.5,
            avatar_y + avatar_size * 0.5 + self.fonts.cap_center_offset(initial_size),
            initial_size,
            700.0,
            pal.text_inverse,
        );

        let user_x = inner_left + avatar_size + (10.0 * scale).round();
        let user_size = (13.5 * scale).round().max(10.0);
        let sub_size = (11.0 * scale).round().max(9.0);
        let user_baseline = identity_cy - (2.5 * scale);
        let sub_baseline = identity_cy + (12.5 * scale);

        // Right side of identity band: `Esc Clear` hint when typing/error, subtle lock glyph when idle.
        let right_reserved_w = if params.password_dot_count > 0 || has_error {
            let clear_label = "Clear";
            let clear_w = self.fonts.measure_text(clear_label, sub_size);
            self.fonts.draw_text_right(
                pixmap,
                clear_label,
                inner_right,
                identity_cy + self.fonts.cap_center_offset(sub_size),
                sub_size,
                400.0,
                0.0,
                pal.text_weak,
            );
            let esc_right = inner_right - clear_w - (7.0 * scale).round();
            let esc_w = self.draw_chip_right(
                pixmap,
                esc_right,
                identity_cy,
                "Esc",
                (10.5 * scale).round().max(8.5),
                400.0,
                0.0,
                pal.text_weak,
                pal.field_bg,
                pal.hairline,
                pal.chip_radius,
                scale,
            );
            clear_w + (7.0 * scale) + esc_w + (12.0 * scale)
        } else {
            let lock_glyph_size = (15.0 * scale).round();
            draw_lock_icon(
                pixmap,
                inner_right - lock_glyph_size,
                identity_cy - lock_glyph_size * 0.5,
                lock_glyph_size,
                pal.text_weak,
            );
            lock_glyph_size + (12.0 * scale)
        };

        let user_max_w = (inner_right - right_reserved_w - user_x).max(40.0);
        let user_text = ellipsize_to_width(&self.fonts, display_user, user_size, user_max_w);
        self.fonts.draw_text(
            pixmap,
            &user_text,
            user_x,
            user_baseline,
            user_size,
            550.0,
            pal.fg_primary,
        );

        let subtitle_text =
            ellipsize_to_width(&self.fonts, &self.session_subtitle, sub_size, user_max_w);
        self.fonts.draw_text(
            pixmap,
            &subtitle_text,
            user_x,
            sub_baseline,
            sub_size,
            400.0,
            pal.text_weak,
        );

        // --- Hairline 2 ---
        let div2_y = identity_y + identity_h;
        fill_rect(pixmap, x, div2_y, panel_w, 1.0, pal.hairline);

        // --- Zone 3: Password input bar (below username, matching Super+Space input bar) ---
        let input_band_y = div2_y + 1.0;
        let input_cy = input_band_y + input_row_h * 0.5;
        let icon_size = (17.0 * scale).round();
        let icon_color = if has_error { pal.error } else { pal.accent };
        draw_lock_icon(
            pixmap,
            inner_left,
            input_cy - icon_size * 0.5,
            icon_size,
            icon_color,
        );

        // Right-aligned bordered keycap chip (`Enter` / `Verifying`).
        let chip_font_size = (11.5 * scale).round().max(9.0);
        let (chip_label, chip_fg, chip_fill, chip_stroke) = if params.verifying {
            ("Verifying", pal.accent, pal.accent_tint, pal.accent)
        } else if params.password_dot_count > 0 {
            ("Enter", pal.accent, pal.accent_tint, pal.accent)
        } else {
            ("Enter", pal.text_weak, pal.field_bg, pal.hairline)
        };
        let chip_w = self.draw_chip_right(
            pixmap,
            inner_right,
            input_cy,
            chip_label,
            chip_font_size,
            if params.password_dot_count > 0 || params.verifying {
                550.0
            } else {
                400.0
            },
            0.0,
            chip_fg,
            chip_fill,
            chip_stroke,
            pal.chip_radius,
            scale,
        );

        let input_x = inner_left + icon_size + (12.0 * scale).round();
        let input_right = (inner_right - chip_w - (12.0 * scale)).max(input_x + 24.0);
        let input_avail_w = (input_right - input_x).max(20.0);
        let input_font_size = (15.5 * scale).round().max(11.0);
        let input_baseline = input_cy + self.fonts.cap_center_offset(input_font_size);
        let caret_w = (1.8 * scale).round().max(2.0);
        let caret_h = (20.0 * scale).round();
        let caret_y = (input_cy - caret_h * 0.5).round();

        if params.verifying {
            let status_txt = ellipsize_to_width(
                &self.fonts,
                "Verifying credentials...",
                input_font_size,
                input_avail_w,
            );
            self.fonts.draw_text(
                pixmap,
                &status_txt,
                input_x,
                input_baseline,
                input_font_size,
                500.0,
                pal.accent,
            );
        } else if params.password_dot_count > 0 {
            let dot_count = params.password_dot_count.min(MAX_DISPLAYED_PASSWORD_DOTS);
            let caret_gap = (8.0 * scale).round();
            let dots_avail_w = (input_avail_w - caret_gap - caret_w).max(24.0);
            let base_r = 3.8 * scale;
            let base_step = 13.0 * scale;
            let raw_span = if dot_count > 1 {
                (dot_count - 1) as f32 * base_step + base_r * 2.0
            } else {
                base_r * 2.0
            };
            let shrink = if raw_span > dots_avail_w {
                dots_avail_w / raw_span
            } else {
                1.0
            };
            let dot_r = (base_r * shrink).max(2.0);
            let step = base_step * shrink;
            let first_cx = input_x + dot_r + 1.0;

            for idx in 0..dot_count {
                let dcx = first_cx + idx as f32 * step;
                if let Some(dot) = circle_path(dcx, input_cy, dot_r) {
                    fill_path(pixmap, &dot, pal.fg_primary);
                }
            }

            let last_dot_right = first_cx + (dot_count - 1) as f32 * step + dot_r;
            let caret_x = (last_dot_right + caret_gap)
                .min(input_right - caret_w)
                .round();
            fill_rect(pixmap, caret_x, caret_y, caret_w, caret_h, pal.accent);
        } else {
            // Crisp Super+Space vertical accent caret + weak monospace placeholder.
            fill_rect(
                pixmap,
                input_x.round(),
                caret_y,
                caret_w,
                caret_h,
                pal.accent,
            );
            let placeholder_x = input_x + caret_w + (5.0 * scale).round();
            let placeholder_w = (input_right - placeholder_x).max(16.0);
            let placeholder = ellipsize_to_width(
                &self.fonts,
                "Enter password to unlock",
                input_font_size,
                placeholder_w,
            );
            self.fonts.draw_text(
                pixmap,
                &placeholder,
                placeholder_x,
                input_baseline,
                input_font_size,
                400.0,
                pal.text_weak,
            );
        }

        // Optional Super+Space-style danger banner row directly beneath the password input.
        if let Some(err) = &params.error_message {
            let banner_y = input_band_y + input_row_h;
            let banner_r = pal.chip_radius.min(error_banner_h * 0.4);
            if let Some(banner_path) =
                rounded_rect_path(inner_left, banner_y, inner_w, error_banner_h, banner_r)
            {
                fill_path(pixmap, &banner_path, pal.error_bg);
                stroke_path(pixmap, &banner_path, pal.error_border, 1.0);
            }

            let alert_size = (14.0 * scale).round();
            let banner_cy = banner_y + error_banner_h * 0.5;
            let alert_x = inner_left + (11.0 * scale).round();
            draw_alert_icon(
                pixmap,
                alert_x,
                banner_cy - alert_size * 0.5,
                alert_size,
                pal.error,
            );

            let err_font_size = (12.5 * scale).round().max(10.0);
            let err_x = alert_x + alert_size + (9.0 * scale).round();
            let err_max_w = (inner_right - (11.0 * scale) - err_x).max(24.0);
            let truncated = ellipsize_to_width(&self.fonts, err, err_font_size, err_max_w);
            self.fonts.draw_text(
                pixmap,
                &truncated,
                err_x,
                banner_cy + self.fonts.cap_center_offset(err_font_size),
                err_font_size,
                500.0,
                pal.error,
            );
        }

        // Crisp multi-stop Hyprland gradient border painted last so hairlines tuck cleanly inside.
        draw_panel_border(pixmap, x, y, panel_w, panel_h, pal);
    }

    /// Renders a quiet, matching minimal clock card on secondary monitors.
    fn draw_secondary_panel(
        &mut self,
        pixmap: &mut Pixmap,
        wf: f32,
        hf: f32,
        scale: f32,
        params: &LockRenderParams,
    ) {
        let pal = &params.palette;
        let panel_w = (360.0 * scale).min(wf - 36.0).max(220.0);
        let pad_x = (20.0 * scale).round();
        let header_h = (38.0 * scale).round();
        let time_size = (56.0 * scale).round().max(28.0);
        let date_size = (13.5 * scale).round().max(10.0);
        let micro_size = (10.5 * scale).round().max(8.5);

        let time_metrics = self.fonts.metrics(time_size);
        let time_cap_h = if time_metrics.cap_height > 1.0 {
            time_metrics.cap_height
        } else {
            time_size * 0.72
        };
        let date_metrics = self.fonts.metrics(date_size);
        let date_h = (date_metrics.ascent + date_metrics.descent).max(date_size);

        let body_pad_v = (20.0 * scale).round();
        let date_gap = (12.0 * scale).round();
        let body_h = (body_pad_v * 2.0 + time_cap_h + date_gap + date_h).round();
        let panel_h = (header_h + 1.0 + body_h).min(hf - 28.0);

        let x = ((wf - panel_w) * 0.5).round();
        let y = ((hf - panel_h) * 0.47).max(14.0).round();

        draw_panel_surface(pixmap, x, y, panel_w, panel_h, pal);

        let inner_left = x + pad_x;
        let inner_right = x + panel_w - pad_x;

        let header_cy = y + header_h * 0.5;
        let header_baseline = header_cy + self.fonts.cap_center_offset(micro_size);
        self.fonts.draw_text_tracked(
            pixmap,
            "OMARCHY",
            inner_left,
            header_baseline,
            micro_size,
            600.0,
            1.4 * scale,
            pal.text_weak,
        );
        self.fonts.draw_text_right(
            pixmap,
            "LOCKED",
            inner_right,
            header_baseline,
            micro_size,
            500.0,
            1.0 * scale,
            pal.text_weak,
        );

        let div_y = y + header_h;
        fill_rect(pixmap, x, div_y, panel_w, 1.0, pal.hairline);

        let time_baseline = div_y + 1.0 + body_pad_v + time_cap_h;
        self.fonts.draw_text(
            pixmap,
            &params.time_text,
            inner_left,
            time_baseline,
            time_size,
            600.0,
            pal.fg_primary,
        );

        let date_baseline = time_baseline + date_gap + date_metrics.ascent;
        self.fonts.draw_text(
            pixmap,
            &params.date_text,
            inner_left,
            date_baseline,
            date_size,
            400.0,
            pal.fg_muted,
        );

        draw_panel_border(pixmap, x, y, panel_w, panel_h, pal);
    }

    /// Draws a right-aligned bordered keycap/status chip matching Super+Space's `[ Super Space ]`
    /// and `[ All apps > ]` chips, returning its total pixel width.
    #[expect(
        clippy::too_many_arguments,
        reason = "chip layout takes explicit anchor, label, typography, colors, radius, and scale"
    )]
    fn draw_chip_right(
        &mut self,
        pixmap: &mut Pixmap,
        right_x: f32,
        center_y: f32,
        label: &str,
        font_size: f32,
        weight: f32,
        tracking: f32,
        fg: [u8; 4],
        fill: [u8; 4],
        border: [u8; 4],
        radius: f32,
        scale: f32,
    ) -> f32 {
        let pad_x = (8.0 * scale).round();
        let chip_h = (22.0 * scale).round().max(font_size + 8.0);
        let text_w = self.fonts.measure_text_tracked(label, font_size, tracking);
        let chip_w = (text_w + pad_x * 2.0).round();
        let chip_x = (right_x - chip_w).round();
        let chip_y = (center_y - chip_h * 0.5).round();

        if let Some(path) =
            rounded_rect_path(chip_x, chip_y, chip_w, chip_h, radius.min(chip_h * 0.4))
        {
            fill_path(pixmap, &path, fill);
            stroke_path(pixmap, &path, border, 1.0);
        }

        let baseline = chip_y + chip_h * 0.5 + self.fonts.cap_center_offset(font_size);
        self.fonts.draw_text_tracked(
            pixmap,
            label,
            chip_x + pad_x,
            baseline,
            font_size,
            weight,
            tracking,
            fg,
        );

        chip_w
    }
}

/// Convenience function rendering a single lock surface frame into `Xrgb8888` pixels.
#[must_use]
pub fn render_lock_frame_xrgb8888(
    params: &LockRenderParams,
    wallpaper_path: Option<PathBuf>,
) -> Option<Vec<u8>> {
    let mut renderer = LockScreenRenderer::deterministic(wallpaper_path);
    renderer.render_xrgb8888(params)
}

/// Converts a premultiplied `RGBA8888` byte slice from `tiny-skia` into little-endian Wayland
/// `wl_shm::Format::Xrgb8888` (`[B, G, R, 0xFF]`).
#[must_use]
pub fn rgba_to_xrgb8888(rgba: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; rgba.len()];
    for (dst, src) in out
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(rgba.as_chunks::<4>().0.iter())
    {
        dst[0] = src[2];
        dst[1] = src[1];
        dst[2] = src[0];
        dst[3] = 0xFF;
    }
    out
}

fn ellipsize_to_width(fonts: &LockFontEngine, text: &str, size_px: f32, max_w: f32) -> String {
    if fonts.measure_text(text, size_px) <= max_w {
        return text.to_owned();
    }
    let ellipsis = "...";
    let ellipsis_w = fonts.measure_text(ellipsis, size_px);
    let budget = (max_w - ellipsis_w).max(0.0);
    let mut out = String::new();
    for ch in text.chars() {
        out.push(ch);
        if fonts.measure_text(&out, size_px) > budget {
            out.pop();
            break;
        }
    }
    out.push_str(ellipsis);
    out
}

fn skia_color(rgba: [u8; 4]) -> SkiaColor {
    SkiaColor::from_rgba8(rgba[0], rgba[1], rgba[2], rgba[3])
}

fn mix_rgb(a: [u8; 4], b: [u8; 4], t: f32) -> [u8; 4] {
    let k = t.clamp(0.0, 1.0);
    let inv = 1.0 - k;
    [
        (f32::from(a[0]) * inv + f32::from(b[0]) * k).round() as u8,
        (f32::from(a[1]) * inv + f32::from(b[1]) * k).round() as u8,
        (f32::from(a[2]) * inv + f32::from(b[2]) * k).round() as u8,
        255,
    ]
}

fn draw_panel_surface(pixmap: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, pal: &LockThemePalette) {
    let radius = pal.corner_radius.min(h * 0.25);

    // Smoothly feathered drop shadow (many low-alpha 1.5px rings avoid visible rectangular banding).
    if pal.shadow_on {
        const SHADOW_STEPS: usize = 14;
        let max_spread = 22.0f32;
        let base_alpha = if pal.is_light { 3.5f32 } else { 7.5f32 };
        for i in (0..SHADOW_STEPS).rev() {
            let t = (i + 1) as f32 / SHADOW_STEPS as f32;
            let spread = max_spread * t;
            let offset_y = 6.0 * t + 1.5;
            let alpha = ((1.0 - t * 0.82).powi(2) * base_alpha).round() as u8;
            if alpha == 0 {
                continue;
            }
            if let Some(shadow_path) = rounded_rect_path(
                x - spread * 0.65,
                y - spread * 0.25 + offset_y,
                w + spread * 1.3,
                h + spread * 0.85,
                if radius > 0.0 {
                    radius + spread * 0.35
                } else {
                    spread * 0.22
                },
            ) {
                fill_path(pixmap, &shadow_path, [0, 0, 0, alpha]);
            }
        }
    }

    // Subtle feathered ambient accent glow (soft falloff without hard concentric steps).
    if pal.glow_on {
        const GLOW_STEPS: usize = 10;
        let max_spread = 16.0f32;
        for i in (0..GLOW_STEPS).rev() {
            let t = (i + 1) as f32 / GLOW_STEPS as f32;
            let spread = max_spread * t;
            let alpha = ((1.0 - t * 0.85).powi(2) * 3.5).round() as u8;
            if alpha == 0 {
                continue;
            }
            if let Some(glow_path) = rounded_rect_path(
                x - spread,
                y - spread,
                w + spread * 2.0,
                h + spread * 2.0,
                if radius > 0.0 {
                    radius + spread * 0.4
                } else {
                    spread * 0.25
                },
            ) {
                fill_path(
                    pixmap,
                    &glow_path,
                    [
                        pal.glow_color[0],
                        pal.glow_color[1],
                        pal.glow_color[2],
                        alpha,
                    ],
                );
            }
        }
    }

    if let Some(card_path) = rounded_rect_path(x, y, w, h, radius) {
        fill_path(pixmap, &card_path, pal.card_bg);
    }
}

fn draw_panel_border(pixmap: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, pal: &LockThemePalette) {
    if !pal.panel_border {
        return;
    }

    let bw = pal
        .hyprland_border
        .as_ref()
        .map_or(1.0, |b| b.width.clamp(1.0, 3.5));
    let half = bw * 0.5;
    let bx = x + half;
    let by = y + half;
    let bw_rect = (w - bw).max(1.0);
    let bh_rect = (h - bw).max(1.0);
    let outer_r = pal.corner_radius.min(h * 0.25);
    let inner_r = if outer_r > 0.01 {
        (outer_r - half).max(0.0)
    } else {
        0.0
    };

    let Some(border_path) = rounded_rect_path(bx, by, bw_rect, bh_rect, inner_r) else {
        return;
    };

    let stroke = Stroke {
        width: bw,
        line_join: if inner_r <= 0.01 {
            LineJoin::Miter
        } else {
            LineJoin::Round
        },
        ..Stroke::default()
    };

    if let Some(border) = &pal.hyprland_border {
        if border.is_gradient() {
            let (sin, cos) = border.css_angle_radians().sin_cos();
            let (dx, dy) = (sin, -cos);
            let half_span = (0.5 * (dx.abs() * w + dy.abs() * h)).max(1.0);
            let cx = x + w * 0.5;
            let cy = y + h * 0.5;
            let len = border.colors.len();
            let denom = (len - 1) as f32;
            let stops: Vec<GradientStop> = border
                .colors
                .iter()
                .enumerate()
                .map(|(i, c)| {
                    GradientStop::new(i as f32 / denom, SkiaColor::from_rgba8(c.r, c.g, c.b, c.a))
                })
                .collect();

            if let Some(shader) = LinearGradient::new(
                Point::from_xy(cx - dx * half_span, cy - dy * half_span),
                Point::from_xy(cx + dx * half_span, cy + dy * half_span),
                stops,
                SpreadMode::Pad,
                Transform::identity(),
            ) {
                let paint = Paint {
                    shader,
                    anti_alias: inner_r > 0.01,
                    ..Paint::default()
                };
                pixmap.stroke_path(&border_path, &paint, &stroke, Transform::identity(), None);
                return;
            }
        }

        if let Some(c) = border.colors.first() {
            let mut paint = Paint::default();
            paint.set_color(SkiaColor::from_rgba8(c.r, c.g, c.b, c.a));
            paint.anti_alias = inner_r > 0.01;
            pixmap.stroke_path(&border_path, &paint, &stroke, Transform::identity(), None);
            return;
        }
    }

    let mut paint = Paint::default();
    paint.set_color(skia_color(pal.border_subtle));
    paint.anti_alias = inner_r > 0.01;
    pixmap.stroke_path(&border_path, &paint, &stroke, Transform::identity(), None);
}

/// Draws a crisp Lucide-style padlock outline icon inside `(x, y, size, size)`.
fn draw_lock_icon(pixmap: &mut Pixmap, x: f32, y: f32, size: f32, color: [u8; 4]) {
    let s = size / 24.0;
    let sw = (1.8 * s).max(1.2);
    let mut paint = Paint::default();
    paint.set_color(skia_color(color));
    paint.anti_alias = true;
    let stroke = Stroke {
        width: sw,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Stroke::default()
    };

    // Padlock body (`rect x=3 y=11 width=18 height=11 rx=2`).
    if let Some(body) = rounded_rect_path(x + 3.5 * s, y + 11.0 * s, 17.0 * s, 10.5 * s, 2.0 * s) {
        pixmap.stroke_path(&body, &paint, &stroke, Transform::identity(), None);
    }

    // Padlock shackle (`M7 11 V7 A5 5 0 0 1 17 7 V11`).
    let k = 5.0 * s * 0.552_284_8;
    let mut pb = PathBuilder::new();
    pb.move_to(x + 7.0 * s, y + 11.0 * s);
    pb.line_to(x + 7.0 * s, y + 7.5 * s);
    pb.cubic_to(
        x + 7.0 * s,
        y + 7.5 * s - k,
        x + 12.0 * s - k,
        y + 2.5 * s,
        x + 12.0 * s,
        y + 2.5 * s,
    );
    pb.cubic_to(
        x + 12.0 * s + k,
        y + 2.5 * s,
        x + 17.0 * s,
        y + 7.5 * s - k,
        x + 17.0 * s,
        y + 7.5 * s,
    );
    pb.line_to(x + 17.0 * s, y + 11.0 * s);
    if let Some(shackle) = pb.finish() {
        pixmap.stroke_path(&shackle, &paint, &stroke, Transform::identity(), None);
    }
}

/// Draws a crisp Lucide-style alert-circle icon inside `(x, y, size, size)`.
fn draw_alert_icon(pixmap: &mut Pixmap, x: f32, y: f32, size: f32, color: [u8; 4]) {
    let s = size / 24.0;
    let sw = (1.8 * s).max(1.2);
    let mut paint = Paint::default();
    paint.set_color(skia_color(color));
    paint.anti_alias = true;
    let stroke = Stroke {
        width: sw,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Stroke::default()
    };

    if let Some(ring) = circle_path(x + 12.0 * s, y + 12.0 * s, 9.5 * s) {
        pixmap.stroke_path(&ring, &paint, &stroke, Transform::identity(), None);
    }
    let mut pb = PathBuilder::new();
    pb.move_to(x + 12.0 * s, y + 7.5 * s);
    pb.line_to(x + 12.0 * s, y + 12.5 * s);
    if let Some(bar) = pb.finish() {
        pixmap.stroke_path(&bar, &paint, &stroke, Transform::identity(), None);
    }
    if let Some(dot) = circle_path(x + 12.0 * s, y + 16.3 * s, (1.1 * s).max(0.9)) {
        fill_path(pixmap, &dot, color);
    }
}

fn fill_rect(pixmap: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, color: [u8; 4]) {
    let Some(rect) =
        tiny_skia::Rect::from_xywh(x.round(), y.round(), w.round().max(1.0), h.round().max(1.0))
    else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color(skia_color(color));
    paint.anti_alias = false;
    pixmap.fill_rect(rect, &paint, Transform::identity(), None);
}

fn fill_path(pixmap: &mut Pixmap, path: &SkiaPath, color: [u8; 4]) {
    let mut paint = Paint::default();
    paint.set_color(skia_color(color));
    paint.anti_alias = true;
    pixmap.fill_path(path, &paint, FillRule::Winding, Transform::identity(), None);
}

fn stroke_path(pixmap: &mut Pixmap, path: &SkiaPath, color: [u8; 4], width: f32) {
    let mut paint = Paint::default();
    paint.set_color(skia_color(color));
    paint.anti_alias = true;
    let stroke = Stroke {
        width: width.max(0.5),
        ..Stroke::default()
    };
    pixmap.stroke_path(path, &paint, &stroke, Transform::identity(), None);
}

fn circle_path(cx: f32, cy: f32, r: f32) -> Option<SkiaPath> {
    PathBuilder::from_circle(cx, cy, r)
}

fn rounded_rect_path(x: f32, y: f32, w: f32, h: f32, radius: f32) -> Option<SkiaPath> {
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let r = radius.clamp(0.0, (w.min(h)) * 0.5);
    if r <= 0.01 {
        let rect = tiny_skia::Rect::from_xywh(x, y, w, h)?;
        return Some(PathBuilder::from_rect(rect));
    }

    // Standard cubic Bezier quarter-circle control-point factor (`4/3 * (sqrt(2) - 1)`).
    let k = r * 0.552_284_8;
    let x1 = x + w;
    let y1 = y + h;

    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(x1 - r, y);
    pb.cubic_to(x1 - r + k, y, x1, y + r - k, x1, y + r);
    pb.line_to(x1, y1 - r);
    pb.cubic_to(x1, y1 - r + k, x1 - r + k, y1, x1 - r, y1);
    pb.line_to(x + r, y1);
    pb.cubic_to(x + r - k, y1, x, y1 - r + k, x, y1 - r);
    pb.line_to(x, y + r);
    pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    pb.close();
    pb.finish()
}

// ================================================================================================
// Native Wayland `ext-session-lock-v1` Runtime
// ================================================================================================

/// Live configuration snapshot read when a lock session starts or updates theme.
#[derive(Clone, Debug)]
pub struct LockRuntimeConfig {
    pub palette: LockThemePalette,
    pub wallpaper_path: Option<PathBuf>,
    pub username: String,
}

impl Default for LockRuntimeConfig {
    fn default() -> Self {
        Self {
            palette: LockThemePalette::dark_fallback(),
            wallpaper_path: resolve_default_wallpaper_path(),
            username: current_username().unwrap_or_else(|| "user".to_owned()),
        }
    }
}

enum LockerCommand {
    Wake,
    PamFinished(PamAuthResult),
    UpdateTheme(LockThemePalette),
    UpdateWallpaper(Option<PathBuf>),
    Shutdown,
}

struct ActiveWorker {
    id: u64,
    tx: Sender<LockerCommand>,
    join_handle: Option<thread::JoinHandle<()>>,
}

type LockChangeSubscriber = Arc<dyn Fn(bool) + Send + Sync>;

fn notify_lock_state_change(
    subscribers: &Arc<Mutex<Vec<LockChangeSubscriber>>>,
    last_notified_locked: &Arc<AtomicBool>,
    locked: bool,
) {
    if last_notified_locked.swap(locked, Ordering::AcqRel) == locked {
        return;
    }
    let subs: Vec<LockChangeSubscriber> = subscribers
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    for cb in subs {
        cb(locked);
    }
}

/// RAII cleanup guard for the session lock worker thread: ensures stale outputs are cleared,
/// panics record a runtime error, `worker_slot` is only cleared if it still holds `my_id`, and
/// lock-state subscribers are notified when the session transitions back to unlocked.
struct WorkerCleanupGuard {
    worker_slot: Arc<Mutex<Option<ActiveWorker>>>,
    state: Arc<Mutex<LockStateMachine>>,
    subscribers: Arc<Mutex<Vec<LockChangeSubscriber>>>,
    last_notified_locked: Arc<AtomicBool>,
    my_id: u64,
    completed: bool,
}

impl Drop for WorkerCleanupGuard {
    fn drop(&mut self) {
        let locked_now = {
            let mut sm = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            sm.clear_outputs();
            if !self.completed {
                sm.on_runtime_error("native session lock worker panicked unexpectedly");
            } else if sm.is_locked() {
                sm.on_compositor_finished();
            }
            sm.is_locked()
        };
        let mut guard = self
            .worker_slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.as_ref().is_some_and(|active| active.id == self.my_id) {
            let _ = guard.take();
        }
        drop(guard);
        if !locked_now {
            notify_lock_state_change(&self.subscribers, &self.last_notified_locked, false);
        }
    }
}

/// Thread-safe handle managing RuneShell's native Wayland `ext-session-lock-v1` locker.
///
/// Connects to Wayland on demand when [`Self::lock`] is called and tears down the worker thread
/// cleanly after unlock + `wl_display.sync` roundtrip, keeping idle memory and CPU overhead at zero.
#[derive(Clone)]
pub struct NativeSessionLocker {
    state: Arc<Mutex<LockStateMachine>>,
    authenticator: Arc<dyn PamAuthenticator>,
    config: Arc<Mutex<LockRuntimeConfig>>,
    worker: Arc<Mutex<Option<ActiveWorker>>>,
    next_worker_id: Arc<AtomicU64>,
    subscribers: Arc<Mutex<Vec<LockChangeSubscriber>>>,
    last_notified_locked: Arc<AtomicBool>,
}

impl NativeSessionLocker {
    /// Creates a [`NativeSessionLocker`] backed by [`SystemPamAuthenticator::with_default_service`].
    #[must_use]
    pub fn new() -> Self {
        let auth = Arc::new(SystemPamAuthenticator::with_default_service());
        Self::with_authenticator(auth, LockRuntimeConfig::default())
    }

    /// Creates a [`NativeSessionLocker`] with an explicit [`PamAuthenticator`] and config.
    #[must_use]
    pub fn with_authenticator(
        authenticator: Arc<dyn PamAuthenticator>,
        config: LockRuntimeConfig,
    ) -> Self {
        let pam_configured = authenticator.is_configured();
        Self {
            state: Arc::new(Mutex::new(LockStateMachine::new(pam_configured))),
            authenticator,
            config: Arc::new(Mutex::new(config)),
            worker: Arc::new(Mutex::new(None)),
            next_worker_id: Arc::new(AtomicU64::new(0)),
            subscribers: Arc::new(Mutex::new(Vec::new())),
            last_notified_locked: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Registers a callback fired whenever the session lock transitions between unlocked (`false`)
    /// and locked (`true`), invoked outside internal state locks.
    pub fn on_lock_change(&self, cb: impl Fn(bool) + Send + Sync + 'static) {
        self.subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(Arc::new(cb));
    }

    /// Deterministic offline helper for unit tests to drive a `false -> true` or `true -> false`
    /// lock transition and fire registered [`Self::on_lock_change`] callbacks without Wayland.
    #[cfg(test)]
    pub(crate) fn simulate_lock_transition_for_test(&self, locked: bool) {
        let now_locked = {
            let mut sm = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if locked {
                sm.set_pam_configured(true);
                let _ = sm.request_lock();
                sm.on_compositor_locked();
            } else {
                sm.on_compositor_finished();
            }
            sm.is_locked()
        };
        notify_lock_state_change(&self.subscribers, &self.last_notified_locked, now_locked);
    }

    /// Updates the theme palette used for future and in-progress lock renders.
    pub fn set_theme(&self, theme: &ShellTheme) {
        let palette = LockThemePalette::from_shell_theme(theme);
        self.config
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .palette = palette.clone();
        if let Some(worker) = self
            .worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
        {
            let _ = worker.tx.send(LockerCommand::UpdateTheme(palette));
        }
    }

    /// Updates the wallpaper path rendered behind the lock screen.
    pub fn set_wallpaper_path(&self, path: Option<PathBuf>) {
        self.config
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .wallpaper_path = path.clone();
        if let Some(worker) = self
            .worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
        {
            let _ = worker.tx.send(LockerCommand::UpdateWallpaper(path));
        }
    }

    /// Returns a snapshot of current lock status (`omarchy-shell lock status`).
    #[must_use]
    pub fn status(&self) -> LockStatusSnapshot {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .status_snapshot()
    }

    /// Returns the JSON status string for `omarchy-shell lock status`.
    #[must_use]
    pub fn status_json(&self) -> String {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .status_json()
    }

    /// Returns `"true"` if locked or locking, `"false"` otherwise (`omarchy-shell lock isLocked`).
    #[must_use]
    pub fn is_locked_reply(&self) -> &'static str {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_locked_reply()
    }

    /// Wakes and repaints the lock screen immediately (`omarchy-shell lock wake`).
    #[must_use]
    pub fn wake(&self) -> &'static str {
        let reply = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .wake_reply();
        if reply == "ok"
            && let Some(worker) = self
                .worker
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_ref()
        {
            let _ = worker.tx.send(LockerCommand::Wake);
        }
        reply
    }

    /// Initiates a native Wayland `ext-session-lock-v1` lock (`omarchy-shell lock lock`).
    #[must_use]
    pub fn lock(&self) -> LockRequestReply {
        let pam_ok = self.authenticator.is_configured();
        let reply = {
            let mut sm = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            sm.set_pam_configured(pam_ok);
            sm.request_lock()
        };

        match reply {
            LockRequestReply::MissingPam | LockRequestReply::Failed => return reply,
            LockRequestReply::AlreadyLocked => {
                if let Some(worker) = self
                    .worker
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .as_ref()
                {
                    let _ = worker.tx.send(LockerCommand::Wake);
                }
                return reply;
            }
            LockRequestReply::Started => {}
        }

        // Join any previous worker (bounded by its unlock roundtrip) BEFORE connecting a new
        // Wayland lock client so two connections never race on `ext_session_lock_v1`.
        let previous = self
            .worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(mut old) = previous
            && let Some(jh) = old.join_handle.take()
        {
            let _ = jh.join();
        }

        let (tx, rx) = channel::channel::<LockerCommand>();
        let worker_tx = tx.clone();
        let state = Arc::clone(&self.state);
        let auth = Arc::clone(&self.authenticator);
        let cfg = self
            .config
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let worker_slot = Arc::clone(&self.worker);
        let subscribers = Arc::clone(&self.subscribers);
        let last_notified_locked = Arc::clone(&self.last_notified_locked);
        let my_id = self
            .next_worker_id
            .fetch_add(1, Ordering::AcqRel)
            .wrapping_add(1);

        // Notify subscribers of `locked = true` before spawning the worker so fast worker
        // teardown/error transitions can never outrace the initial lock notification.
        notify_lock_state_change(&self.subscribers, &self.last_notified_locked, true);

        let mut worker_guard = self
            .worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        match thread::Builder::new()
            .name("runeshell-lock".to_owned())
            .spawn(move || {
                let mut cleanup = WorkerCleanupGuard {
                    worker_slot,
                    state: Arc::clone(&state),
                    subscribers: Arc::clone(&subscribers),
                    last_notified_locked: Arc::clone(&last_notified_locked),
                    my_id,
                    completed: false,
                };
                if let Err(err) = run_wayland_session_lock(
                    state.clone(),
                    auth,
                    cfg,
                    rx,
                    worker_tx,
                    Arc::clone(&subscribers),
                    Arc::clone(&last_notified_locked),
                ) {
                    tracing::error!(error = %err, "native Wayland session lock runtime failed");
                    state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .on_runtime_error(err.to_string());
                }
                cleanup.completed = true;
            }) {
            Ok(join_handle) => {
                *worker_guard = Some(ActiveWorker {
                    id: my_id,
                    tx,
                    join_handle: Some(join_handle),
                });
                LockRequestReply::Started
            }
            Err(err) => {
                drop(worker_guard);
                self.state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .on_runtime_error(format!("failed to spawn lock thread: {err}"));
                notify_lock_state_change(&self.subscribers, &self.last_notified_locked, false);
                LockRequestReply::Failed
            }
        }
    }

    /// Requests clean shutdown of any active lock worker thread (used on process teardown).
    pub fn shutdown(&self) {
        let active = self
            .worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(mut worker) = active {
            let _ = worker.tx.send(LockerCommand::Shutdown);
            if let Some(jh) = worker.join_handle.take() {
                let _ = jh.join();
            }
        }
    }
}

impl Default for NativeSessionLocker {
    fn default() -> Self {
        Self::new()
    }
}

/// Safe `wl_shm` backing buffer backed by `memfd_create` (with `tempfile` fallback), tracking
/// compositor ownership via `busy: Arc<AtomicBool>` cleared on `wl_buffer::Event::Release`.
struct ShmFrameBuffer {
    file: File,
    pool: WlShmPool,
    buffer: WlBuffer,
    width: u32,
    height: u32,
    byte_len: usize,
    busy: Arc<AtomicBool>,
}

impl ShmFrameBuffer {
    fn create(
        shm: &WlShm,
        qh: &QueueHandle<WaylandLockState>,
        width: u32,
        height: u32,
    ) -> Option<Self> {
        let w = width.max(1);
        let h = height.max(1);
        let stride = w.checked_mul(4)?;
        let byte_len = stride.checked_mul(h)? as usize;
        let size_i32 = i32::try_from(byte_len).ok()?;
        let w_i32 = i32::try_from(w).ok()?;
        let h_i32 = i32::try_from(h).ok()?;
        let stride_i32 = i32::try_from(stride).ok()?;

        let file = create_shm_backing_file(byte_len)?;
        let busy = Arc::new(AtomicBool::new(false));
        let pool = shm.create_pool(file.as_fd(), size_i32, qh, ());
        let buffer = pool.create_buffer(
            0,
            w_i32,
            h_i32,
            stride_i32,
            wl_shm::Format::Xrgb8888,
            qh,
            Arc::clone(&busy),
        );
        Some(Self {
            file,
            pool,
            buffer,
            width: w,
            height: h,
            byte_len,
            busy,
        })
    }

    fn is_busy(&self) -> bool {
        self.busy.load(Ordering::Acquire)
    }

    fn mark_busy(&self) {
        self.busy.store(true, Ordering::Release);
    }

    fn write_pixels(&mut self, pixels: &[u8]) -> bool {
        if pixels.len() != self.byte_len || self.is_busy() {
            return false;
        }
        self.file.seek(SeekFrom::Start(0)).is_ok()
            && self.file.write_all(pixels).is_ok()
            && self.file.flush().is_ok()
    }

    fn destroy(self) {
        self.buffer.destroy();
        self.pool.destroy();
    }
}

fn create_shm_backing_file(byte_len: usize) -> Option<File> {
    let file = memfd_create("runeshell-lock-shm", MemfdFlags::CLOEXEC)
        .map(File::from)
        .or_else(|_| tempfile::tempfile())
        .ok()?;
    file.set_len(byte_len as u64).ok()?;
    Some(file)
}

struct OutputSlot {
    global_name: u32,
    wl_output: WlOutput,
    name: String,
    width: u32,
    height: u32,
}

struct LockSurfaceSlot {
    output_id: u32,
    surface: WlSurface,
    lock_surface: ExtSessionLockSurfaceV1,
    configured_size: Option<(u32, u32)>,
    /// Reusable double-buffered pool matching `configured_size`.
    buffers: Vec<ShmFrameBuffer>,
    /// Buffers from a previous size still held by the compositor; destroyed on `Release`.
    retired_buffers: Vec<ShmFrameBuffer>,
}

impl LockSurfaceSlot {
    fn reap_retired(&mut self) {
        let mut still_busy = Vec::new();
        for buf in self.retired_buffers.drain(..) {
            if buf.is_busy() {
                still_busy.push(buf);
            } else {
                buf.destroy();
            }
        }
        self.retired_buffers = still_busy;
    }

    fn retire_mismatched_buffers(&mut self, width: u32, height: u32) {
        let mut matching = Vec::new();
        for buf in self.buffers.drain(..) {
            if buf.width == width && buf.height == height {
                matching.push(buf);
            } else if buf.is_busy() {
                self.retired_buffers.push(buf);
            } else {
                buf.destroy();
            }
        }
        self.buffers = matching;
        self.reap_retired();
    }

    fn acquire_free_buffer_index(
        &mut self,
        shm: &WlShm,
        qh: &QueueHandle<WaylandLockState>,
        width: u32,
        height: u32,
    ) -> Option<usize> {
        self.retire_mismatched_buffers(width, height);
        if let Some(idx) = self.buffers.iter().position(|b| !b.is_busy()) {
            return Some(idx);
        }
        // Cap pool size (2 steady-state buffers, up to 3 transiently if compositor delays Release).
        if self.buffers.len() >= 3 {
            return None;
        }
        let fresh = ShmFrameBuffer::create(shm, qh, width, height)?;
        self.buffers.push(fresh);
        Some(self.buffers.len() - 1)
    }

    fn destroy(mut self) {
        self.lock_surface.destroy();
        self.surface.destroy();
        for buf in self.buffers.drain(..) {
            buf.destroy();
        }
        for buf in self.retired_buffers.drain(..) {
            buf.destroy();
        }
    }
}

const DEFAULT_KEY_REPEAT_RATE: i32 = 25;
const DEFAULT_KEY_REPEAT_DELAY_MS: i32 = 400;

struct WaylandLockState {
    conn: Connection,
    loop_handle: LoopHandle<'static, WaylandLockState>,
    shared: Arc<Mutex<LockStateMachine>>,
    subscribers: Arc<Mutex<Vec<LockChangeSubscriber>>>,
    last_notified_locked: Arc<AtomicBool>,
    authenticator: Arc<dyn PamAuthenticator>,
    cmd_tx: Sender<LockerCommand>,
    palette: LockThemePalette,
    username: String,
    renderer: LockScreenRenderer,

    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    seat: Option<WlSeat>,
    keyboard: Option<WlKeyboard>,
    pointer: Option<WlPointer>,
    lock_manager: Option<ExtSessionLockManagerV1>,
    session_lock: Option<ExtSessionLockV1>,
    received_locked_event: bool,
    unlock_sync_started: Option<Instant>,
    unlock_sync_cb: Option<WlCallback>,
    should_exit: bool,

    outputs: BTreeMap<u32, OutputSlot>,
    surfaces: HashMap<u32, LockSurfaceSlot>,
    xkb_context: xkb::Context,
    xkb_keymap: Option<xkb::Keymap>,
    xkb_state: Option<xkb::State>,
    repeat_rate: i32,
    repeat_delay_ms: i32,
    repeat_key: Option<u32>,
    repeat_timer_token: Option<RegistrationToken>,
    compositor_sends_repeat: bool,
}

impl WaylandLockState {
    fn ensure_default_keymap(&mut self) {
        if self.xkb_state.is_some() {
            return;
        }
        if let Some(keymap) = xkb::Keymap::new_from_names(
            &self.xkb_context,
            "",
            "",
            "",
            "",
            None,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        ) {
            let xkb_state = xkb::State::new(&keymap);
            self.xkb_keymap = Some(keymap);
            self.xkb_state = Some(xkb_state);
        }
    }

    fn cancel_key_repeat(&mut self) {
        self.repeat_key = None;
        if let Some(token) = self.repeat_timer_token.take() {
            self.loop_handle.remove(token);
        }
    }

    fn arm_key_repeat(&mut self, key: u32, qh: &QueueHandle<Self>) {
        self.cancel_key_repeat();
        if self.compositor_sends_repeat || self.repeat_rate <= 0 {
            return;
        }
        let keycode = xkb::Keycode::new(key.saturating_add(8));
        let Some(keymap) = &self.xkb_keymap else {
            return;
        };
        if !keymap.key_repeats(keycode) {
            return;
        }
        if let Some(xkb_state) = &self.xkb_state {
            let sym = xkb_state.key_get_one_sym(keycode);
            if matches!(
                sym,
                xkb::Keysym::Return | xkb::Keysym::KP_Enter | xkb::Keysym::Escape
            ) {
                return;
            }
        }

        let delay = Duration::from_millis(self.repeat_delay_ms.max(0) as u64);
        let period_ns = (1_000_000_000u64 / (self.repeat_rate as u64)).max(1_000_000);
        let period = Duration::from_nanos(period_ns);
        let qh_rep = qh.clone();

        if let Ok(token) =
            self.loop_handle
                .insert_source(Timer::from_duration(delay), move |_, _, st| {
                    if st.repeat_key != Some(key) || st.should_exit {
                        st.repeat_timer_token = None;
                        return TimeoutAction::Drop;
                    }
                    st.handle_key_press(key, true, &qh_rep);
                    if st.repeat_key == Some(key) && !st.should_exit {
                        TimeoutAction::ToDuration(period)
                    } else {
                        st.repeat_timer_token = None;
                        TimeoutAction::Drop
                    }
                })
        {
            self.repeat_key = Some(key);
            self.repeat_timer_token = Some(token);
        }
    }

    fn handle_key_press(&mut self, key: u32, is_repeat: bool, qh: &QueueHandle<Self>) {
        self.ensure_default_keymap();
        let Some(xkb_state) = &self.xkb_state else {
            return;
        };
        // Wayland delivers Linux evdev keycodes; XKB keycodes are `evdev + 8`.
        let keycode = xkb::Keycode::new(key.saturating_add(8));
        let keysym = xkb_state.key_get_one_sym(keycode);
        let ctrl = xkb_state.mod_name_is_active(xkb::MOD_NAME_CTRL, xkb::STATE_MODS_EFFECTIVE);
        let alt = xkb_state.mod_name_is_active(xkb::MOD_NAME_ALT, xkb::STATE_MODS_EFFECTIVE);
        let logo = xkb_state.mod_name_is_active(xkb::MOD_NAME_LOGO, xkb::STATE_MODS_EFFECTIVE);

        match keysym {
            xkb::Keysym::Return | xkb::Keysym::KP_Enter if !is_repeat => {
                self.cancel_key_repeat();
                let submitted = self
                    .shared
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .on_submit();
                if let Some(secret) = submitted {
                    self.repaint_primary_surface(qh);
                    self.spawn_pam_auth(secret);
                }
            }
            xkb::Keysym::BackSpace => {
                let changed = if ctrl {
                    self.shared
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .on_clear()
                } else {
                    self.shared
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .on_backspace()
                };
                if changed {
                    self.repaint_primary_surface(qh);
                }
            }
            xkb::Keysym::Escape if !is_repeat => {
                self.cancel_key_repeat();
                let changed = self
                    .shared
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .on_clear();
                if changed {
                    self.repaint_primary_surface(qh);
                }
            }
            xkb::Keysym::u | xkb::Keysym::U | xkb::Keysym::w | xkb::Keysym::W if ctrl => {
                let changed = self
                    .shared
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .on_clear();
                if changed {
                    self.repaint_primary_surface(qh);
                }
            }
            _ if !ctrl && !alt && !logo => {
                let text = xkb_state.key_get_utf8(keycode);
                let mut changed = false;
                {
                    let mut sm = self
                        .shared
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    for ch in text.chars() {
                        if sm.on_char(ch) {
                            changed = true;
                        }
                    }
                }
                let mut text_bytes = text.into_bytes();
                zeroize_bytes(&mut text_bytes);
                if changed {
                    self.repaint_primary_surface(qh);
                }
            }
            _ => {}
        }
    }

    fn create_surface_for_output(&mut self, output_id: u32, qh: &QueueHandle<Self>) {
        if self.surfaces.contains_key(&output_id) {
            return;
        }
        let (Some(compositor), Some(lock), Some(out)) = (
            &self.compositor,
            &self.session_lock,
            self.outputs.get(&output_id),
        ) else {
            return;
        };

        let surface = compositor.create_surface(qh, ());
        let lock_surface = lock.get_lock_surface(&surface, &out.wl_output, qh, output_id);
        // Per `ext-session-lock-v1`: NEVER commit before receiving & acking the first `configure`.
        self.surfaces.insert(
            output_id,
            LockSurfaceSlot {
                output_id,
                surface,
                lock_surface,
                configured_size: None,
                buffers: Vec::new(),
                retired_buffers: Vec::new(),
            },
        );
    }

    fn reap_retired_buffers(&mut self) {
        for slot in self.surfaces.values_mut() {
            slot.reap_retired();
        }
    }

    fn render_and_commit_surface(&mut self, output_id: u32, qh: &QueueHandle<Self>) {
        let Some(shm) = self.shm.clone() else {
            return;
        };
        let Some((width, height)) = self
            .surfaces
            .get(&output_id)
            .and_then(|s| s.configured_size)
        else {
            return;
        };

        let (is_primary, dot_count, caps_lock, verifying, error_message) = {
            let sm = self
                .shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (
                sm.primary_output_id() == Some(output_id),
                sm.password_char_count(),
                sm.caps_lock(),
                sm.is_authenticating(),
                sm.error_message().map(str::to_owned),
            )
        };

        let now = Local::now();
        let params = LockRenderParams {
            width,
            height,
            is_primary,
            time_text: now.format("%H:%M").to_string(),
            date_text: now.format("%A, %B %-d").to_string(),
            username: self.username.clone(),
            password_dot_count: dot_count,
            caps_lock,
            verifying,
            error_message,
            palette: self.palette.clone(),
        };

        let Some(pixels) = self.renderer.render_xrgb8888(&params) else {
            return;
        };

        let Some(slot) = self.surfaces.get_mut(&output_id) else {
            return;
        };
        let Some(buf_idx) = slot.acquire_free_buffer_index(&shm, qh, width, height) else {
            tracing::warn!(
                output_id,
                width,
                height,
                "skipping lock surface repaint: no free wl_shm buffer available"
            );
            return;
        };
        let buf = &mut slot.buffers[buf_idx];
        if !buf.write_pixels(&pixels) {
            return;
        }
        buf.mark_busy();
        slot.surface.attach(Some(&buf.buffer), 0, 0);
        slot.surface
            .damage_buffer(0, 0, width as i32, height as i32);
        slot.surface.commit();

        // Flush the commit to the compositor BEFORE marking the output committed so
        // `omarchy-system-sleep-lock` never observes `"secure": true` while the buffer is still
        // buffered in userspace.
        let _ = self.conn.flush();

        self.shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .on_surface_committed(output_id);
    }

    fn repaint_all_surfaces(&mut self, qh: &QueueHandle<Self>) {
        let ids: Vec<u32> = self.surfaces.keys().copied().collect();
        for id in ids {
            self.render_and_commit_surface(id, qh);
        }
    }

    fn repaint_primary_surface(&mut self, qh: &QueueHandle<Self>) {
        let primary = self
            .shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .primary_output_id();
        if let Some(id) = primary {
            self.render_and_commit_surface(id, qh);
        }
    }

    fn spawn_pam_auth(&self, secret: SecretBuffer) {
        let auth = Arc::clone(&self.authenticator);
        let username = self.username.clone();
        let tx = self.cmd_tx.clone();
        if let Err(err) = thread::Builder::new()
            .name("runeshell-pam".to_owned())
            .spawn(move || {
                let result = auth.authenticate(&username, secret.as_bytes());
                drop(secret);
                let _ = tx.send(LockerCommand::PamFinished(result));
            })
        {
            let _ = self
                .cmd_tx
                .send(LockerCommand::PamFinished(PamAuthResult::Error(format!(
                    "failed to start PAM worker: {err}"
                ))));
        }
    }

    /// Explicit unlock path invoked ONLY after PAM authentication succeeds.
    fn destroy_surfaces_and_unlock(&mut self) {
        self.cancel_key_repeat();
        if let Some(lock) = self.session_lock.take()
            && self.received_locked_event
        {
            lock.unlock_and_destroy();
        }
        let drained: Vec<LockSurfaceSlot> = self.surfaces.drain().map(|(_, s)| s).collect();
        for slot in drained {
            slot.destroy();
        }
    }

    /// Cleanup path invoked after `ext_session_lock_v1::Event::Finished` or pre-lock shutdown.
    ///
    /// NEVER sends `unlock_and_destroy()`; only calls `lock.destroy()` if `Event::Locked` was
    /// never received (calling `destroy()` after `Locked` is a protocol error).
    fn destroy_surfaces_after_finished(&mut self) {
        self.cancel_key_repeat();
        if let Some(lock) = self.session_lock.take()
            && !self.received_locked_event
        {
            lock.destroy();
        }
        let drained: Vec<LockSurfaceSlot> = self.surfaces.drain().map(|(_, s)| s).collect();
        for slot in drained {
            slot.destroy();
        }
    }

    fn cleanup_globals(&mut self) {
        self.cancel_key_repeat();
        if let Some(kb) = self.keyboard.take()
            && kb.version() >= 3
        {
            kb.release();
        }
        if let Some(ptr) = self.pointer.take()
            && ptr.version() >= 3
        {
            ptr.release();
        }
        if let Some(seat) = self.seat.take()
            && seat.version() >= 5
        {
            seat.release();
        }
        for (_, out) in std::mem::take(&mut self.outputs) {
            if out.wl_output.version() >= 3 {
                out.wl_output.release();
            }
        }
        if let Some(mgr) = self.lock_manager.take() {
            mgr.destroy();
        }
    }
}

fn duration_until_next_minute() -> Duration {
    let now = Local::now();
    let secs_into_min = now.timestamp().rem_euclid(60) as u64;
    let remaining = 60u64.saturating_sub(secs_into_min).max(1);
    Duration::from_secs(remaining)
}

fn run_wayland_session_lock(
    shared: Arc<Mutex<LockStateMachine>>,
    authenticator: Arc<dyn PamAuthenticator>,
    cfg: LockRuntimeConfig,
    rx: channel::Channel<LockerCommand>,
    cmd_tx: Sender<LockerCommand>,
    subscribers: Arc<Mutex<Vec<LockChangeSubscriber>>>,
    last_notified_locked: Arc<AtomicBool>,
) -> anyhow::Result<()> {
    // Clear any stale `wl_output` global IDs from a previous Wayland connection before discovery.
    shared
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clear_outputs();

    let conn = Connection::connect_to_env()
        .map_err(|err| anyhow::anyhow!("failed to connect to Wayland display: {err}"))?;
    let mut event_queue = conn.new_event_queue::<WaylandLockState>();
    let qh = event_queue.handle();

    let display = conn.display();
    let _registry = display.get_registry(&qh, ());

    let mut event_loop: EventLoop<'static, WaylandLockState> = EventLoop::try_new()?;
    let loop_handle = event_loop.handle();

    let mut state = WaylandLockState {
        conn: conn.clone(),
        loop_handle: loop_handle.clone(),
        shared,
        subscribers,
        last_notified_locked,
        authenticator,
        cmd_tx,
        palette: cfg.palette,
        username: cfg.username,
        renderer: LockScreenRenderer::new(cfg.wallpaper_path),
        compositor: None,
        shm: None,
        seat: None,
        keyboard: None,
        pointer: None,
        lock_manager: None,
        session_lock: None,
        received_locked_event: false,
        unlock_sync_started: None,
        unlock_sync_cb: None,
        should_exit: false,
        outputs: BTreeMap::new(),
        surfaces: HashMap::new(),
        xkb_context: xkb::Context::new(xkb::CONTEXT_NO_FLAGS),
        xkb_keymap: None,
        xkb_state: None,
        repeat_rate: DEFAULT_KEY_REPEAT_RATE,
        repeat_delay_ms: DEFAULT_KEY_REPEAT_DELAY_MS,
        repeat_key: None,
        repeat_timer_token: None,
        compositor_sends_repeat: false,
    };
    state.ensure_default_keymap();

    // Roundtrip 1 binds globals (`ext_session_lock_manager_v1`, `wl_compositor`, `wl_shm`,
    // `wl_seat`, `wl_output`s); Roundtrip 2 receives output metadata and seat capabilities.
    event_queue.roundtrip(&mut state)?;
    event_queue.roundtrip(&mut state)?;

    let Some(lock_manager) = state.lock_manager.clone() else {
        state.cleanup_globals();
        anyhow::bail!("Wayland compositor does not advertise ext_session_lock_manager_v1");
    };
    if state.compositor.is_none() || state.shm.is_none() {
        state.cleanup_globals();
        anyhow::bail!("Wayland compositor is missing wl_compositor or wl_shm");
    }

    // Immediately request the session lock and create lock surfaces for all present outputs.
    let session_lock = lock_manager.lock(&qh, ());
    state.session_lock = Some(session_lock);
    let initial_outputs: Vec<u32> = state.outputs.keys().copied().collect();
    for out_id in initial_outputs {
        state.create_surface_for_output(out_id, &qh);
    }
    let _ = conn.flush();

    let qh_cmd = qh.clone();
    let display_for_cmd = display.clone();

    loop_handle
        .insert_source(rx, move |event, _, st| match event {
            channel::Event::Msg(LockerCommand::Wake) => {
                st.repaint_all_surfaces(&qh_cmd);
            }
            channel::Event::Msg(LockerCommand::UpdateTheme(palette)) => {
                st.palette = palette;
                st.repaint_all_surfaces(&qh_cmd);
            }
            channel::Event::Msg(LockerCommand::UpdateWallpaper(path)) => {
                st.renderer.set_wallpaper_path(path);
                st.repaint_all_surfaces(&qh_cmd);
            }
            channel::Event::Msg(LockerCommand::PamFinished(result)) => {
                let outcome = st
                    .shared
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .on_pam_result(result);
                match outcome {
                    LockAuthOutcome::Unlock => {
                        st.destroy_surfaces_and_unlock();
                        notify_lock_state_change(&st.subscribers, &st.last_notified_locked, false);
                        // Per `ext-session-lock-v1`: perform a `wl_display.sync` roundtrip after
                        // `unlock_and_destroy` so the compositor is guaranteed to process the
                        // unlock before this Wayland connection closes.
                        st.unlock_sync_cb = Some(display_for_cmd.sync(&qh_cmd, ()));
                        st.unlock_sync_started = Some(Instant::now());
                    }
                    LockAuthOutcome::Failed
                    | LockAuthOutcome::LockedOut
                    | LockAuthOutcome::Error => {
                        st.repaint_primary_surface(&qh_cmd);
                    }
                    LockAuthOutcome::Ignored => {}
                }
            }
            channel::Event::Msg(LockerCommand::Shutdown) | channel::Event::Closed => {
                st.cancel_key_repeat();
                if !st.received_locked_event && st.session_lock.is_some() {
                    st.destroy_surfaces_after_finished();
                }
                st.should_exit = true;
            }
        })
        .map_err(|err| anyhow::anyhow!("failed to insert lock command source: {err}"))?;

    // Minute-aligned clock refresh timer while locked.
    let qh_timer = qh.clone();
    loop_handle
        .insert_source(
            Timer::from_duration(duration_until_next_minute()),
            move |_, _, st| {
                st.repaint_all_surfaces(&qh_timer);
                TimeoutAction::ToDuration(duration_until_next_minute())
            },
        )
        .map_err(|err| anyhow::anyhow!("failed to insert lock clock timer: {err}"))?;

    WaylandSource::new(conn.clone(), event_queue)
        .insert(loop_handle)
        .map_err(|err| anyhow::anyhow!("failed to insert Wayland source: {err}"))?;

    while !state.should_exit {
        let _ = conn.flush();
        let timeout = state
            .unlock_sync_started
            .map(|started| Duration::from_secs(2).saturating_sub(started.elapsed()));
        event_loop.dispatch(timeout, &mut state)?;
        if let Some(started) = state.unlock_sync_started
            && (state.unlock_sync_cb.is_none() || started.elapsed() >= Duration::from_secs(2))
        {
            state.should_exit = true;
        }
    }

    state.cleanup_globals();
    let _ = conn.flush();
    Ok(())
}

impl Dispatch<WlRegistry, ()> for WaylandLockState {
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
                "wl_seat" if state.seat.is_none() => {
                    state.seat = Some(registry.bind::<WlSeat, _, _>(name, version.min(10), qh, ()));
                }
                "ext_session_lock_manager_v1" if state.lock_manager.is_none() => {
                    state.lock_manager = Some(registry.bind::<ExtSessionLockManagerV1, _, _>(
                        name,
                        version.min(1),
                        qh,
                        (),
                    ));
                }
                "wl_output" => {
                    let wl_output = registry.bind::<WlOutput, _, _>(name, version.min(4), qh, name);
                    let fallback_name = format!("output-{name}");
                    state.outputs.insert(
                        name,
                        OutputSlot {
                            global_name: name,
                            wl_output,
                            name: fallback_name.clone(),
                            width: 0,
                            height: 0,
                        },
                    );
                    state
                        .shared
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .on_output_added(name, fallback_name, 0, 0);

                    // Dynamic output hotplug while locked: immediately create its lock surface!
                    if state.session_lock.is_some() {
                        state.create_surface_for_output(name, qh);
                    }
                }
                _ => {}
            },
            wl_registry::Event::GlobalRemove { name } => {
                if let Some(removed_surface) = state.surfaces.remove(&name) {
                    removed_surface.destroy();
                }
                if let Some(out) = state.outputs.remove(&name)
                    && out.wl_output.version() >= 3
                {
                    out.wl_output.release();
                }
                state
                    .shared
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .on_output_removed(name);
            }
            _ => {}
        }
    }
}

impl Dispatch<WlOutput, u32> for WaylandLockState {
    fn event(
        state: &mut Self,
        _: &WlOutput,
        event: wl_output::Event,
        global_name: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(slot) = state.outputs.get_mut(global_name) else {
            return;
        };
        match event {
            wl_output::Event::Name { name } if !name.is_empty() => {
                slot.name = name;
            }
            wl_output::Event::Mode { width, height, .. } => {
                if width > 0 && height > 0 {
                    slot.width = width as u32;
                    slot.height = height as u32;
                }
            }
            wl_output::Event::Done => {
                state
                    .shared
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .on_output_added(slot.global_name, slot.name.clone(), slot.width, slot.height);
            }
            _ => {}
        }
    }
}

impl Dispatch<WlSeat, ()> for WaylandLockState {
    fn event(
        state: &mut Self,
        seat: &WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
        {
            if caps.contains(Capability::Keyboard) && state.keyboard.is_none() {
                state.keyboard = Some(seat.get_keyboard(qh, ()));
            } else if !caps.contains(Capability::Keyboard)
                && let Some(kb) = state.keyboard.take()
            {
                state.cancel_key_repeat();
                if kb.version() >= 3 {
                    kb.release();
                }
            }

            if caps.contains(Capability::Pointer) && state.pointer.is_none() {
                state.pointer = Some(seat.get_pointer(qh, ()));
            } else if !caps.contains(Capability::Pointer)
                && let Some(ptr) = state.pointer.take()
                && ptr.version() >= 3
            {
                ptr.release();
            }
        }
    }
}

impl Dispatch<WlPointer, ()> for WaylandLockState {
    fn event(
        state: &mut Self,
        _: &WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_pointer::Event::Enter { surface, .. } = event {
            let target_output = state
                .surfaces
                .values()
                .find(|s| s.surface == surface)
                .map(|s| s.output_id);
            if let Some(output_id) = target_output {
                let changed = state
                    .shared
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .on_output_focused(output_id);
                if changed {
                    state.repaint_all_surfaces(qh);
                }
            }
        }
    }
}

impl Dispatch<WlKeyboard, ()> for WaylandLockState {
    fn event(
        state: &mut Self,
        _: &WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Keymap {
                format: WEnum::Value(KeymapFormat::XkbV1),
                fd,
                size,
            } => {
                let byte_len = size as usize;
                let parsed = if byte_len > 0 && byte_len <= 8 * 1024 * 1024 {
                    let file = File::from(fd);
                    let mut raw = vec![0u8; byte_len];
                    if file.read_exact_at(&mut raw, 0).is_ok() {
                        while raw.last() == Some(&0) {
                            raw.pop();
                        }
                        let keymap_str = String::from_utf8_lossy(&raw).into_owned();
                        xkb::Keymap::new_from_string(
                            &state.xkb_context,
                            keymap_str,
                            xkb::KEYMAP_FORMAT_TEXT_V1,
                            xkb::KEYMAP_COMPILE_NO_FLAGS,
                        )
                    } else {
                        None
                    }
                } else {
                    None
                };

                if let Some(keymap) = parsed {
                    let xkb_state = xkb::State::new(&keymap);
                    state.xkb_keymap = Some(keymap);
                    state.xkb_state = Some(xkb_state);
                } else {
                    tracing::warn!(
                        "failed to parse Wayland XKB keymap; falling back to default XKB layout"
                    );
                    state.xkb_keymap = None;
                    state.xkb_state = None;
                    state.ensure_default_keymap();
                }
            }
            wl_keyboard::Event::RepeatInfo { rate, delay } => {
                state.repeat_rate = rate;
                state.repeat_delay_ms = delay.max(0);
                if rate <= 0 {
                    state.cancel_key_repeat();
                }
            }
            wl_keyboard::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => {
                state.ensure_default_keymap();
                if let Some(xkb_state) = &mut state.xkb_state {
                    xkb_state.update_mask(mods_depressed, mods_latched, mods_locked, 0, 0, group);
                    let caps =
                        xkb_state.mod_name_is_active(xkb::MOD_NAME_CAPS, xkb::STATE_MODS_EFFECTIVE);
                    let changed = state
                        .shared
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .on_caps_lock_changed(caps);
                    if changed {
                        state.repaint_primary_surface(qh);
                    }
                }
            }
            wl_keyboard::Event::Enter { surface, .. } => {
                let target_output = state
                    .surfaces
                    .values()
                    .find(|s| s.surface == surface)
                    .map(|s| s.output_id);
                if let Some(output_id) = target_output {
                    let changed = state
                        .shared
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .on_output_focused(output_id);
                    if changed {
                        state.repaint_all_surfaces(qh);
                    }
                }
            }
            wl_keyboard::Event::Leave { .. } => {
                state.cancel_key_repeat();
            }
            wl_keyboard::Event::Key {
                key,
                state: WEnum::Value(KeyState::Pressed),
                ..
            } => {
                state.handle_key_press(key, false, qh);
                state.arm_key_repeat(key, qh);
            }
            wl_keyboard::Event::Key {
                key,
                state: WEnum::Value(KeyState::Repeated),
                ..
            } => {
                state.compositor_sends_repeat = true;
                state.cancel_key_repeat();
                state.handle_key_press(key, true, qh);
            }
            wl_keyboard::Event::Key {
                key,
                state: WEnum::Value(KeyState::Released),
                ..
            } if state.repeat_key == Some(key) => {
                state.cancel_key_repeat();
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtSessionLockV1, ()> for WaylandLockState {
    fn event(
        state: &mut Self,
        _: &ExtSessionLockV1,
        event: ext_session_lock_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_session_lock_v1::Event::Locked => {
                state.received_locked_event = true;
                state
                    .shared
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .on_compositor_locked();
            }
            ext_session_lock_v1::Event::Finished => {
                state
                    .shared
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .on_compositor_finished();
                state.destroy_surfaces_after_finished();
                notify_lock_state_change(&state.subscribers, &state.last_notified_locked, false);
                state.should_exit = true;
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtSessionLockSurfaceV1, u32> for WaylandLockState {
    fn event(
        state: &mut Self,
        lock_surface: &ExtSessionLockSurfaceV1,
        event: ext_session_lock_surface_v1::Event,
        output_id: &u32,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let ext_session_lock_surface_v1::Event::Configure {
            serial,
            width,
            height,
        } = event
        {
            lock_surface.ack_configure(serial);
            if let Some(slot) = state.surfaces.get_mut(output_id) {
                slot.configured_size = Some((width.max(1), height.max(1)));
            }
            state.render_and_commit_surface(*output_id, qh);
        }
    }
}

impl Dispatch<WlBuffer, Arc<AtomicBool>> for WaylandLockState {
    fn event(
        state: &mut Self,
        _: &WlBuffer,
        event: wl_buffer::Event,
        busy: &Arc<AtomicBool>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = event {
            busy.store(false, Ordering::Release);
            state.reap_retired_buffers();
        }
    }
}

impl Dispatch<WlCallback, ()> for WaylandLockState {
    fn event(
        state: &mut Self,
        _: &WlCallback,
        event: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event {
            state.unlock_sync_cb = None;
            if state.unlock_sync_started.is_some() {
                state.should_exit = true;
            }
        }
    }
}

delegate_noop!(WaylandLockState: ignore WlCompositor);
delegate_noop!(WaylandLockState: ignore WlSurface);
delegate_noop!(WaylandLockState: ignore WlShm);
delegate_noop!(WaylandLockState: ignore WlShmPool);
delegate_noop!(WaylandLockState: ignore ExtSessionLockManagerV1);

// ================================================================================================
// Offline Unit Tests
// ================================================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use runeshell_services::{CornerRoundness, LauncherSettings, ThemeSource};

    /// Evaluates the exact `jq` predicate inside `/usr/bin/omarchy-system-sleep-lock`.
    fn sleep_lock_eval(status_json: &str) -> &'static str {
        let val: serde_json::Value = serde_json::from_str(status_json).expect("valid status JSON");
        if val.get("secure").and_then(serde_json::Value::as_bool) == Some(true) {
            "secure"
        } else if val.get("requested").and_then(serde_json::Value::as_bool) == Some(true) {
            "locking"
        } else {
            "idle"
        }
    }

    #[test]
    fn full_lock_state_machine_lifecycle_and_secure_gating() {
        let mut sm = LockStateMachine::new(true);
        sm.on_output_added(1, "eDP-1".to_owned(), 1920, 1080);
        sm.on_output_added(2, "DP-1".to_owned(), 2560, 1440);

        assert_eq!(*sm.phase(), LockPhase::Unlocked);
        assert!(!sm.is_locked());
        assert!(!sm.is_secure());
        assert_eq!(sm.is_locked_reply(), "false");
        assert_eq!(sleep_lock_eval(&sm.status_json()), "idle");

        // Request lock -> Requesting (`locked=true, requested=true, secure=false`).
        assert_eq!(sm.request_lock(), LockRequestReply::Started);
        assert_eq!(*sm.phase(), LockPhase::Requesting);
        assert!(sm.is_locked());
        assert!(!sm.is_secure());
        assert_eq!(sleep_lock_eval(&sm.status_json()), "locking");

        // Idempotent duplicate request while locking.
        assert_eq!(sm.request_lock(), LockRequestReply::AlreadyLocked);

        // Compositor sends `Event::Locked` before any surface commits -> `secure` MUST stay false!
        sm.on_compositor_locked();
        assert_eq!(*sm.phase(), LockPhase::LockedPendingSurfaces);
        assert!(sm.is_locked());
        assert!(!sm.is_secure());
        assert_eq!(sleep_lock_eval(&sm.status_json()), "locking");

        // First output commits -> still missing second output, `secure` MUST stay false!
        sm.on_surface_committed(1);
        assert_eq!(*sm.phase(), LockPhase::LockedPendingSurfaces);
        assert!(!sm.is_secure());

        // Second output commits -> NOW both Locked AND all outputs committed -> `secure=true`!
        sm.on_surface_committed(2);
        assert_eq!(*sm.phase(), LockPhase::LockedSecure);
        assert!(sm.is_locked());
        assert!(sm.is_secure());
        assert_eq!(sm.is_locked_reply(), "true");
        assert_eq!(sleep_lock_eval(&sm.status_json()), "secure");

        // Enter password and submit -> Verifying (`authenticating=true`, still `secure=true`).
        assert!(sm.on_char('b'));
        assert!(sm.on_char('a'));
        assert!(sm.on_char('d'));
        let secret1 = sm.on_submit().expect("non-empty submit");
        assert_eq!(secret1.as_bytes(), b"bad");
        assert_eq!(*sm.phase(), LockPhase::Verifying);
        assert!(sm.is_authenticating());
        assert!(sm.is_secure());
        assert_eq!(sm.password_char_count(), 0);

        // Duplicate Enter while verifying MUST be ignored!
        assert!(sm.on_submit().is_none());
        assert!(!sm.on_char('x'));
        assert!(!sm.on_backspace());
        assert!(!sm.on_clear());

        // PAM denies -> Failed with retry_count=1.
        let out = sm.on_pam_result(PamAuthResult::Denied {
            message: "Authentication failed".to_owned(),
        });
        assert_eq!(out, LockAuthOutcome::Failed);
        assert_eq!(
            *sm.phase(),
            LockPhase::Failed {
                message: "Authentication failed".to_owned(),
                retry_count: 1,
            }
        );
        assert!(sm.is_locked());
        assert!(sm.is_secure());
        assert!(!sm.is_authenticating());

        // Typing clears stale failure banner and transitions back to LockedSecure.
        assert!(sm.on_char('o'));
        assert!(sm.on_char('k'));
        assert_eq!(*sm.phase(), LockPhase::LockedSecure);
        assert!(sm.error_message().is_none());

        // Second submit -> Verifying -> Authenticated -> Unlocked.
        let secret2 = sm.on_submit().expect("second submit");
        assert_eq!(secret2.as_bytes(), b"ok");
        assert_eq!(
            sm.on_pam_result(PamAuthResult::Authenticated),
            LockAuthOutcome::Unlock
        );
        assert_eq!(*sm.phase(), LockPhase::Unlocked);
        assert!(!sm.is_locked());
        assert!(!sm.is_secure());
        assert_eq!(sm.failed_attempts(), 0);
        assert_eq!(sleep_lock_eval(&sm.status_json()), "idle");
    }

    #[test]
    fn secure_waits_for_compositor_locked_even_if_surfaces_commit_first() {
        let mut sm = LockStateMachine::new(true);
        sm.on_output_added(10, "HDMI-A-1".to_owned(), 1920, 1080);
        assert_eq!(sm.request_lock(), LockRequestReply::Started);

        // Surface commits BEFORE `ext_session_lock_v1::Event::Locked`.
        sm.on_surface_committed(10);
        assert_eq!(*sm.phase(), LockPhase::Requesting);
        assert!(!sm.is_secure());
        assert_eq!(sleep_lock_eval(&sm.status_json()), "locking");

        // Now compositor sends `Event::Locked` -> transitions straight to LockedSecure!
        sm.on_compositor_locked();
        assert_eq!(*sm.phase(), LockPhase::LockedSecure);
        assert!(sm.is_secure());
        assert_eq!(sleep_lock_eval(&sm.status_json()), "secure");
    }

    #[test]
    fn compositor_finished_before_and_after_lock_cleans_up_cleanly() {
        let mut sm = LockStateMachine::new(true);
        sm.on_output_added(1, "eDP-1".to_owned(), 1920, 1080);
        assert_eq!(sm.request_lock(), LockRequestReply::Started);
        // Input is rejected while Requesting (before compositor `Event::Locked`).
        assert!(!sm.on_char('s'));

        // Compositor rejects lock before `Event::Locked`.
        sm.on_compositor_finished();
        assert!(matches!(sm.phase(), LockPhase::Error(_)));
        assert!(!sm.is_locked());
        assert!(!sm.is_secure());
        assert_eq!(sm.password_char_count(), 0);
        assert_eq!(sleep_lock_eval(&sm.status_json()), "idle");

        // Fresh lock request recovers cleanly from Error.
        assert_eq!(sm.request_lock(), LockRequestReply::Started);
        sm.on_compositor_locked();
        sm.on_surface_committed(1);
        assert!(sm.is_secure());

        // Unexpected compositor `Finished` after locked unlocks cleanly.
        sm.on_compositor_finished();
        assert_eq!(*sm.phase(), LockPhase::Unlocked);
        assert!(!sm.is_locked());
        assert!(!sm.is_secure());
    }

    #[test]
    fn output_hotplug_and_removal_maintain_secure_invariant() {
        let mut sm = LockStateMachine::new(true);
        sm.on_output_added(1, "eDP-1".to_owned(), 1920, 1080);
        assert_eq!(sm.request_lock(), LockRequestReply::Started);
        sm.on_compositor_locked();
        sm.on_surface_committed(1);
        assert!(sm.is_secure());

        // Hotplugging a new monitor requires its lock surface to commit before secure=true again.
        sm.on_output_added(2, "DP-2".to_owned(), 2560, 1440);
        assert_eq!(*sm.phase(), LockPhase::LockedPendingSurfaces);
        assert!(!sm.is_secure());

        // Removing the uncommitted monitor restores secure=true for the remaining committed one.
        sm.on_output_removed(2);
        assert_eq!(*sm.phase(), LockPhase::LockedSecure);
        assert!(sm.is_secure());
    }

    #[test]
    fn password_editing_utf8_backspace_clear_caps_lock_and_wake() {
        let mut sm = LockStateMachine::new(true);
        sm.on_output_added(1, "eDP-1".to_owned(), 1920, 1080);

        // Wake while unlocked reports "unlocked".
        assert_eq!(sm.wake_reply(), "unlocked");
        assert_eq!(sm.wake_count(), 0);

        assert_eq!(sm.request_lock(), LockRequestReply::Started);
        sm.on_compositor_locked();
        sm.on_surface_committed(1);

        // Empty submit ignored.
        assert!(sm.on_submit().is_none());

        // Control chars rejected; UTF-8 chars accepted.
        assert!(!sm.on_char('\n'));
        assert!(!sm.on_char('\0'));
        assert!(sm.on_char('é'));
        assert!(sm.on_char('🔑'));
        assert!(sm.on_char('9'));
        assert_eq!(sm.password_char_count(), 3);

        // Backspace pops last UTF-8 char.
        assert!(sm.on_backspace());
        assert_eq!(sm.password_char_count(), 2);

        // Caps Lock toggle tracked.
        assert!(sm.on_caps_lock_changed(true));
        assert!(!sm.on_caps_lock_changed(true));
        assert!(sm.caps_lock());

        // Ctrl+U / Escape clears password.
        assert!(sm.on_clear());
        assert_eq!(sm.password_char_count(), 0);
        assert!(!sm.on_clear());

        // Wake while locked replies "ok" and bumps wake counter.
        assert_eq!(sm.wake_reply(), "ok");
        assert_eq!(sm.wake_count(), 1);
    }

    #[test]
    fn missing_pam_refuses_lock_and_matches_sleep_lock_contract() {
        let mut sm = LockStateMachine::new(false);
        let reply = sm.request_lock();
        assert_eq!(reply, LockRequestReply::MissingPam);
        assert_eq!(reply.as_ipc_str(), "missing-pam");
        assert!(!sm.is_locked());

        let snap = sm.status_snapshot();
        assert!(!snap.password_pam);
        assert!(!snap.locked);
        assert!(!snap.secure);
        assert!(!snap.requested);
    }

    #[test]
    fn status_json_contains_all_required_fields() {
        let mut sm = LockStateMachine::new(true);
        sm.on_output_added(7, "DP-1".to_owned(), 2560, 1440);
        assert_eq!(sm.request_lock(), LockRequestReply::Started);
        sm.on_compositor_locked();
        sm.on_surface_committed(7);

        let raw = sm.status_json();
        let val: serde_json::Value = serde_json::from_str(&raw).expect("valid JSON");
        assert_eq!(val["locked"], true);
        assert_eq!(val["secure"], true);
        assert_eq!(val["requested"], true);
        assert_eq!(val["authenticating"], false);
        assert!(val["error"].is_null());
        assert_eq!(val["surfaces"].as_array().map(Vec::len), Some(1));
        assert_eq!(val["surfaces"][0]["output_id"], 7);
        assert_eq!(val["surfaces"][0]["committed"], true);
        assert_eq!(val["surfaces"][0]["focused"], true);
    }

    #[test]
    fn lock_screen_rasterizer_renders_valid_xrgb8888_across_themes_and_resolutions() {
        let temp_dir = tempfile::tempdir().expect("tempdir");

        // Synthesize a tiny valid PNG wallpaper to exercise crop + blur + scrim pipeline.
        let wp_path = temp_dir.path().join("wallpaper.png");
        let mut img = image::RgbaImage::new(64, 36);
        for (x, y, px) in img.enumerate_pixels_mut() {
            *px = image::Rgba([(x * 4) as u8, (y * 6) as u8, 140, 255]);
        }
        img.save(&wp_path).expect("save synthetic wallpaper");

        // Test both dark rounded theme and light square-cornered (`CornerRoundness(0)`) theme.
        let dark_theme = ShellTheme::load_from_dir(
            &ThemeSource::Bundled {
                id: "tokyo-night".to_owned(),
            },
            temp_dir.path(),
        );
        let dark_palette = LockThemePalette::from_shell_theme(&dark_theme);
        assert!(dark_palette.corner_radius > 0.0);

        let square_settings = LauncherSettings {
            corner_roundness: CornerRoundness::new(0),
            ..LauncherSettings::default()
        };
        let light_theme = ShellTheme::load_from_dir_with_settings(
            &ThemeSource::Bundled {
                id: "catppuccin-latte".to_owned(),
            },
            temp_dir.path(),
            &square_settings,
        );
        let light_palette = LockThemePalette::from_shell_theme(&light_theme);
        assert!(light_palette.corner_radius <= 0.01);

        let cases = [
            (
                1280u32,
                720u32,
                true,
                8usize,
                true,
                false,
                Some("Account locked due to 10 failed logins. (2 minutes left)".to_owned()),
                dark_palette.clone(),
                Some(wp_path.clone()),
            ),
            (
                1920u32,
                1080u32,
                true,
                0usize,
                false,
                true,
                None,
                light_palette,
                None,
            ),
            (
                800u32,
                600u32,
                false,
                0usize,
                false,
                false,
                None,
                dark_palette,
                Some(wp_path),
            ),
        ];

        for (w, h, is_primary, dots, caps, verifying, err, palette, wp) in cases {
            let params = LockRenderParams {
                width: w,
                height: h,
                is_primary,
                time_text: "14:32".to_owned(),
                date_text: "Monday, December 7".to_owned(),
                username: "wmfeht".to_owned(),
                password_dot_count: dots,
                caps_lock: caps,
                verifying,
                error_message: err,
                palette,
            };

            let buf = render_lock_frame_xrgb8888(&params, wp).expect("rendered Xrgb8888 buffer");
            assert_eq!(buf.len(), (w * h * 4) as usize);
            // Every Xrgb8888 pixel must have X byte = 0xFF and non-uniform RGB content (not blank).
            let (pixels, rem) = buf.as_chunks::<4>();
            assert!(rem.is_empty());
            assert!(pixels.iter().all(|px| px[3] == 0xFF));
            let first = pixels[0];
            assert!(
                pixels.iter().any(|&px| px != first),
                "rendered frame ({w}x{h}, primary={is_primary}) should not be a flat single color"
            );
        }
    }

    #[test]
    fn gradient_hyprland_border_and_tracked_font_render_cleanly_square_and_rounded() {
        let gradient = HyprlandBorder::parse_gradient(
            "ff3ee0e8 ff27b2b9 ff108389 ff914208 ffc25c11 fff2751a 45deg",
            2.0,
        )
        .expect("parse multi-stop Hyprland gradient");

        let fonts = LockFontEngine::bundled();
        let base_w = fonts.measure_text("OMARCHY", 11.0);
        let tracked_w = fonts.measure_text_tracked("OMARCHY", 11.0, 1.4);
        assert!(
            ((tracked_w - base_w) - 1.4 * 6.0).abs() < 0.05,
            "tracked width delta should equal tracking * (chars - 1)"
        );

        for (is_light, corner_radius, dots, caps, err) in [
            (false, 0.0, 0usize, false, None),
            (
                false,
                0.0,
                8usize,
                true,
                Some("Authentication failed".to_owned()),
            ),
            (true, 10.0, 5usize, false, None),
            (false, 12.0, 32usize, false, None),
        ] {
            let mut palette = if is_light {
                LockThemePalette::light_fallback()
            } else {
                LockThemePalette::dark_fallback()
            };
            palette.corner_radius = corner_radius;
            palette.chip_radius = if corner_radius > 0.0 { 4.0 } else { 0.0 };
            palette.hyprland_border = Some(gradient.clone());

            let params = LockRenderParams {
                width: 1280,
                height: 720,
                is_primary: true,
                time_text: "18:45".to_owned(),
                date_text: "Monday, December 7".to_owned(),
                username: "wmfeht".to_owned(),
                password_dot_count: dots,
                caps_lock: caps,
                verifying: false,
                error_message: err,
                palette,
            };

            let pixmap = LockScreenRenderer::deterministic(None)
                .render_pixmap(&params)
                .expect("gradient-bordered lock frame should rasterize without panic");
            assert_eq!((pixmap.width(), pixmap.height()), (1280, 720));
        }
    }

    #[test]
    fn zero_connected_outputs_keeps_secure_false_until_output_added_and_committed() {
        let mut sm = LockStateMachine::new(true);
        assert_eq!(sm.request_lock(), LockRequestReply::Started);
        sm.on_compositor_locked();

        // With 0 outputs connected, `secure` MUST remain false even after `Event::Locked`.
        assert_eq!(*sm.phase(), LockPhase::LockedPendingSurfaces);
        assert!(sm.is_locked());
        assert!(!sm.is_secure());
        assert_eq!(sleep_lock_eval(&sm.status_json()), "locking");

        // Adding an output keeps `secure == false` until it commits a buffer.
        sm.on_output_added(42, "eDP-1".to_owned(), 1920, 1080);
        assert!(!sm.is_secure());

        sm.on_surface_committed(42);
        assert_eq!(*sm.phase(), LockPhase::LockedSecure);
        assert!(sm.is_secure());
        assert_eq!(sleep_lock_eval(&sm.status_json()), "secure");
    }

    #[test]
    fn clear_outputs_prevents_stale_outputs_across_lock_unlock_cycles() {
        let mut sm = LockStateMachine::new(true);
        sm.on_output_added(1, "eDP-1".to_owned(), 1920, 1080);
        assert_eq!(sm.request_lock(), LockRequestReply::Started);
        sm.on_compositor_locked();
        sm.on_surface_committed(1);
        assert!(sm.is_secure());

        // Unlock cleanly.
        assert!(sm.on_char('p'));
        let _secret = sm.on_submit().expect("submit");
        assert_eq!(
            sm.on_pam_result(PamAuthResult::Authenticated),
            LockAuthOutcome::Unlock
        );

        // Simulate next Wayland connection where `wl_output` receives a new global ID (`99`),
        // calling `clear_outputs()` before rediscovery so stale ID `1` cannot block `secure`.
        sm.clear_outputs();
        assert_eq!(sm.request_lock(), LockRequestReply::Started);
        sm.on_output_added(99, "eDP-1".to_owned(), 1920, 1080);
        sm.on_compositor_locked();
        assert!(!sm.is_secure());
        sm.on_surface_committed(99);
        assert_eq!(*sm.phase(), LockPhase::LockedSecure);
        assert!(sm.is_secure());
    }

    #[test]
    fn compositor_finished_is_noop_when_already_unlocked() {
        let mut sm = LockStateMachine::new(true);
        assert_eq!(*sm.phase(), LockPhase::Unlocked);
        sm.on_compositor_finished();
        assert_eq!(*sm.phase(), LockPhase::Unlocked);
        assert!(!sm.is_locked());
        assert!(!sm.is_secure());
        assert!(sm.error_message().is_none());
    }

    #[test]
    fn input_and_submit_rejected_while_requesting_before_compositor_locked() {
        let mut sm = LockStateMachine::new(true);
        sm.on_output_added(1, "eDP-1".to_owned(), 1920, 1080);
        assert_eq!(sm.request_lock(), LockRequestReply::Started);
        assert_eq!(*sm.phase(), LockPhase::Requesting);

        // Before `Event::Locked`, input and submission must be rejected so PAM cannot race with
        // an in-flight lock request.
        assert!(!sm.on_char('a'));
        assert!(!sm.on_backspace());
        assert!(!sm.on_clear());
        assert!(sm.on_submit().is_none());
        assert_eq!(sm.password_char_count(), 0);
        assert_eq!(*sm.phase(), LockPhase::Requesting);

        // Verify `LockRequestReply::Failed` wire mapping as well.
        assert_eq!(LockRequestReply::Failed.as_ipc_str(), "failed");
    }

    fn png_crc32(data: &[u8]) -> u32 {
        let mut crc: u32 = 0xFFFF_FFFF;
        for &byte in data {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                if (crc & 1) != 0 {
                    crc = (crc >> 1) ^ 0xEDB8_8320;
                } else {
                    crc >>= 1;
                }
            }
        }
        !crc
    }

    fn push_png_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], payload: &[u8]) {
        out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        out.extend_from_slice(chunk_type);
        out.extend_from_slice(payload);
        let mut crc_input = Vec::with_capacity(4 + payload.len());
        crc_input.extend_from_slice(chunk_type);
        crc_input.extend_from_slice(payload);
        out.extend_from_slice(&png_crc32(&crc_input).to_be_bytes());
    }

    #[test]
    fn wallpaper_backdrop_rejects_oversized_png_image_bomb_and_caps_cache() {
        let temp_dir = tempfile::tempdir().expect("tempdir");

        // Construct a structurally valid PNG with valid CRCs advertising 20000x20000 dimensions
        // (exceeding `MAX_WALLPAPER_DIM = 16384`).
        let bomb_path = temp_dir.path().join("bomb.png");
        let mut png_bytes = Vec::new();
        png_bytes.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        let mut ihdr = Vec::with_capacity(13);
        ihdr.extend_from_slice(&20_000u32.to_be_bytes()); // width
        ihdr.extend_from_slice(&20_000u32.to_be_bytes()); // height
        ihdr.push(8); // bit depth
        ihdr.push(6); // color type RGBA
        ihdr.push(0); // compression
        ihdr.push(0); // filter
        ihdr.push(0); // interlace
        push_png_chunk(&mut png_bytes, b"IHDR", &ihdr);
        push_png_chunk(
            &mut png_bytes,
            b"IDAT",
            &[
                0x78, 0x01, 0x01, 0x00, 0x00, 0xFF, 0xFF, 0x00, 0x00, 0x00, 0x01,
            ],
        );
        push_png_chunk(&mut png_bytes, b"IEND", &[]);
        std::fs::write(&bomb_path, &png_bytes).expect("write bomb png");

        let bomb_backdrop = WallpaperBackdrop::from_path(Some(bomb_path));
        assert!(
            !bomb_backdrop.is_loaded(),
            "oversized PNG image bomb must be rejected by WallpaperBackdrop limits"
        );

        // Verify valid wallpaper respects target dimension guard and MAX_WALLPAPER_CACHE_ENTRIES.
        let valid_path = temp_dir.path().join("valid.png");
        let mut img = image::RgbaImage::new(32, 32);
        for px in img.pixels_mut() {
            *px = image::Rgba([40, 80, 120, 255]);
        }
        img.save(&valid_path).expect("save valid png");

        let mut backdrop = WallpaperBackdrop::from_path(Some(valid_path));
        assert!(backdrop.is_loaded());
        assert!(backdrop.get_or_prepare(0, 100).is_none());
        assert!(
            backdrop
                .get_or_prepare(MAX_TARGET_RENDER_DIM + 1, 100)
                .is_none()
        );

        for idx in 0..(MAX_WALLPAPER_CACHE_ENTRIES + 4) {
            let dim = 64 + (idx as u32) * 8;
            assert!(backdrop.get_or_prepare(dim, dim).is_some());
        }
        assert_eq!(
            backdrop.cached_resolution_count(),
            MAX_WALLPAPER_CACHE_ENTRIES
        );
    }
}
