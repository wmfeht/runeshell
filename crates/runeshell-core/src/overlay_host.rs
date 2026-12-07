//! Anchored popups, `KeyboardPanel`, floating tooltip overlay host, and dynamic-input HUD overlays.
//!
//! Rune does not use Wayland `xdg_popup`, so bar tooltips, anchored popups, keyboard-driven panels,
//! and click-through HUDs are hosted as coordinated `zwlr_layer_shell_v1` overlays:
//! - [`TooltipManager`]: Dedicated floating tooltip overlay (`OverlayInput::None`, `KeyPolicy::None`,
//!   `OverlayPlacement::Rect`, `fit_content_height`) positioned `6px` off the hovered bar element
//!   with exact Omarchy timing (**400ms** initial delay, **400ms** warm-handoff window for **0ms**
//!   neighbor transitions, and **100ms** stale-hover watchdog).
//! - [`PopupCoordinator`]: Enforces a single active popup/panel across the entire bar, tracks
//!   `active_popout_owner` for the bar's `2px` accent indicator, clamps anchored card coordinates
//!   within monitor bounds, manages **75ms** `KeyPolicy::Exclusive` → `KeyPolicy::OnDemand` focus
//!   priming for [`KeyboardPanelSpec`], forwards bar-strip clicks to hit-tested bar targets,
//!   mounts secondary-monitor dismiss backdrops, and handles `Tab` / `Shift+Tab` same-section
//!   panel cycling.
//! - [`HudOverlaySpec`] / [`HudOverlayHandle`]: Fullscreen HUD overlays with dynamic runtime
//!   [`OverlayInput`] switching (`None` / `Regions` / `All`, e.g. for `key-visualizer`).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use rune::{
    AppHandle, Color, Cx, DisplayTarget, El, ExclusiveZone, KeyPolicy, NativeDisplayId,
    OverlayHandle, OverlayInput, OverlayLevel, OverlayOptions, OverlayPlacement, OverlaySpec,
    WaylandLayer, col, el, text,
};
use runeshell_services::BarZone;
use serde::{Deserialize, Serialize};
use strata_kit::look::Look;

use crate::surface::{BarEdge, OutputInfo, compute_bar_bleed_insets, wayland_layer_for_level};

/// Initial hover delay before a bar tooltip opens (Omarchy parity: 400ms).
pub const TOOLTIP_INITIAL_DELAY: Duration = Duration::from_millis(400);
/// Warm-handoff window after a tooltip hides during which hovering a neighbor opens at 0ms.
pub const TOOLTIP_WARM_WINDOW: Duration = Duration::from_millis(400);
/// Watchdog interval for detecting stale hover state on bar tooltips (100ms).
pub const TOOLTIP_WATCHDOG_INTERVAL: Duration = Duration::from_millis(100);
/// Gap between a hovered bar element's rect and the floating tooltip overlay.
pub const TOOLTIP_OFFSET_PX: f32 = 6.0;
/// Horizontal padding inside the floating tooltip bubble.
pub const TOOLTIP_PAD_X: f32 = 8.0;
/// Vertical padding inside the floating tooltip bubble.
pub const TOOLTIP_PAD_Y: f32 = 4.0;
/// Border width for floating tooltips (`[tooltip] border-width` default).
pub const TOOLTIP_BORDER_WIDTH: f32 = 1.0;

/// Duration for which a newly opened [`KeyboardPanelSpec`] primes keyboard focus with
/// `KeyPolicy::Exclusive` before relaxing to `KeyPolicy::OnDemand`.
pub const FOCUS_PRIME_DURATION: Duration = Duration::from_millis(75);

/// Logical rectangle `[x, y, width, height]` in monitor-local Wayland points.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LogicalRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl LogicalRect {
    /// Constructs a [`LogicalRect`] from an `El::on_layout` `[x, y, w, h]` array.
    #[must_use]
    pub const fn from_array(rect: [f32; 4]) -> Self {
        Self {
            x: rect[0],
            y: rect[1],
            width: rect[2],
            height: rect[3],
        }
    }

    /// Converts this rectangle to `[x, y, width, height]`.
    #[must_use]
    pub const fn to_array(self) -> [f32; 4] {
        [self.x, self.y, self.width, self.height]
    }

    /// Returns `true` if point `(px, py)` lies inside this rectangle (inclusive of start edges).
    #[must_use]
    pub fn contains(self, px: f32, py: f32) -> bool {
        px >= self.x && px < self.x + self.width && py >= self.y && py < self.y + self.height
    }

    /// Converts this rectangle into a Rune [`OverlayPlacement::Rect`].
    #[must_use]
    pub const fn to_overlay_placement(self) -> OverlayPlacement {
        OverlayPlacement::Rect {
            x: self.x,
            y: self.y,
            width: self.width,
            height: self.height,
        }
    }
}

/// Resolves an optional Wayland `wl_output` global name to a Rune [`DisplayTarget`].
#[must_use]
pub const fn display_target_for_output(monitor_global_id: Option<u32>) -> DisplayTarget {
    match monitor_global_id {
        Some(global_name) => DisplayTarget::Native(NativeDisplayId::Wayland(global_name)),
        None => DisplayTarget::Primary,
    }
}

// ============================================================================
// Floating Tooltip State Machine & Overlay Host
// ============================================================================

/// Tooltip display request captured from a bar element's hover + `El::on_layout` rect.
#[derive(Clone, Debug, PartialEq)]
pub struct TooltipRequest {
    pub owner_id: String,
    pub text: String,
    pub anchor_rect: LogicalRect,
    pub bar_edge: BarEdge,
    /// Active Wayland exclusive-zone reservation along `bar_edge` (in logical pixels) so
    /// `OverlayPlacement::Rect` (`exclusive_zone = 0`) never double-counts bar thickness.
    pub bar_exclusive_zone: f32,
    /// When `true`, `anchor_rect` belongs to a monitor-local panel control (not the bar strip),
    /// so the tooltip sits below the control (flipping above near the bottom edge) regardless of
    /// `bar_edge`.
    pub is_panel: bool,
    pub monitor_size: (f32, f32),
    pub monitor_global_id: Option<u32>,
}

/// Lifecycle phase of [`TooltipStateMachine`].
#[derive(Clone, Debug, PartialEq)]
pub enum TooltipPhase {
    Idle,
    Pending {
        request: TooltipRequest,
        show_at: Instant,
        last_seen: Instant,
    },
    Visible {
        request: TooltipRequest,
        shown_at: Instant,
        last_seen: Instant,
    },
    Cooldown {
        warm_until: Instant,
    },
}

/// Side-effect instruction returned by [`TooltipStateMachine`] transitions.
#[derive(Clone, Debug, PartialEq)]
pub enum TooltipCommand {
    Noop,
    ScheduleTick(Instant),
    Show(TooltipRequest),
    Hide,
}

/// Pure, deterministic state machine implementing Omarchy bar tooltip timing:
/// - **400ms** initial hover delay
/// - **400ms** warm-handoff window (hovering a neighbor opens at **0ms**)
/// - **100ms** stale-hover watchdog
#[derive(Clone, Debug)]
pub struct TooltipStateMachine {
    phase: TooltipPhase,
    initial_delay: Duration,
    warm_window: Duration,
    watchdog_timeout: Duration,
}

impl Default for TooltipStateMachine {
    fn default() -> Self {
        Self::new()
    }
}

impl TooltipStateMachine {
    /// Creates a new [`TooltipStateMachine`] configured with Omarchy's default timings.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            phase: TooltipPhase::Idle,
            initial_delay: TOOLTIP_INITIAL_DELAY,
            warm_window: TOOLTIP_WARM_WINDOW,
            watchdog_timeout: TOOLTIP_WATCHDOG_INTERVAL,
        }
    }

    /// Returns the current [`TooltipPhase`].
    #[must_use]
    pub const fn phase(&self) -> &TooltipPhase {
        &self.phase
    }

    /// Returns the currently visible tooltip request, if any.
    #[must_use]
    pub fn visible_request(&self) -> Option<&TooltipRequest> {
        match &self.phase {
            TooltipPhase::Visible { request, .. } => Some(request),
            _ => None,
        }
    }

    /// Returns `true` when the tooltip is actively shown.
    #[must_use]
    pub const fn is_visible(&self) -> bool {
        matches!(self.phase, TooltipPhase::Visible { .. })
    }

    /// Returns `true` when the state machine is within its warm-handoff window (either currently
    /// visible or inside the 400ms post-hide cooldown).
    #[must_use]
    pub fn is_warm(&self, now: Instant) -> bool {
        match &self.phase {
            TooltipPhase::Visible { .. } => true,
            TooltipPhase::Cooldown { warm_until } => now < *warm_until,
            TooltipPhase::Idle | TooltipPhase::Pending { .. } => false,
        }
    }

    /// Handles pointer hover entering a bar widget.
    ///
    /// Shows immediately (0ms) during warm handoff, otherwise schedules a 400ms reveal.
    pub fn on_hover_enter(&mut self, request: TooltipRequest, now: Instant) -> TooltipCommand {
        if request.text.trim().is_empty() {
            return self.dismiss(now, false);
        }

        if self.is_warm(now) {
            self.phase = TooltipPhase::Visible {
                request: request.clone(),
                shown_at: now,
                last_seen: now,
            };
            return TooltipCommand::Show(request);
        }

        let show_at = now + self.initial_delay;
        self.phase = TooltipPhase::Pending {
            request,
            show_at,
            last_seen: now,
        };
        TooltipCommand::ScheduleTick(show_at)
    }

    /// Refreshes hover liveness for `owner_id` so the 100ms stale-hover watchdog keeps the
    /// tooltip open while the pointer remains over the bar widget.
    pub fn on_hover_heartbeat(&mut self, owner_id: &str, now: Instant) {
        match &mut self.phase {
            TooltipPhase::Pending {
                request, last_seen, ..
            }
            | TooltipPhase::Visible {
                request, last_seen, ..
            } if request.owner_id == owner_id => {
                *last_seen = now;
            }
            _ => {}
        }
    }

    /// Handles pointer leaving `owner_id`.
    ///
    /// Leaving a visible tooltip starts the 400ms warm-handoff cooldown so adjacent widgets open
    /// instantaneously on entry.
    pub fn on_hover_leave(&mut self, owner_id: &str, now: Instant) -> TooltipCommand {
        match &self.phase {
            TooltipPhase::Visible { request, .. } if request.owner_id == owner_id => {
                self.phase = TooltipPhase::Cooldown {
                    warm_until: now + self.warm_window,
                };
                TooltipCommand::Hide
            }
            TooltipPhase::Pending { request, .. } if request.owner_id == owner_id => {
                self.phase = TooltipPhase::Idle;
                TooltipCommand::Noop
            }
            _ => TooltipCommand::Noop,
        }
    }

    /// Synchronizes an active **pending** or **visible** tooltip's text against freshly rendered
    /// `(owner_id, tooltip_text)` updates.
    ///
    /// - Returns `(false, TooltipCommand::Noop)` if idle/cooldown, no matching `owner_id` exists
    ///   in `updates`, or the trimmed text is unchanged.
    /// - Dismisses cleanly if the matching update's trimmed text is empty.
    /// - Updates `request.text` in place without resetting the delay when **pending**.
    /// - Updates `request.text` in place and returns `TooltipCommand::Show(updated)` when
    ///   **visible** so the host recomputes placement/size and redraws live.
    pub fn sync_owner_texts(
        &mut self,
        updates: &[(String, String)],
        now: Instant,
    ) -> (bool, TooltipCommand) {
        self.sync_active_text(
            None,
            None,
            |active_owner| {
                updates
                    .iter()
                    .find(|(id, _)| id == active_owner)
                    .map(|(_, text)| text.as_str())
            },
            now,
        )
    }

    fn sync_active_text<'a>(
        &mut self,
        monitor_global_id: Option<u32>,
        is_panel: Option<bool>,
        lookup: impl FnOnce(&str) -> Option<&'a str>,
        now: Instant,
    ) -> (bool, TooltipCommand) {
        let next_text = match &self.phase {
            TooltipPhase::Pending { request, .. } | TooltipPhase::Visible { request, .. } => {
                if !tooltip_request_matches_filter(request, monitor_global_id, is_panel) {
                    return (false, TooltipCommand::Noop);
                }
                let Some(raw) = lookup(&request.owner_id) else {
                    return (false, TooltipCommand::Noop);
                };
                let next_trimmed = raw.trim();
                if next_trimmed == request.text.trim() {
                    return (false, TooltipCommand::Noop);
                }
                next_trimmed.to_owned()
            }
            TooltipPhase::Idle | TooltipPhase::Cooldown { .. } => {
                return (false, TooltipCommand::Noop);
            }
        };

        if next_text.is_empty() {
            return (true, self.dismiss(now, false));
        }

        match &mut self.phase {
            TooltipPhase::Pending { request, .. } => {
                request.text = next_text;
                (true, TooltipCommand::Noop)
            }
            TooltipPhase::Visible { request, .. } => {
                request.text = next_text;
                (true, TooltipCommand::Show(request.clone()))
            }
            TooltipPhase::Idle | TooltipPhase::Cooldown { .. } => (false, TooltipCommand::Noop),
        }
    }

    /// Immediately dismisses any pending or visible tooltip (e.g. when opening a popup/panel).
    pub fn dismiss(&mut self, now: Instant, preserve_warm: bool) -> TooltipCommand {
        let was_visible = self.is_visible();
        self.phase = if was_visible && preserve_warm {
            TooltipPhase::Cooldown {
                warm_until: now + self.warm_window,
            }
        } else {
            TooltipPhase::Idle
        };
        if was_visible {
            TooltipCommand::Hide
        } else {
            TooltipCommand::Noop
        }
    }

    /// Advances scheduled reveal and cooldown timers to `now`.
    pub fn tick(&mut self, now: Instant) -> TooltipCommand {
        match &self.phase {
            TooltipPhase::Pending {
                request, show_at, ..
            } if now >= *show_at => {
                let req = request.clone();
                self.phase = TooltipPhase::Visible {
                    request: req.clone(),
                    shown_at: now,
                    last_seen: now,
                };
                TooltipCommand::Show(req)
            }
            TooltipPhase::Cooldown { warm_until } if now >= *warm_until => {
                self.phase = TooltipPhase::Idle;
                TooltipCommand::Noop
            }
            _ => TooltipCommand::Noop,
        }
    }

    /// Runs the 100ms stale-hover watchdog check.
    ///
    /// If `hover_alive` is `false` or a visible tooltip has not been confirmed alive within
    /// `TOOLTIP_WATCHDOG_INTERVAL`, the tooltip is hidden and transitions into warm cooldown.
    pub fn watchdog_tick(&mut self, now: Instant, hover_alive: bool) -> TooltipCommand {
        match &self.phase {
            TooltipPhase::Visible { last_seen, .. } => {
                let stale = now.saturating_duration_since(*last_seen) >= self.watchdog_timeout;
                if !hover_alive || stale {
                    self.phase = TooltipPhase::Cooldown {
                        warm_until: now + self.warm_window,
                    };
                    TooltipCommand::Hide
                } else {
                    TooltipCommand::Noop
                }
            }
            TooltipPhase::Pending { .. } if !hover_alive => {
                self.phase = TooltipPhase::Idle;
                TooltipCommand::Noop
            }
            TooltipPhase::Cooldown { warm_until } if now >= *warm_until => {
                self.phase = TooltipPhase::Idle;
                TooltipCommand::Noop
            }
            _ => TooltipCommand::Noop,
        }
    }

    /// Returns the next deadline at which [`Self::tick`] or [`Self::watchdog_tick`] should run.
    #[must_use]
    pub fn next_deadline(&self) -> Option<Instant> {
        match &self.phase {
            TooltipPhase::Idle => None,
            TooltipPhase::Pending { show_at, .. } => Some(*show_at),
            TooltipPhase::Visible { last_seen, .. } => Some(*last_seen + self.watchdog_timeout),
            TooltipPhase::Cooldown { warm_until } => Some(*warm_until),
        }
    }
}

/// Computes the clamped floating tooltip placement rectangle `offset` px off `anchor_rect`.
#[must_use]
pub fn compute_tooltip_rect(
    anchor_rect: LogicalRect,
    tooltip_size: (f32, f32),
    bar_edge: BarEdge,
    monitor_size: (f32, f32),
    offset: f32,
) -> LogicalRect {
    let tw = tooltip_size.0.max(24.0);
    let th = tooltip_size.1.max(20.0);
    let mon_w = monitor_size.0.max(tw + 16.0);
    let mon_h = monitor_size.1.max(th + 16.0);
    let edge_pad = 6.0_f32;
    let max_x = (mon_w - tw - edge_pad).max(edge_pad);
    let max_y = (mon_h - th - edge_pad).max(edge_pad);

    let (raw_x, raw_y) = match bar_edge {
        BarEdge::Top => (
            anchor_rect.x + anchor_rect.width * 0.5 - tw * 0.5,
            anchor_rect.y + anchor_rect.height + offset,
        ),
        BarEdge::Bottom => (
            anchor_rect.x + anchor_rect.width * 0.5 - tw * 0.5,
            anchor_rect.y - offset - th,
        ),
        BarEdge::Left => (
            anchor_rect.x + anchor_rect.width + offset,
            anchor_rect.y + anchor_rect.height * 0.5 - th * 0.5,
        ),
        BarEdge::Right => (
            anchor_rect.x - offset - tw,
            anchor_rect.y + anchor_rect.height * 0.5 - th * 0.5,
        ),
    };

    LogicalRect {
        x: raw_x.round().clamp(edge_pad, max_x),
        y: raw_y.round().clamp(edge_pad, max_y),
        width: tw,
        height: th,
    }
}

/// Computes the clamped floating tooltip placement rectangle for a monitor-local panel control:
/// centered horizontally over `anchor_rect`, placed `offset` px below it (flipping above when near
/// the bottom edge of `monitor_size`).
#[must_use]
pub fn compute_panel_tooltip_rect(
    anchor_rect: LogicalRect,
    tooltip_size: (f32, f32),
    monitor_size: (f32, f32),
    offset: f32,
) -> LogicalRect {
    let tw = tooltip_size.0.max(24.0);
    let th = tooltip_size.1.max(20.0);
    let mon_w = monitor_size.0.max(tw + 16.0);
    let mon_h = monitor_size.1.max(th + 16.0);
    let edge_pad = 6.0_f32;
    let max_x = (mon_w - tw - edge_pad).max(edge_pad);
    let max_y = (mon_h - th - edge_pad).max(edge_pad);

    let raw_x = anchor_rect.x + anchor_rect.width * 0.5 - tw * 0.5;
    let below_y = anchor_rect.y + anchor_rect.height + offset;
    let raw_y = if below_y + th <= mon_h - edge_pad {
        below_y
    } else {
        anchor_rect.y - offset - th
    };

    LogicalRect {
        x: raw_x.round().clamp(edge_pad, max_x),
        y: raw_y.round().clamp(edge_pad, max_y),
        width: tw,
        height: th,
    }
}

/// Computes the monitor-local tooltip rectangle for a [`TooltipRequest`] (bar or panel anchored).
#[must_use]
pub fn compute_request_tooltip_rect(
    req: &TooltipRequest,
    tooltip_size: (f32, f32),
    offset: f32,
) -> LogicalRect {
    if req.is_panel {
        compute_panel_tooltip_rect(req.anchor_rect, tooltip_size, req.monitor_size, offset)
    } else {
        compute_tooltip_rect(
            req.anchor_rect,
            tooltip_size,
            req.bar_edge,
            req.monitor_size,
            offset,
        )
    }
}

/// Converts a monitor-local tooltip rectangle into a Rune [`OverlayPlacement::Rect`] adjusted for
/// Wayland `zwlr_layer_shell_v1` `exclusive_zone = 0` anchoring (`Anchor::Top | Anchor::Left`).
///
/// Rune assigns `exclusive_zone = 0` to `OverlayPlacement::Rect` overlays, so the compositor
/// measures top/left margins relative to the usable work area (after active `Top`/`Left` bar
/// exclusive-zone struts). Subtracting the active `bar_exclusive_zone` along `Top` or `Left`
/// prevents double-counting the bar thickness while preserving exact `Bottom`/`Right` placement.
#[must_use]
pub fn tooltip_overlay_placement(
    rect: LogicalRect,
    bar_edge: BarEdge,
    bar_exclusive_zone: f32,
) -> OverlayPlacement {
    let zone = if bar_exclusive_zone.is_finite() {
        bar_exclusive_zone.max(0.0)
    } else {
        0.0
    };
    let (x, y) = match bar_edge {
        BarEdge::Top => (rect.x, rect.y - zone),
        BarEdge::Left => (rect.x - zone, rect.y),
        BarEdge::Bottom | BarEdge::Right => (rect.x, rect.y),
    };
    OverlayPlacement::Rect {
        x,
        y,
        width: rect.width,
        height: rect.height,
    }
}

/// Estimates a tight bounding width/height for a tooltip label using 11px monospace metrics so
/// Rune's `OverlayPlacement::Rect` wraps text snugly without trailing whitespace.
#[must_use]
pub fn estimate_tooltip_size(label: &str) -> (f32, f32) {
    let max_line_px = label
        .lines()
        .map(|line| {
            line.chars()
                .map(|c| if c.is_ascii() { 6.6_f32 } else { 7.4_f32 })
                .sum::<f32>()
        })
        .fold(6.6_f32, f32::max);
    let line_count = label.lines().count().max(1);
    let chrome_x = TOOLTIP_PAD_X * 2.0 + TOOLTIP_BORDER_WIDTH * 2.0;
    let chrome_y = TOOLTIP_PAD_Y * 2.0 + TOOLTIP_BORDER_WIDTH * 2.0;
    let est_w = (max_line_px + chrome_x).ceil().clamp(36.0, 360.0);
    let est_h = (line_count as f32 * 14.0 + chrome_y)
        .ceil()
        .clamp(22.0, 180.0);
    (est_w, est_h)
}

#[derive(Clone)]
struct TooltipOverlayState {
    text: String,
    border_width: f32,
    corner_radius: f32,
    look: Option<Look>,
}

fn render_tooltip_overlay(state: &TooltipOverlayState, _cx: &mut Cx<TooltipOverlayState>) -> El {
    let (bg, border, fg, font) = match &state.look {
        Some(look) => (
            look.kit.alpha(look.kit.c.bg_base, 0.96),
            look.kit.c.border_base,
            look.kit.c.text_base,
            look.kit.ty.small.lh(14.0),
        ),
        None => (
            Color {
                r: 0.094,
                g: 0.094,
                b: 0.118,
                a: 0.96,
            },
            Color {
                r: 0.353,
                g: 0.376,
                b: 0.447,
                a: 1.0,
            },
            Color {
                r: 0.925,
                g: 0.941,
                b: 0.973,
                a: 1.0,
            },
            rune::TextStyle::new(11.0, 400.0).lh(14.0),
        ),
    };

    let corner_radius = if state.corner_radius.is_finite() {
        state.corner_radius.max(0.0)
    } else {
        0.0
    };

    el().key("floating-tooltip-root")
        .w_full()
        .center()
        .px(TOOLTIP_PAD_X)
        .py(TOOLTIP_PAD_Y)
        .fill(bg)
        .border(state.border_width, border)
        .radius(corner_radius)
        .child(
            text(&state.text)
                .font(font)
                .color(fg)
                .align(rune::Align::Center),
        )
}

/// Dedicated floating tooltip overlay host backed by a single reusable click-through Rune overlay
/// (`OverlayInput::None`, `KeyPolicy::None`, `OverlayPlacement::Rect`, `fit_content_height`).
pub struct TooltipManager {
    machine: Arc<Mutex<TooltipStateMachine>>,
    wake: Arc<Condvar>,
    stopped: Arc<AtomicBool>,
    closed: AtomicBool,
    generation: Arc<AtomicU64>,
    dispatch_lock: Arc<Mutex<()>>,
    last_geometry: Arc<Mutex<Option<(LogicalRect, OverlayPlacement)>>>,
    style: Mutex<(f32, f32)>,
    overlay: Option<OverlayHandle<TooltipOverlayState>>,
}

impl TooltipManager {
    /// Creates a headless [`TooltipManager`] without a Rune overlay or background timer thread
    /// (for deterministic unit tests).
    #[must_use]
    pub fn headless() -> Self {
        Self {
            machine: Arc::new(Mutex::new(TooltipStateMachine::new())),
            wake: Arc::new(Condvar::new()),
            stopped: Arc::new(AtomicBool::new(true)),
            closed: AtomicBool::new(true),
            generation: Arc::new(AtomicU64::new(0)),
            dispatch_lock: Arc::new(Mutex::new(())),
            last_geometry: Arc::new(Mutex::new(None)),
            style: Mutex::new((TOOLTIP_BORDER_WIDTH, 0.0)),
            overlay: None,
        }
    }

    /// Mounts the dedicated floating tooltip overlay on `app` and starts its idle-sleeping timer
    /// thread (0% CPU while idle).
    #[must_use]
    pub fn mount(app: &AppHandle<()>, initial_look: Option<Look>) -> Self {
        let initial_state = TooltipOverlayState {
            text: String::new(),
            border_width: TOOLTIP_BORDER_WIDTH,
            corner_radius: 0.0,
            look: initial_look,
        };
        let handle = app.overlay(move || {
            let options = OverlayOptions {
                placement: Some(OverlayPlacement::Rect {
                    x: 0.0,
                    y: TOOLTIP_OFFSET_PX,
                    width: 120.0,
                    height: 24.0,
                }),
                display: DisplayTarget::Primary,
                level: OverlayLevel::AboveStatus,
                keys: KeyPolicy::None,
                input: OverlayInput::None,
                prewarm: true,
                ..OverlayOptions::default()
            };
            let spec = OverlaySpec::new("runeshell-tooltip", (120.0, 24.0), render_tooltip_overlay)
                .options(options)
                .wayland_layer(WaylandLayer::Overlay)
                .exclusive_zone(ExclusiveZone::None)
                .fit_content_height()
                .max_size((360.0, 180.0));
            (spec, initial_state)
        });

        let machine = Arc::new(Mutex::new(TooltipStateMachine::new()));
        let wake = Arc::new(Condvar::new());
        let stopped = Arc::new(AtomicBool::new(false));
        let generation = Arc::new(AtomicU64::new(0));
        let dispatch_lock = Arc::new(Mutex::new(()));
        let last_geometry = Arc::new(Mutex::new(None));

        {
            let m = Arc::clone(&machine);
            let cv = Arc::clone(&wake);
            let stop = Arc::clone(&stopped);
            let gen_counter = Arc::clone(&generation);
            let dispatch = Arc::clone(&dispatch_lock);
            let geom = Arc::clone(&last_geometry);
            let ov = handle.clone();
            let _ = thread::Builder::new()
                .name("runeshell-tooltip-timer".to_owned())
                .spawn(move || {
                    loop {
                        let mut guard = m.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                        if stop.load(Ordering::Acquire) {
                            break;
                        }
                        let now = Instant::now();
                        let next = match guard.phase() {
                            TooltipPhase::Pending { show_at, .. } => Some(*show_at),
                            TooltipPhase::Cooldown { warm_until } => Some(*warm_until),
                            TooltipPhase::Idle | TooltipPhase::Visible { .. } => None,
                        };
                        match next {
                            None => {
                                // `stop` was verified under `guard` right before waiting, so a
                                // concurrent `close()` that sets `stop` under `machine` cannot
                                // miss this waiter.
                                drop(cv.wait(guard));
                            }
                            Some(deadline) if now >= deadline => {
                                let cmd = guard.tick(now);
                                let cmd_gen = if is_overlay_cmd(&cmd) {
                                    Some(gen_counter.fetch_add(1, Ordering::AcqRel) + 1)
                                } else {
                                    None
                                };
                                drop(guard);
                                if let Some(expected_gen) = cmd_gen {
                                    apply_tooltip_command_serialized(
                                        &dispatch,
                                        &gen_counter,
                                        &geom,
                                        Some(&ov),
                                        expected_gen,
                                        &cmd,
                                    );
                                }
                            }
                            Some(deadline) => {
                                let wait_for = deadline.saturating_duration_since(now);
                                drop(cv.wait_timeout(guard, wait_for));
                            }
                        }
                    }
                });
        }

        Self {
            machine,
            wake,
            stopped,
            closed: AtomicBool::new(false),
            generation,
            dispatch_lock,
            last_geometry,
            style: Mutex::new((TOOLTIP_BORDER_WIDTH, 0.0)),
            overlay: Some(handle),
        }
    }

    /// Updates theme tokens and border/radius settings on the floating tooltip overlay.
    pub fn set_style(&self, look: Look, border_width: f32, corner_radius: f32) {
        let safe_border = if border_width.is_finite() {
            border_width.max(0.0)
        } else {
            TOOLTIP_BORDER_WIDTH
        };
        let safe_radius = if corner_radius.is_finite() {
            corner_radius.max(0.0)
        } else {
            0.0
        };
        *self
            .style
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = (safe_border, safe_radius);
        if let Some(overlay) = &self.overlay {
            overlay.update(move |state, _| {
                state.look = Some(look);
                state.border_width = safe_border;
                state.corner_radius = safe_radius;
            });
        }
    }

    /// Returns the currently configured `(border_width, corner_radius)` style for tooltips.
    #[must_use]
    pub fn style(&self) -> (f32, f32) {
        *self
            .style
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Returns the pending or visible [`TooltipRequest`], if any (useful for deterministic tests).
    #[must_use]
    pub fn pending_or_visible_request(&self) -> Option<TooltipRequest> {
        let guard = self
            .machine
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match guard.phase() {
            TooltipPhase::Pending { request, .. } | TooltipPhase::Visible { request, .. } => {
                Some(request.clone())
            }
            TooltipPhase::Idle | TooltipPhase::Cooldown { .. } => None,
        }
    }

    /// Records a pointer hover entry on a bar element and applies any immediate overlay update.
    pub fn hover_enter(&self, request: TooltipRequest, now: Instant) -> TooltipCommand {
        let (cmd, cmd_gen) = self.transition(|sm| sm.on_hover_enter(request, now), true);
        self.apply_command(cmd_gen, &cmd);
        cmd
    }

    /// Refreshes hover heartbeat for the active widget.
    pub fn hover_heartbeat(&self, owner_id: &str, now: Instant) {
        self.machine
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .on_hover_heartbeat(owner_id, now);
    }

    /// Records a pointer hover exit and hides the tooltip if owned by `owner_id`.
    pub fn hover_leave(&self, owner_id: &str, now: Instant) -> TooltipCommand {
        let (cmd, cmd_gen) = self.transition(|sm| sm.on_hover_leave(owner_id, now), true);
        self.apply_command(cmd_gen, &cmd);
        cmd
    }

    /// Advances timers to `now` (revealing pending tooltips at 400ms or expiring cooldown).
    pub fn tick(&self, now: Instant) -> TooltipCommand {
        let (cmd, cmd_gen) = self.transition(|sm| sm.tick(now), false);
        self.apply_command(cmd_gen, &cmd);
        cmd
    }

    /// Runs the 100ms stale-hover watchdog check.
    pub fn watchdog_tick(&self, now: Instant, hover_alive: bool) -> TooltipCommand {
        let (cmd, cmd_gen) = self.transition(|sm| sm.watchdog_tick(now, hover_alive), true);
        self.apply_command(cmd_gen, &cmd);
        cmd
    }

    /// Returns the monitor-local rectangle of the currently visible tooltip overlay, if any.
    #[must_use]
    pub fn active_rect(&self) -> Option<LogicalRect> {
        self.last_geometry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .map(|(rect, _)| rect)
    }

    /// Returns the active Rune [`OverlayPlacement`] of the currently visible tooltip overlay, if
    /// any.
    #[must_use]
    pub fn active_placement(&self) -> Option<OverlayPlacement> {
        self.last_geometry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .map(|(_, placement)| placement)
    }

    /// Synchronizes an active **visible** or **pending** tooltip whose `owner_id` appears in
    /// `updates` and whose trimmed text changed.
    ///
    /// Returns `true` when the active tooltip was updated or dismissed, or `false` when no change
    /// occurred (performing zero overlay mutations or redraws).
    pub fn sync_owner_texts(&self, updates: &[(String, String)]) -> bool {
        self.sync_owner_texts_inner(None, None, updates)
    }

    /// Synchronizes an active **visible** or **pending** tooltip for a single `owner_id` if its
    /// trimmed text changed.
    pub fn sync_owner_text(&self, owner_id: &str, text: &str) -> bool {
        let now = Instant::now();
        let (changed, cmd, cmd_gen) = {
            let mut guard = self
                .machine
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let (changed, cmd) = guard.sync_active_text(
                None,
                None,
                |active_owner| (active_owner == owner_id).then_some(text),
                now,
            );
            let cmd_gen = if is_overlay_cmd(&cmd) {
                Some(self.generation.fetch_add(1, Ordering::AcqRel) + 1)
            } else {
                None
            };
            if changed && matches!(guard.phase(), TooltipPhase::Idle) {
                self.wake.notify_one();
            }
            (changed, cmd, cmd_gen)
        };
        if changed {
            self.apply_command(cmd_gen, &cmd);
        }
        changed
    }

    /// Synchronizes an active **visible** or **pending** tooltip belonging to the surface
    /// identified by `(monitor_global_id, is_panel)` against freshly rendered `(owner_id, text)`
    /// entries.
    pub fn sync_owner_texts_for_surface(
        &self,
        monitor_global_id: Option<u32>,
        is_panel: bool,
        updates: &[(String, String)],
    ) -> bool {
        self.sync_owner_texts_inner(monitor_global_id, Some(is_panel), updates)
    }

    fn sync_owner_texts_inner(
        &self,
        monitor_global_id: Option<u32>,
        is_panel: Option<bool>,
        updates: &[(String, String)],
    ) -> bool {
        if updates.is_empty() {
            return false;
        }
        let now = Instant::now();
        let (changed, cmd, cmd_gen) = {
            let mut guard = self
                .machine
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let (changed, cmd) = guard.sync_active_text(
                monitor_global_id,
                is_panel,
                |active_owner| {
                    updates
                        .iter()
                        .find(|(id, _)| id == active_owner)
                        .map(|(_, text)| text.as_str())
                },
                now,
            );
            let cmd_gen = if is_overlay_cmd(&cmd) {
                Some(self.generation.fetch_add(1, Ordering::AcqRel) + 1)
            } else {
                None
            };
            if changed && matches!(guard.phase(), TooltipPhase::Idle) {
                self.wake.notify_one();
            }
            (changed, cmd, cmd_gen)
        };
        if changed {
            self.apply_command(cmd_gen, &cmd);
        }
        changed
    }

    /// Dismisses any visible or pending tooltip immediately.
    pub fn dismiss(&self, now: Instant, preserve_warm: bool) -> TooltipCommand {
        let (cmd, cmd_gen) = self.transition(|sm| sm.dismiss(now, preserve_warm), true);
        self.apply_command(cmd_gen, &cmd);
        cmd
    }

    /// Closes the underlying Rune overlay and stops the timer thread during daemon shutdown.
    pub fn close(&self) {
        {
            let _guard = self
                .machine
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            self.stopped.store(true, Ordering::Release);
            self.generation.fetch_add(1, Ordering::AcqRel);
            self.wake.notify_all();
        }
        *self
            .last_geometry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        if !self.closed.swap(true, Ordering::AcqRel)
            && let Some(overlay) = &self.overlay
        {
            let _dispatch = self
                .dispatch_lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            overlay.close();
        }
    }

    fn transition(
        &self,
        f: impl FnOnce(&mut TooltipStateMachine) -> TooltipCommand,
        notify_timer: bool,
    ) -> (TooltipCommand, Option<u64>) {
        let mut guard = self
            .machine
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let cmd = f(&mut guard);
        let cmd_gen = if is_overlay_cmd(&cmd) {
            Some(self.generation.fetch_add(1, Ordering::AcqRel) + 1)
        } else {
            None
        };
        if notify_timer {
            self.wake.notify_one();
        }
        (cmd, cmd_gen)
    }

    fn apply_command(&self, cmd_gen: Option<u64>, cmd: &TooltipCommand) {
        if let Some(expected_gen) = cmd_gen {
            apply_tooltip_command_serialized(
                &self.dispatch_lock,
                &self.generation,
                &self.last_geometry,
                self.overlay.as_ref(),
                expected_gen,
                cmd,
            );
        }
    }
}

impl Drop for TooltipManager {
    fn drop(&mut self) {
        self.close();
    }
}

const fn is_overlay_cmd(cmd: &TooltipCommand) -> bool {
    matches!(cmd, TooltipCommand::Show(_) | TooltipCommand::Hide)
}

const fn tooltip_request_matches_filter(
    request: &TooltipRequest,
    monitor_global_id: Option<u32>,
    is_panel: Option<bool>,
) -> bool {
    if let Some(expected_panel) = is_panel
        && request.is_panel != expected_panel
    {
        return false;
    }
    if let (Some(surface_gid), Some(req_gid)) = (monitor_global_id, request.monitor_global_id)
        && surface_gid != req_gid
    {
        return false;
    }
    true
}

fn apply_tooltip_command_serialized(
    dispatch_lock: &Mutex<()>,
    generation: &AtomicU64,
    last_geometry: &Mutex<Option<(LogicalRect, OverlayPlacement)>>,
    overlay: Option<&OverlayHandle<TooltipOverlayState>>,
    expected_gen: u64,
    cmd: &TooltipCommand,
) {
    let _dispatch = dispatch_lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if expected_gen != generation.load(Ordering::Acquire) {
        return;
    }
    match cmd {
        TooltipCommand::Show(req) => {
            let est = estimate_tooltip_size(&req.text);
            let rect = compute_request_tooltip_rect(req, est, TOOLTIP_OFFSET_PX);
            let placement = tooltip_overlay_placement(rect, req.bar_edge, req.bar_exclusive_zone);
            *last_geometry
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((rect, placement));
            if let Some(overlay) = overlay {
                let label = req.text.clone();
                overlay.set_display(display_target_for_output(req.monitor_global_id));
                overlay.set_placement(Some(placement));
                overlay.resize((rect.width, rect.height));
                overlay.update(move |state, _| {
                    state.text = label;
                });
                overlay.show();
            }
        }
        TooltipCommand::Hide => {
            *last_geometry
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
            if let Some(overlay) = overlay {
                overlay.hide();
            }
        }
        TooltipCommand::Noop | TooltipCommand::ScheduleTick(_) => {}
    }
}

// ============================================================================
// Anchored PopupCard, KeyboardPanel & PopupCoordinator
// ============================================================================

/// Logical bar zone / section used to group panels for `Tab` / `Shift+Tab` cycling.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BarSection {
    Left,
    CenterBegin,
    Center,
    CenterEnd,
    Right,
}

/// Maps a `ShellConfig` [`BarZone`] from `bar.layout` into its [`BarSection`].
#[must_use]
pub const fn bar_zone_to_section(zone: BarZone) -> BarSection {
    match zone {
        BarZone::Left => BarSection::Left,
        BarZone::CenterBegin => BarSection::CenterBegin,
        BarZone::Center => BarSection::Center,
        BarZone::CenterEnd => BarSection::CenterEnd,
        BarZone::Right | BarZone::Tray => BarSection::Right,
    }
}

/// Computes the top-left `(x, y)` origin of a bar overlay surface in monitor-local logical
/// coordinates, accounting for bar edge and optional floating island `(margin_x, margin_y)` insets.
#[must_use]
pub fn bar_surface_origin(
    edge: BarEdge,
    bar_thickness: f32,
    floating_margins: Option<(f32, f32)>,
    monitor_size: (f32, f32),
) -> (f32, f32) {
    bar_surface_origin_with_bleed(edge, bar_thickness, floating_margins, monitor_size, 0.0)
}

/// Computes the top-left `(x, y)` origin of a bar overlay surface in monitor-local logical
/// coordinates, accounting for bar edge, optional floating island `(margin_x, margin_y)` insets,
/// and active `shadow_bleed` expansion (inward on docked bars; inward + outer + side on floating
/// bars).
#[must_use]
pub fn bar_surface_origin_with_bleed(
    edge: BarEdge,
    bar_thickness: f32,
    floating_margins: Option<(f32, f32)>,
    monitor_size: (f32, f32),
    shadow_bleed: f32,
) -> (f32, f32) {
    let mon_w = monitor_size.0.max(320.0);
    let mon_h = monitor_size.1.max(240.0);
    let thickness = bar_thickness.max(0.0);
    let floating = floating_margins.is_some();
    let (fx, fy) = floating_margins.map_or((0.0, 0.0), |(mx, my)| (mx.max(0.0), my.max(0.0)));
    let insets = compute_bar_bleed_insets(edge, (mon_w, mon_h), floating_margins, shadow_bleed);

    match edge {
        BarEdge::Top => {
            let bar_w = if floating {
                (mon_w - 2.0 * fx).max(320.0).min(mon_w)
            } else {
                mon_w
            };
            let surface_w = bar_w + 2.0 * insets.side;
            (
                ((mon_w - surface_w) * 0.5).max(0.0),
                (fy - insets.outer).max(0.0),
            )
        }
        BarEdge::Bottom => {
            let bar_w = if floating {
                (mon_w - 2.0 * fx).max(320.0).min(mon_w)
            } else {
                mon_w
            };
            let surface_w = bar_w + 2.0 * insets.side;
            let surface_h = thickness + insets.outer + insets.inward;
            let margin_bottom = (fy - insets.outer).max(0.0);
            (
                ((mon_w - surface_w) * 0.5).max(0.0),
                (mon_h - surface_h - margin_bottom).max(0.0),
            )
        }
        BarEdge::Left => {
            let bar_h = if floating {
                (mon_h - 2.0 * fy).max(240.0).min(mon_h)
            } else {
                mon_h
            };
            let surface_h = bar_h + 2.0 * insets.side;
            (
                (fx - insets.outer).max(0.0),
                ((mon_h - surface_h) * 0.5).max(0.0),
            )
        }
        BarEdge::Right => {
            let bar_h = if floating {
                (mon_h - 2.0 * fy).max(240.0).min(mon_h)
            } else {
                mon_h
            };
            let surface_h = bar_h + 2.0 * insets.side;
            (
                (mon_w - thickness - insets.inward - fx).max(0.0),
                ((mon_h - surface_h) * 0.5).max(0.0),
            )
        }
    }
}

/// Translates a bar-surface-local bounding box (from `El::on_layout`) into monitor-local logical
/// coordinates.
#[must_use]
pub fn translate_bar_rect_to_monitor(
    bar_local_rect: LogicalRect,
    edge: BarEdge,
    bar_thickness: f32,
    floating_margins: Option<(f32, f32)>,
    monitor_size: (f32, f32),
) -> LogicalRect {
    translate_bar_rect_to_monitor_with_bleed(
        bar_local_rect,
        edge,
        bar_thickness,
        floating_margins,
        monitor_size,
        0.0,
    )
}

/// Translates a bar-surface-local bounding box (from `El::on_layout`) into monitor-local logical
/// coordinates, accounting for active `shadow_bleed` expansion on both docked and floating bars.
#[must_use]
pub fn translate_bar_rect_to_monitor_with_bleed(
    bar_local_rect: LogicalRect,
    edge: BarEdge,
    bar_thickness: f32,
    floating_margins: Option<(f32, f32)>,
    monitor_size: (f32, f32),
    shadow_bleed: f32,
) -> LogicalRect {
    let (ox, oy) = bar_surface_origin_with_bleed(
        edge,
        bar_thickness,
        floating_margins,
        monitor_size,
        shadow_bleed,
    );
    LogicalRect {
        x: bar_local_rect.x + ox,
        y: bar_local_rect.y + oy,
        width: bar_local_rect.width,
        height: bar_local_rect.height,
    }
}

/// Computes a section-aware fallback anchor rectangle in monitor-local coordinates when no live
/// `El::on_layout` bounding box has been captured yet (e.g. IPC summon before first layout).
#[must_use]
pub fn fallback_anchor_for_section(
    section: BarSection,
    bar_edge: BarEdge,
    bar_thickness: f32,
    floating_margins: Option<(f32, f32)>,
    gaps_out: f32,
    monitor_size: (f32, f32),
) -> LogicalRect {
    let mon_w = monitor_size.0.max(320.0);
    let mon_h = monitor_size.1.max(240.0);
    let thickness = bar_thickness.max(1.0);
    let edge_margin = gaps_out.max(8.0);
    let slot = 40.0_f32;
    let (origin_x, origin_y) =
        bar_surface_origin(bar_edge, thickness, floating_margins, (mon_w, mon_h));

    if bar_edge.is_horizontal() {
        let min_x = (origin_x + edge_margin).min((mon_w - slot).max(0.0));
        let max_x = (mon_w - origin_x - edge_margin - slot).max(min_x);
        let x = match section {
            BarSection::Left => min_x,
            BarSection::CenterBegin => (mon_w * 0.5 - slot * 2.0).clamp(min_x, max_x),
            BarSection::Center => (mon_w * 0.5 - slot * 0.5).clamp(min_x, max_x),
            BarSection::CenterEnd => (mon_w * 0.5 + slot).clamp(min_x, max_x),
            BarSection::Right => max_x,
        };
        LogicalRect {
            x,
            y: origin_y,
            width: slot,
            height: thickness,
        }
    } else {
        let min_y = (origin_y + edge_margin).min((mon_h - slot).max(0.0));
        let max_y = (mon_h - origin_y - edge_margin - slot).max(min_y);
        let y = match section {
            BarSection::Left => min_y,
            BarSection::CenterBegin => (mon_h * 0.5 - slot * 2.0).clamp(min_y, max_y),
            BarSection::Center => (mon_h * 0.5 - slot * 0.5).clamp(min_y, max_y),
            BarSection::CenterEnd => (mon_h * 0.5 + slot).clamp(min_y, max_y),
            BarSection::Right => max_y,
        };
        LogicalRect {
            x: origin_x,
            y,
            width: thickness,
            height: slot,
        }
    }
}

/// Recorded monitor-local bounding box for a rendered bar widget.
#[derive(Clone, Debug, PartialEq)]
pub struct BarWidgetAnchor {
    pub owner_id: String,
    pub monitor_name: String,
    pub monitor_global_id: Option<u32>,
    pub section: BarSection,
    pub order: usize,
    pub rect: LogicalRect,
    /// Whether the widget's extension declares `ExtensionKind::Panel` and participates in
    /// `Tab` / `Shift+Tab` same-section panel cycling.
    pub has_panel: bool,
}

/// Thread-safe registry of live bar widget anchor rectangles keyed by `(monitor_name, owner_id)`.
#[derive(Debug, Default)]
pub struct BarAnchorRegistry {
    entries: Mutex<BTreeMap<(String, String), BarWidgetAnchor>>,
}

impl BarAnchorRegistry {
    /// Creates an empty [`BarAnchorRegistry`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records or updates a widget's monitor-local anchor rectangle.
    ///
    /// Ignores non-finite or zero-area rectangles so hidden/unlaid-out widgets never overwrite a
    /// valid captured anchor.
    pub fn record(&self, anchor: BarWidgetAnchor) {
        let r = anchor.rect;
        if !r.x.is_finite()
            || !r.y.is_finite()
            || !r.width.is_finite()
            || !r.height.is_finite()
            || r.width <= 0.0
            || r.height <= 0.0
        {
            return;
        }
        let key = (anchor.monitor_name.clone(), anchor.owner_id.clone());
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(key, anchor);
    }

    /// Looks up a captured anchor for `owner_id` on `monitor_name` / `monitor_global_id`.
    ///
    /// Exact `(monitor_name, owner_id)` and `monitor_global_id` matches take priority so a
    /// secondary monitor never borrows coordinates from a differently-sized monitor or stale
    /// `"primary"` startup entry; `"primary"` is only used when explicitly requested or when no
    /// concrete non-`"primary"` monitors have been recorded yet.
    #[must_use]
    pub fn get(
        &self,
        monitor_name: Option<&str>,
        monitor_global_id: Option<u32>,
        owner_id: &str,
    ) -> Option<BarWidgetAnchor> {
        let guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let normalized_name = monitor_name.filter(|s| !s.is_empty());

        if let Some(name) = normalized_name
            && let Some(exact) = guard.get(&(name.to_owned(), owner_id.to_owned()))
        {
            return Some(exact.clone());
        }

        if let Some(gid) = monitor_global_id
            && let Some(by_gid) = guard
                .values()
                .find(|entry| entry.owner_id == owner_id && entry.monitor_global_id == Some(gid))
        {
            return Some(by_gid.clone());
        }

        let has_concrete_monitors = guard
            .values()
            .any(|entry| entry.monitor_name != "primary" || entry.monitor_global_id.is_some());
        let concrete_monitor_requested =
            normalized_name.is_some_and(|n| n != "primary") || monitor_global_id.is_some();

        if (!concrete_monitor_requested || !has_concrete_monitors)
            && let Some(primary) = guard.get(&("primary".to_owned(), owner_id.to_owned()))
        {
            return Some(primary.clone());
        }

        if normalized_name.is_none() && monitor_global_id.is_none() {
            return guard
                .values()
                .find(|entry| entry.owner_id == owner_id)
                .cloned();
        }

        None
    }

    /// Returns any recorded anchor for `owner_id` across connected monitors (used as a tie-breaker
    /// when a popout request omits `monitor` and Hyprland reports no focused monitor).
    #[must_use]
    pub fn any_for_owner(&self, owner_id: &str) -> Option<BarWidgetAnchor> {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .find(|entry| entry.owner_id == owner_id)
            .cloned()
    }

    /// Returns all recorded widget anchors matching `monitor_name` or `monitor_global_id`.
    ///
    /// When concrete monitor entries exist for the requested monitor, stale `"primary"` startup
    /// entries are excluded so they can never overwrite real monitor-specific anchors.
    #[must_use]
    pub fn anchors_for_monitor(
        &self,
        monitor_name: Option<&str>,
        monitor_global_id: Option<u32>,
    ) -> Vec<BarWidgetAnchor> {
        let guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let normalized_name = monitor_name.filter(|s| !s.is_empty());

        if normalized_name.is_some() || monitor_global_id.is_some() {
            let concrete: Vec<BarWidgetAnchor> = guard
                .values()
                .filter(|entry| {
                    let name_matches = normalized_name.is_some_and(|n| entry.monitor_name == n);
                    let gid_matches =
                        monitor_global_id.is_some_and(|gid| entry.monitor_global_id == Some(gid));
                    name_matches || gid_matches
                })
                .cloned()
                .collect();
            if !concrete.is_empty() {
                return concrete;
            }
            let has_other_concrete_monitors = guard
                .values()
                .any(|entry| entry.monitor_name != "primary" || entry.monitor_global_id.is_some());
            if !has_other_concrete_monitors {
                return guard
                    .values()
                    .filter(|entry| entry.monitor_name == "primary")
                    .cloned()
                    .collect();
            }
            return Vec::new();
        }

        let primary_only: Vec<BarWidgetAnchor> = guard
            .values()
            .filter(|entry| entry.monitor_name == "primary")
            .cloned()
            .collect();
        if !primary_only.is_empty() {
            primary_only
        } else {
            guard.values().cloned().collect()
        }
    }

    /// Removes all anchors associated with connector `monitor_name`.
    pub fn clear_monitor(&self, monitor_name: &str) {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|(mon, _), _| mon != monitor_name);
    }

    /// Removes all anchors associated with `wl_output` global `monitor_global_id`.
    pub fn clear_monitor_global_id(&self, monitor_global_id: u32) {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|_, entry| entry.monitor_global_id != Some(monitor_global_id));
    }

    /// Returns the total number of recorded `(monitor, widget)` anchor entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    /// Returns `true` if no widget anchors have been recorded yet.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Computes an anchored popup or panel card rectangle clamped within `monitor_size` with `gaps_out`
/// screen-edge margins.
#[must_use]
pub fn compute_popup_rect(
    anchor_rect: LogicalRect,
    popup_size: (f32, f32),
    bar_edge: BarEdge,
    bar_thickness: f32,
    gaps_out: f32,
    monitor_size: (f32, f32),
) -> LogicalRect {
    let margin = gaps_out.max(0.0);
    let clearance = bar_thickness.max(0.0);
    let mon_w = monitor_size.0.max(320.0);
    let mon_h = monitor_size.1.max(240.0);
    let avail_w = if bar_edge.is_vertical() {
        (mon_w - clearance - margin * 2.0).max(120.0)
    } else {
        (mon_w - margin * 2.0).max(120.0)
    };
    let avail_h = if bar_edge.is_horizontal() {
        (mon_h - clearance - margin * 2.0).max(48.0)
    } else {
        (mon_h - margin * 2.0).max(48.0)
    };
    let pw = popup_size.0.clamp(120.0, avail_w);
    let ph = popup_size.1.clamp(48.0, avail_h);

    let max_x = (mon_w - pw - margin).max(margin);
    let max_y = (mon_h - ph - margin).max(margin);

    let (raw_x, raw_y) = match bar_edge {
        BarEdge::Top => (
            anchor_rect.x + anchor_rect.width * 0.5 - pw * 0.5,
            clearance + margin,
        ),
        BarEdge::Bottom => (
            anchor_rect.x + anchor_rect.width * 0.5 - pw * 0.5,
            mon_h - clearance - margin - ph,
        ),
        BarEdge::Left => (
            clearance + margin,
            anchor_rect.y + anchor_rect.height * 0.5 - ph * 0.5,
        ),
        BarEdge::Right => (
            mon_w - clearance - margin - pw,
            anchor_rect.y + anchor_rect.height * 0.5 - ph * 0.5,
        ),
    };

    LogicalRect {
        x: raw_x.round().clamp(margin, max_x),
        y: raw_y.round().clamp(margin, max_y),
        width: pw,
        height: ph,
    }
}

/// Specification for a lightweight anchored popup card (e.g. Tray DBusMenu, Manage Tray, Media).
#[derive(Clone, Debug, PartialEq)]
pub struct PopupCardSpec {
    pub owner_id: String,
    pub namespace: String,
    pub section: BarSection,
    pub anchor_rect: LogicalRect,
    pub size: (f32, f32),
    pub max_height: Option<f32>,
    pub bar_edge: BarEdge,
    pub bar_thickness: f32,
    pub gaps_out: f32,
    pub monitor_size: (f32, f32),
    pub monitor_global_id: Option<u32>,
    pub fit_height: bool,
    pub outside_click_dismiss: bool,
}

impl PopupCardSpec {
    /// Computes the clamped screen-local rectangle for this popup card.
    #[must_use]
    pub fn resolved_rect(&self) -> LogicalRect {
        compute_popup_rect(
            self.anchor_rect,
            self.size,
            self.bar_edge,
            self.bar_thickness,
            self.gaps_out,
            self.monitor_size,
        )
    }

    /// Builds Rune [`OverlayOptions`] for this lightweight anchored popup card.
    #[must_use]
    pub fn overlay_options(&self) -> OverlayOptions {
        OverlayOptions {
            placement: Some(self.resolved_rect().to_overlay_placement()),
            display: display_target_for_output(self.monitor_global_id),
            level: OverlayLevel::AboveStatus,
            keys: KeyPolicy::OnDemand,
            input: OverlayInput::All,
            prewarm: false,
            ..OverlayOptions::default()
        }
    }
}

/// Specification for a full keyboard-navigable anchored panel (Clock, Weather, Elsewhen, Network,
/// MV7+, Power, Monitor, OmaRGB, Key Visualizer).
///
/// Mounted as a fullscreen transparent dismiss backdrop (`OverlayPlacement::FullScreen`,
/// `OverlayInput::All`) with the anchored panel card positioned at [`Self::card_rect`], 75ms
/// `KeyPolicy::Exclusive` → `KeyPolicy::OnDemand` focus priming, single-click bar-strip
/// forwarding, multi-monitor dismiss twins, and `Tab` / `Shift+Tab` same-section panel cycling.
#[derive(Clone, Debug, PartialEq)]
pub struct KeyboardPanelSpec {
    pub owner_id: String,
    pub namespace: String,
    pub section: BarSection,
    pub anchor_rect: LogicalRect,
    pub card_size: (f32, f32),
    pub bar_edge: BarEdge,
    pub bar_thickness: f32,
    pub gaps_out: f32,
    pub monitor_size: (f32, f32),
    pub monitor_global_id: Option<u32>,
    pub focus_prime_duration: Duration,
}

impl KeyboardPanelSpec {
    /// Computes the anchored card's position inside the fullscreen dismiss backdrop.
    #[must_use]
    pub fn card_rect(&self) -> LogicalRect {
        compute_popup_rect(
            self.anchor_rect,
            self.card_size,
            self.bar_edge,
            self.bar_thickness,
            self.gaps_out,
            self.monitor_size,
        )
    }

    /// Builds Rune [`OverlayOptions`] for the fullscreen dismiss backdrop starting in
    /// `KeyPolicy::Exclusive` focus-priming mode.
    #[must_use]
    pub fn backdrop_overlay_options(&self) -> OverlayOptions {
        OverlayOptions {
            placement: Some(OverlayPlacement::FullScreen),
            display: display_target_for_output(self.monitor_global_id),
            level: OverlayLevel::AboveStatus,
            keys: KeyPolicy::Exclusive,
            input: OverlayInput::All,
            prewarm: false,
            ..OverlayOptions::default()
        }
    }

    /// Returns the effective [`KeyPolicy`] at `now` given the panel's `opened_at` timestamp.
    #[must_use]
    pub fn key_policy_at(&self, opened_at: Instant, now: Instant) -> KeyPolicy {
        if now.saturating_duration_since(opened_at) < self.focus_prime_duration {
            KeyPolicy::Exclusive
        } else {
            KeyPolicy::OnDemand
        }
    }
}

/// Unified descriptor for an active anchored popout managed by [`PopupCoordinator`].
#[derive(Clone, Debug, PartialEq)]
pub enum PopoutKind {
    Card(PopupCardSpec),
    KeyboardPanel(KeyboardPanelSpec),
}

impl PopoutKind {
    /// Returns the bar widget/extension ID that owns this popout.
    #[must_use]
    pub fn owner_id(&self) -> &str {
        match self {
            Self::Card(c) => &c.owner_id,
            Self::KeyboardPanel(p) => &p.owner_id,
        }
    }

    /// Returns the bar section containing the owner widget.
    #[must_use]
    pub const fn section(&self) -> BarSection {
        match self {
            Self::Card(c) => c.section,
            Self::KeyboardPanel(p) => p.section,
        }
    }

    /// Returns the target `wl_output` global ID, if bound to a specific monitor.
    #[must_use]
    pub const fn monitor_global_id(&self) -> Option<u32> {
        match self {
            Self::Card(c) => c.monitor_global_id,
            Self::KeyboardPanel(p) => p.monitor_global_id,
        }
    }

    /// Returns the anchored card's resolved monitor-local rectangle.
    #[must_use]
    pub fn card_rect(&self) -> LogicalRect {
        match self {
            Self::Card(c) => c.resolved_rect(),
            Self::KeyboardPanel(p) => p.card_rect(),
        }
    }

    /// Returns the host bar edge and thickness.
    #[must_use]
    pub const fn bar_geometry(&self) -> (BarEdge, f32, (f32, f32)) {
        match self {
            Self::Card(c) => (c.bar_edge, c.bar_thickness, c.monitor_size),
            Self::KeyboardPanel(p) => (p.bar_edge, p.bar_thickness, p.monitor_size),
        }
    }
}

/// Focus-priming lifecycle for an active [`KeyboardPanelSpec`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FocusPrimePhase {
    /// Within the 75ms exclusive focus-priming window.
    PrimingExclusive { until: Instant },
    /// Priming complete; panel operates with `KeyPolicy::OnDemand`.
    OnDemand,
    /// Not a keyboard panel (no focus priming required).
    NotApplicable,
}

/// State tracked for the single active popup/panel in [`PopupCoordinator`].
#[derive(Clone, Debug, PartialEq)]
pub struct ActivePopout {
    pub kind: PopoutKind,
    pub opened_at: Instant,
    pub focus_phase: FocusPrimePhase,
}

impl ActivePopout {
    /// Returns the active [`KeyPolicy`] for this popout.
    #[must_use]
    pub const fn active_key_policy(&self) -> KeyPolicy {
        match self.focus_phase {
            FocusPrimePhase::PrimingExclusive { .. } => KeyPolicy::Exclusive,
            FocusPrimePhase::OnDemand => KeyPolicy::OnDemand,
            FocusPrimePhase::NotApplicable => KeyPolicy::OnDemand,
        }
    }
}

/// Transition returned by [`PopupCoordinator::request_popout`].
#[derive(Clone, Debug, PartialEq)]
pub enum PopoutTransition {
    /// Opened a new popout when none was previously active.
    Opened { active: ActivePopout },
    /// Closed a previous popout (owned by `previous_owner`) and opened the new one.
    Replaced {
        previous_owner: String,
        active: ActivePopout,
    },
    /// Request targeted the currently active owner with `toggle = true`, closing it.
    ToggledOff { previous_owner: String },
}

/// Hit-testable bar widget target registered via `El::on_layout` for single-click bar switching
/// and `Tab` / `Shift+Tab` panel cycling.
#[derive(Clone, Debug, PartialEq)]
pub struct BarHitTarget {
    pub owner_id: String,
    pub section: BarSection,
    /// Ordering index within `section` (left-to-right or top-to-bottom).
    pub order: usize,
    pub rect: LogicalRect,
    pub monitor_global_id: Option<u32>,
    /// Whether this bar widget opens a panel that participates in `Tab` / `Shift+Tab` cycling.
    pub has_panel: bool,
}

/// Result of clicking on a [`KeyboardPanelSpec`] fullscreen backdrop.
#[derive(Clone, Debug, PartialEq)]
pub enum BackdropClickOutcome {
    /// Click landed inside the anchored panel card itself (do not dismiss).
    InsideCard,
    /// Click landed on another bar widget inside the bar strip; dismiss current panel and forward
    /// the click to `target_owner_id` in a single click.
    ForwardToBarWidget {
        target_owner_id: String,
        target_rect: LogicalRect,
        point: (f32, f32),
    },
    /// Click landed outside the card (either desktop backdrop, empty bar strip, or same owner).
    Dismiss,
}

/// Coordinates single-active-popup state, `active_popout_owner` tracking, 75ms focus priming,
/// single-click bar-strip forwarding, secondary-monitor dismiss helpers, and `Tab` / `Shift+Tab`
/// same-section panel cycling.
#[derive(Clone, Debug, Default)]
pub struct PopupCoordinator {
    active: Option<ActivePopout>,
    bar_targets: Vec<BarHitTarget>,
}

impl PopupCoordinator {
    /// Creates an empty [`PopupCoordinator`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the currently active popout, if any.
    #[must_use]
    pub const fn active(&self) -> Option<&ActivePopout> {
        self.active.as_ref()
    }

    /// Returns the resolved monitor-local card rectangle for the currently active popout, if any.
    #[must_use]
    pub fn active_rect(&self) -> Option<LogicalRect> {
        self.active.as_ref().map(|a| a.kind.card_rect())
    }

    /// Returns the ID of the bar widget currently owning an open popup/panel (used by the bar to
    /// draw the `2px` accent indicator under that widget).
    #[must_use]
    pub fn active_popout_owner(&self) -> Option<&str> {
        self.active.as_ref().map(|a| a.kind.owner_id())
    }

    /// Looks up a registered [`BarHitTarget`] for `owner_id` on `monitor_global_id`.
    #[must_use]
    pub fn find_bar_target(
        &self,
        owner_id: &str,
        monitor_global_id: Option<u32>,
    ) -> Option<&BarHitTarget> {
        self.bar_targets
            .iter()
            .find(|t| t.owner_id == owner_id && t.monitor_global_id == monitor_global_id)
            .or_else(|| {
                monitor_global_id
                    .is_none()
                    .then(|| self.bar_targets.iter().find(|t| t.owner_id == owner_id))
                    .flatten()
            })
    }

    /// Requests opening (or toggling) a popup or keyboard panel.
    ///
    /// Enforces the single-active-popup invariant: opening a popout for a new owner always
    /// replaces/closes the previously active popup/panel.
    pub fn request_popout(
        &mut self,
        kind: PopoutKind,
        toggle_if_same: bool,
        now: Instant,
    ) -> PopoutTransition {
        let next_owner = kind.owner_id().to_owned();
        if let Some(prev) = self.active.take() {
            let prev_owner = prev.kind.owner_id().to_owned();
            if toggle_if_same && prev_owner == next_owner {
                return PopoutTransition::ToggledOff {
                    previous_owner: prev_owner,
                };
            }
            let active = build_active_popout(kind, now);
            self.active = Some(active.clone());
            return PopoutTransition::Replaced {
                previous_owner: prev_owner,
                active,
            };
        }

        let active = build_active_popout(kind, now);
        self.active = Some(active.clone());
        PopoutTransition::Opened { active }
    }

    /// Convenience helper matching `request_popout(owner_id, anchor_rect, monitor_global_id)`
    /// for quick popup cards using default bar thickness (`30px`) and gaps (`8px`).
    ///
    /// Automatically inherits [`BarSection`] from any matching registered [`BarHitTarget`].
    pub fn request_anchored_card(
        &mut self,
        owner_id: impl Into<String>,
        anchor_rect: LogicalRect,
        size: (f32, f32),
        monitor_size: (f32, f32),
        monitor_global_id: Option<u32>,
        now: Instant,
    ) -> PopoutTransition {
        let owner = owner_id.into();
        let section = self
            .bar_targets
            .iter()
            .find(|t| t.owner_id == owner && t.monitor_global_id == monitor_global_id)
            .map_or(BarSection::Right, |t| t.section);
        let spec = PopupCardSpec {
            namespace: format!("runeshell-popup-{owner}"),
            owner_id: owner,
            section,
            anchor_rect,
            size,
            max_height: None,
            bar_edge: BarEdge::Top,
            bar_thickness: 30.0,
            gaps_out: 8.0,
            monitor_size,
            monitor_global_id,
            fit_height: true,
            outside_click_dismiss: true,
        };
        self.request_popout(PopoutKind::Card(spec), true, now)
    }

    /// Dismisses the currently active popout, returning it if one was open.
    pub fn dismiss(&mut self) -> Option<ActivePopout> {
        self.active.take()
    }

    /// Dismisses the active popout only if it is owned by `owner_id`.
    pub fn dismiss_if_owner(&mut self, owner_id: &str) -> bool {
        if self.active_popout_owner() == Some(owner_id) {
            self.active = None;
            true
        } else {
            false
        }
    }

    /// Dismisses the active popout if it is anchored on `monitor_global_id` (e.g. when that
    /// Wayland output is unplugged).
    pub fn dismiss_for_monitor(&mut self, monitor_global_id: u32) -> Option<ActivePopout> {
        if self
            .active
            .as_ref()
            .is_some_and(|a| a.kind.monitor_global_id() == Some(monitor_global_id))
        {
            self.active.take()
        } else {
            None
        }
    }

    /// Advances the 75ms `KeyPolicy::Exclusive` → `KeyPolicy::OnDemand` focus-priming state
    /// machine to `now`. Returns `true` on the exact transition from `PrimingExclusive` to
    /// `OnDemand`.
    pub fn advance_focus_prime(&mut self, now: Instant) -> bool {
        let Some(active) = &mut self.active else {
            return false;
        };
        if let FocusPrimePhase::PrimingExclusive { until } = active.focus_phase
            && now >= until
        {
            active.focus_phase = FocusPrimePhase::OnDemand;
            return true;
        }
        false
    }

    /// Registers or updates a hit-testable bar widget target for single-click bar switching and
    /// same-section panel cycling.
    pub fn register_bar_target(&mut self, target: BarHitTarget) {
        if let Some(existing) = self.bar_targets.iter_mut().find(|t| {
            t.owner_id == target.owner_id && t.monitor_global_id == target.monitor_global_id
        }) {
            *existing = target;
        } else {
            self.bar_targets.push(target);
        }
    }

    /// Removes all registered bar hit targets associated with `monitor_global_id`.
    pub fn clear_bar_targets_for_monitor(&mut self, monitor_global_id: Option<u32>) {
        self.bar_targets
            .retain(|t| t.monitor_global_id != monitor_global_id);
    }

    /// Resolves a click at `(x, y)` on the active panel's fullscreen dismiss backdrop:
    /// - Inside the panel card → [`BackdropClickOutcome::InsideCard`]
    /// - Inside the bar strip over a different bar widget → [`BackdropClickOutcome::ForwardToBarWidget`]
    /// - Anywhere else (desktop, empty bar strip, or same owner) → [`BackdropClickOutcome::Dismiss`]
    #[must_use]
    pub fn handle_backdrop_click(&self, x: f32, y: f32) -> BackdropClickOutcome {
        let Some(active) = &self.active else {
            return BackdropClickOutcome::Dismiss;
        };
        if active.kind.card_rect().contains(x, y) {
            return BackdropClickOutcome::InsideCard;
        }

        let (bar_edge, bar_thickness, monitor_size) = active.kind.bar_geometry();
        if is_point_in_bar_strip(x, y, bar_edge, bar_thickness, monitor_size) {
            let monitor = active.kind.monitor_global_id();
            let current_owner = active.kind.owner_id();
            if let Some(hit) = self
                .bar_targets
                .iter()
                .find(|t| t.monitor_global_id == monitor && t.rect.contains(x, y))
            {
                if hit.owner_id == current_owner {
                    return BackdropClickOutcome::Dismiss;
                }
                return BackdropClickOutcome::ForwardToBarWidget {
                    target_owner_id: hit.owner_id.clone(),
                    target_rect: hit.rect,
                    point: (x, y),
                };
            }
        }

        BackdropClickOutcome::Dismiss
    }

    /// Cycles to the next (`forward = true`, `Tab`) or previous (`forward = false`, `Shift+Tab`)
    /// panel-capable widget in the same [`BarSection`] on the active panel's monitor.
    #[must_use]
    pub fn cycle_same_section_panel(&self, forward: bool) -> Option<&BarHitTarget> {
        let active = self.active.as_ref()?;
        let section = active.kind.section();
        let monitor = active.kind.monitor_global_id();
        let current_owner = active.kind.owner_id();

        let mut peers: Vec<&BarHitTarget> = self
            .bar_targets
            .iter()
            .filter(|t| t.has_panel && t.section == section && t.monitor_global_id == monitor)
            .collect();
        if peers.len() < 2 {
            return None;
        }
        peers.sort_by(|a, b| {
            a.order
                .cmp(&b.order)
                .then_with(|| a.owner_id.cmp(&b.owner_id))
        });

        let idx = peers.iter().position(|t| t.owner_id == current_owner)?;
        let next_idx = if forward {
            (idx + 1) % peers.len()
        } else {
            (idx + peers.len() - 1) % peers.len()
        };
        peers.get(next_idx).copied()
    }

    /// Returns all connected secondary outputs (excluding the active panel's monitor) that should
    /// mount transparent fullscreen outside-click dismiss overlays while a keyboard panel is open.
    ///
    /// Returns an empty list if no popout is active or if the active popout does not specify a
    /// concrete `monitor_global_id` (avoiding covering the active panel's own monitor).
    #[must_use]
    pub fn secondary_dismiss_monitors<'a>(
        &self,
        outputs: &'a BTreeMap<u32, OutputInfo>,
    ) -> Vec<&'a OutputInfo> {
        let Some(active) = &self.active else {
            return Vec::new();
        };
        let Some(active_gid) = active.kind.monitor_global_id() else {
            return Vec::new();
        };
        outputs
            .values()
            .filter(|out| out.global_name != active_gid)
            .collect()
    }
}

fn build_active_popout(kind: PopoutKind, now: Instant) -> ActivePopout {
    let focus_phase = match &kind {
        PopoutKind::KeyboardPanel(panel) => {
            if panel.focus_prime_duration.is_zero() {
                FocusPrimePhase::OnDemand
            } else {
                FocusPrimePhase::PrimingExclusive {
                    until: now + panel.focus_prime_duration,
                }
            }
        }
        PopoutKind::Card(_) => FocusPrimePhase::NotApplicable,
    };
    ActivePopout {
        kind,
        opened_at: now,
        focus_phase,
    }
}

/// Returns `true` if monitor-local point `(x, y)` lies inside the bar's screen-edge strip.
#[must_use]
pub fn is_point_in_bar_strip(
    x: f32,
    y: f32,
    bar_edge: BarEdge,
    bar_thickness: f32,
    monitor_size: (f32, f32),
) -> bool {
    let t = bar_thickness.max(0.0);
    match bar_edge {
        BarEdge::Top => y >= 0.0 && y < t,
        BarEdge::Bottom => y >= (monitor_size.1 - t) && y <= monitor_size.1,
        BarEdge::Left => x >= 0.0 && x < t,
        BarEdge::Right => x >= (monitor_size.0 - t) && x <= monitor_size.0,
    }
}

/// Secondary-monitor transparent fullscreen backdrop overlay used to dismiss an active
/// [`KeyboardPanelSpec`] when the user clicks on another monitor.
pub struct DismissBackdropHandle {
    handles: Vec<OverlayHandle<DismissBackdropState>>,
}

struct DismissBackdropState {
    on_dismiss: Arc<dyn Fn() + Send + Sync>,
}

fn render_dismiss_backdrop(
    _state: &DismissBackdropState,
    _cx: &mut Cx<DismissBackdropState>,
) -> El {
    el().key("secondary-dismiss-backdrop")
        .w_full()
        .h_full()
        .on_press(|state: &mut DismissBackdropState| {
            (state.on_dismiss)();
        })
}

impl DismissBackdropHandle {
    /// Mounts transparent fullscreen dismiss overlays on every secondary monitor in `monitors`.
    #[must_use]
    pub fn mount_for_monitors(
        app: &AppHandle<()>,
        monitors: &[&OutputInfo],
        on_dismiss: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        let callback: Arc<dyn Fn() + Send + Sync> = Arc::new(on_dismiss);
        let mut handles = Vec::with_capacity(monitors.len());
        for mon in monitors {
            let gid = mon.global_name;
            let size = mon.logical_size();
            let cb = Arc::clone(&callback);
            let handle = app.overlay(move || {
                let options = OverlayOptions {
                    placement: Some(OverlayPlacement::FullScreen),
                    display: DisplayTarget::Native(NativeDisplayId::Wayland(gid)),
                    level: OverlayLevel::AboveStatus,
                    keys: KeyPolicy::None,
                    input: OverlayInput::All,
                    prewarm: false,
                    ..OverlayOptions::default()
                };
                let spec = OverlaySpec::new("runeshell-dismiss", size, render_dismiss_backdrop)
                    .options(options)
                    .wayland_layer(WaylandLayer::Overlay)
                    .exclusive_zone(ExclusiveZone::Ignore);
                (spec, DismissBackdropState { on_dismiss: cb })
            });
            handle.show();
            handles.push(handle);
        }
        Self { handles }
    }

    /// Closes all mounted secondary-monitor dismiss backdrops.
    pub fn close_all(mut self) {
        for handle in self.handles.drain(..) {
            handle.close();
        }
    }
}

impl Drop for DismissBackdropHandle {
    fn drop(&mut self) {
        for handle in self.handles.drain(..) {
            handle.close();
        }
    }
}

// ============================================================================
// Fullscreen HUD Overlay Host (Dynamic OverlayInput Switching)
// ============================================================================

/// Specification for a fullscreen HUD overlay (such as `key-visualizer`) that can switch its
/// [`OverlayInput`] dynamically between `None` (click-through), `Regions` (interactive drag
/// handles via `El::hit()`), and `All`.
#[derive(Clone, Debug, PartialEq)]
pub struct HudOverlaySpec {
    pub id: String,
    pub namespace: &'static str,
    pub monitor_global_id: Option<u32>,
    pub monitor_size: (f32, f32),
    pub initial_input: OverlayInput,
    pub level: OverlayLevel,
}

impl HudOverlaySpec {
    /// Builds Rune [`OverlayOptions`] for this fullscreen HUD overlay.
    #[must_use]
    pub fn overlay_options(&self) -> OverlayOptions {
        OverlayOptions {
            placement: Some(OverlayPlacement::FullScreen),
            display: display_target_for_output(self.monitor_global_id),
            level: self.level,
            keys: KeyPolicy::None,
            input: self.initial_input,
            prewarm: false,
            ..OverlayOptions::default()
        }
    }
}

/// Handle for a mounted fullscreen HUD overlay supporting live `OverlayInput` transitions.
pub struct HudOverlayHandle<T: 'static> {
    spec: HudOverlaySpec,
    handle: OverlayHandle<T>,
    current_input: Mutex<OverlayInput>,
}

impl<T: Send + 'static> HudOverlayHandle<T> {
    /// Mounts a fullscreen HUD overlay on `app` with `render` and `initial_state`.
    #[must_use]
    pub fn mount(
        app: &AppHandle<()>,
        spec: HudOverlaySpec,
        render: fn(&T, &mut Cx<T>) -> El,
        initial_state: T,
    ) -> Self {
        let initial_input = spec.initial_input;
        let options = spec.overlay_options();
        let ns = spec.namespace;
        let size = spec.monitor_size;
        let layer = wayland_layer_for_level(spec.level);
        let handle = app.overlay(move || {
            let configured = OverlaySpec::new(ns, size, render)
                .options(options)
                .wayland_layer(layer)
                .exclusive_zone(ExclusiveZone::Ignore);
            (configured, initial_state)
        });
        Self {
            spec,
            handle,
            current_input: Mutex::new(initial_input),
        }
    }

    /// Returns the overlay's stable identifier.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.spec.id
    }

    /// Returns the most recently applied [`OverlayInput`] mode.
    #[must_use]
    pub fn input_mode(&self) -> OverlayInput {
        *self
            .current_input
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Dynamically switches this HUD overlay between `OverlayInput::None`,
    /// `OverlayInput::Regions`, and `OverlayInput::All`.
    pub fn set_input(&self, input: OverlayInput) {
        let changed = {
            let mut guard = self
                .current_input
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if *guard != input {
                *guard = input;
                true
            } else {
                false
            }
        };
        if changed {
            self.handle.set_input(input);
        }
    }

    /// Reveals the HUD overlay.
    pub fn show(&self) {
        self.handle.show();
    }

    /// Hides the HUD overlay.
    pub fn hide(&self) {
        self.handle.hide();
    }

    /// Updates the HUD overlay state on Rune's UI thread.
    pub fn update(&self, f: impl FnOnce(&mut T, &mut rune::Tx) + Send + 'static) {
        self.handle.update(f);
    }

    /// Closes and unmounts the HUD overlay.
    pub fn close(self) {
        self.handle.close();
    }
}

/// Helper building a fullscreen [`KeyboardPanelSpec`] backdrop element that places `card` at
/// `card_rect` via `El::absolute` and forwards outside/bar-strip clicks to `on_backdrop_click`.
#[must_use]
pub fn keyboard_panel_backdrop<S: 'static>(
    key: &str,
    card_rect: LogicalRect,
    card: El,
    on_backdrop_press: impl Fn(&mut S) + 'static,
) -> El {
    let backdrop = el()
        .key(format!("{key}-scrim"))
        .w_full()
        .h_full()
        .on_press(on_backdrop_press);

    let positioned_card = col()
        .key(format!("{key}-card-anchor"))
        .absolute(card_rect.x, card_rect.y)
        .w(card_rect.width)
        .child(card);

    el().key(key)
        .w_full()
        .h_full()
        .child(backdrop)
        .child(positioned_card)
}
