//! Strata-modeled thin expanding scrollbars for Rune scroll viewports.
//!
//! Renders a sleek 4px resting scrollbar that expands smoothly on pointer hover or thumb drag
//! to the user's configured `hover_width` (6–24px, default 8px), supports thumb dragging, track
//! jumping, and wheel forwarding, and respects active theme colors and corner roundness.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use rune::{Color, Cursor, Drag, El, Live, Phase, ScrollPos, Spring, Tx, col};
use strata_kit::look::Look as StrataLook;
use strata_kit::slots::scroll as tokens;

use crate::look::Look as StartMenuLook;

/// How long an overlay scrollbar stays visible after scroll activity before fading out.
pub const HOLD: Duration = Duration::from_secs(1);

/// Fade in/out spring matching Strata's `transition: opacity 180ms ease-out`.
const FADE: Spring = Spring::new(0.18, 0.0);

/// Trough tint and hover-width expansion spring matching Strata's `150ms` transition.
const TINT: Spring = Spring::new(0.15, 0.0);

/// Default resting scrollbar thickness in logical points.
const DEFAULT_THICKNESS: f32 = 4.0;
/// Default minimum thumb length in logical points.
const DEFAULT_MIN_LENGTH: f32 = 32.0;
/// Default base thumb/trough corner radius at 100% roundness.
const DEFAULT_BASE_RADIUS: f32 = 2.0;
/// Default resting trough opacity multiplier.
const DEFAULT_TROUGH_OPACITY: f32 = 0.25;
/// Default hovered/dragged trough opacity multiplier.
const DEFAULT_TROUGH_HOVER_OPACITY: f32 = 0.45;

#[inline]
const fn finite_non_neg(value: f32) -> f32 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        0.0
    }
}

/// Computes the thumb's `(start, length)` along a track of length `track`.
#[must_use]
pub fn thumb(offset: f32, max: f32, shown: f32, track: f32, min: f32) -> (f32, f32) {
    let track = finite_non_neg(track);
    if track <= 0.0 {
        return (0.0, 0.0);
    }
    let max = finite_non_neg(max);
    let shown = finite_non_neg(shown);
    let min = finite_non_neg(min);
    let denom = shown + max;
    let raw_len = if denom.is_finite() && denom > 0.0 {
        track * shown / denom.max(1.0)
    } else {
        0.0
    };
    let len = if raw_len.is_finite() {
        raw_len.max(min).min(track)
    } else {
        min.min(track)
    };
    let start = if max > 0.0 && offset.is_finite() {
        (track - len).max(0.0) * (offset / max).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (start, len)
}

/// Computes the scroll offset that places the thumb's start at `start` on the track, clamped to
/// `0.0..=max`.
#[must_use]
pub fn offset_at(start: f32, max: f32, shown: f32, track: f32, min: f32) -> f32 {
    let max = finite_non_neg(max);
    let track = finite_non_neg(track);
    if !start.is_finite() || max <= 0.0 || track <= 0.0 {
        return 0.0;
    }
    let (_, len) = thumb(0.0, max, shown, track, min);
    let travel = track - len;
    if !travel.is_finite() || travel <= 0.0 {
        return 0.0;
    }
    let offset = start / travel * max;
    if offset.is_finite() {
        offset.clamp(0.0, max)
    } else if offset.is_sign_positive() {
        max
    } else {
        0.0
    }
}

/// Visual tokens controlling a [`ScrollBar`]'s geometry, colors, and motion.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct ScrollBarLook {
    /// Along the viewport's bottom edge (horizontal); otherwise down its right edge (vertical).
    pub horizontal: bool,
    /// The trough's resting thickness in logical pixels.
    pub thickness: f32,
    /// Optional expanded trough thickness while hovered or dragged.
    pub hover_thickness: Option<f32>,
    /// The thumb's resting thickness, centered inside the trough.
    pub thumb_width: f32,
    /// Minimum thumb length along the scroll axis.
    pub min_length: f32,
    /// Gap between the thumb track and the trough's start/end edges.
    pub ends: f32,
    /// Gap between the scrollbar and the viewport edge it runs along (right or bottom).
    pub edge: f32,
    /// Gap between the trough start and the viewport's top (or left) edge.
    pub start: f32,
    /// Optional cross-axis margin band around the trough.
    pub margin: f32,
    /// Thumb fill color.
    pub thumb: Color,
    /// Trough fill color at rest.
    pub trough: Color,
    /// Trough fill color while hovered or dragged.
    pub trough_hover: Color,
    /// Optional opaque backdrop band behind the trough.
    pub base: Option<Color>,
    /// Optional inner ring around the trough.
    pub ring: Option<Color>,
    /// Width of [`Self::ring`] when set.
    pub ring_width: f32,
    /// Corner radius of the thumb (scaled by roundness; `0.0` when square).
    pub thumb_radius: f32,
    /// Corner radius of the trough (scaled by roundness; `0.0` when square).
    pub trough_radius: f32,
    /// Whether opacity, tint, and hover width animate via springs.
    pub animations: bool,
}

impl ScrollBarLook {
    /// Builds a [`ScrollBarLook`] from a `strata_kit::look::Look`, honoring `slots::scroll`
    /// tokens and scaling corner radii by `look.roundness` (`0.0` = square).
    #[must_use]
    pub fn from_strata_look(look: &StrataLook) -> Self {
        let w = tokens::bar_width(look);
        Self {
            horizontal: false,
            thickness: w,
            hover_thickness: tokens::hover_width(look),
            thumb_width: w,
            min_length: tokens::thumb_min_length(look),
            ends: 0.0,
            edge: 0.0,
            start: 0.0,
            margin: 0.0,
            thumb: tokens::thumb_color(look),
            trough: tokens::trough_at(look, tokens::trough_opacity(look)),
            trough_hover: tokens::trough_at(look, tokens::trough_hover_opacity(look)),
            base: None,
            ring: None,
            ring_width: tokens::strip_ring_width(look),
            thumb_radius: look.round(tokens::thumb_radius(look)),
            trough_radius: look.round(tokens::trough_radius(look)),
            animations: look.animations,
        }
    }

    /// Builds a [`ScrollBarLook`] from a `startmenu_style::Look`, matching Strata's 4px resting
    /// scrollbar expanding to `look.scrollbar_hover_width` with accent thumb and `std_border`
    /// trough at 0.25 rest / 0.45 hover.
    #[must_use]
    pub fn from_startmenu_look(look: &StartMenuLook) -> Self {
        let border = look.kit.c.std_border;
        let radius = look.round(DEFAULT_BASE_RADIUS);
        Self {
            horizontal: false,
            thickness: DEFAULT_THICKNESS,
            hover_thickness: look
                .scrollbar_hover_width
                .filter(|&w| w.is_finite() && w > 0.0),
            thumb_width: DEFAULT_THICKNESS,
            min_length: DEFAULT_MIN_LENGTH,
            ends: 0.0,
            edge: 0.0,
            start: 0.0,
            margin: 0.0,
            thumb: look.kit.c.bg_accent,
            trough: look.kit.alpha(border, border.a * DEFAULT_TROUGH_OPACITY),
            trough_hover: look
                .kit
                .alpha(border, border.a * DEFAULT_TROUGH_HOVER_OPACITY),
            base: None,
            ring: None,
            ring_width: 1.0,
            thumb_radius: radius,
            trough_radius: radius,
            animations: true,
        }
    }

    /// Applies edge and end insets (e.g. `edge = 2.0, ends = 4.0` inside rounded cards).
    #[must_use]
    pub const fn with_insets(mut self, edge: f32, ends: f32) -> Self {
        self.edge = edge;
        self.ends = ends;
        self
    }

    /// Orients the scrollbar horizontally along the viewport's bottom edge.
    #[must_use]
    pub const fn horizontal(mut self) -> Self {
        self.horizontal = true;
        self
    }

    /// Enables or disables spring transitions (useful for deterministic headless tests or
    /// reduced-motion desktops).
    #[must_use]
    pub const fn with_animations(mut self, animations: bool) -> Self {
        self.animations = animations;
        self
    }

    /// Axis index along which the bar runs (`0` = horizontal, `1` = vertical).
    const fn along(&self) -> usize {
        if self.horizontal { 0 } else { 1 }
    }

    /// Usable thumb track length (`trough - 2 * ends`).
    fn track(&self, trough: f32) -> f32 {
        trough - 2.0 * self.ends
    }

    /// Cross-axis band thickness (`thickness + 2 * margin`).
    #[must_use]
    pub fn band(&self) -> f32 {
        self.thickness + 2.0 * self.margin
    }

    /// Expanded trough thickness when hover expansion is active and wider than rest.
    pub(crate) fn expanded_thickness(&self) -> f32 {
        self.hover_thickness
            .filter(|&w| w.is_finite() && w > self.thickness)
            .unwrap_or(self.thickness)
    }

    /// Effective `(thickness, thumb_width)` for resting vs. hovered/dragged state.
    pub(crate) fn active_widths(&self, held: bool) -> (f32, f32) {
        if !held {
            return (self.thickness, self.thumb_width);
        }
        let thickness = self.expanded_thickness();
        if thickness <= self.thickness {
            return (self.thickness, self.thumb_width);
        }
        let inset = (self.thickness - self.thumb_width).max(0.0);
        let thumb_width = (thickness - inset).max(self.thumb_width);
        (thickness, thumb_width)
    }

    const fn turned(&self, [across, along, thick, long]: [f32; 4]) -> [f32; 4] {
        if self.horizontal {
            [along, across, long, thick]
        } else {
            [across, along, thick, long]
        }
    }
}

/// Controls when a [`ScrollBar`] is visible when its viewport overflows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScrollBarMode {
    /// Fades in during scroll or hover and fades back out after [`HOLD`].
    #[default]
    Overlay,
    /// Shown whenever content overflows, hidden when content fits.
    Always,
}

struct BarRects {
    band: [f32; 4],
    backdrop: [f32; 4],
    trough: [f32; 4],
    thumb: [f32; 4],
}

struct Inner {
    look: Cell<Option<ScrollBarLook>>,
    mode: Cell<ScrollBarMode>,
    pos: Cell<ScrollPos>,
    outer: Cell<Option<ScrollPos>>,
    target: RefCell<String>,
    over: Cell<bool>,
    dragging: Cell<bool>,
    grab: Cell<f32>,
    band: Live<[f32; 4]>,
    backdrop: Live<[f32; 4]>,
    trough: Live<[f32; 4]>,
    thumb: Live<[f32; 4]>,
    fill: Live<Color>,
    opacity: Live<f32>,
}

/// Stateful handle driving a thin, hover-expanding Rune scrollbar overlay.
#[derive(Clone)]
pub struct ScrollBar(Rc<Inner>);

impl Default for ScrollBar {
    fn default() -> Self {
        Self::new()
    }
}

impl ScrollBar {
    /// Creates an overlay scrollbar (`ScrollBarMode::Overlay`) that hides until scrolled.
    #[must_use]
    pub fn new() -> Self {
        Self(Rc::new(Inner {
            look: Cell::new(None),
            mode: Cell::new(ScrollBarMode::Overlay),
            pos: Cell::new(ScrollPos::default()),
            outer: Cell::new(None),
            target: RefCell::new(String::new()),
            over: Cell::new(false),
            dragging: Cell::new(false),
            grab: Cell::new(0.0),
            band: Live::new([0.0; 4]),
            backdrop: Live::new([0.0; 4]),
            trough: Live::new([0.0; 4]),
            thumb: Live::new([0.0; 4]),
            fill: Live::new(Color::TRANSPARENT),
            opacity: Live::new(0.0),
        }))
    }

    /// Creates a scrollbar in [`ScrollBarMode::Always`] (shown whenever content overflows).
    #[must_use]
    pub fn always() -> Self {
        let bar = Self::new();
        bar.set_mode(ScrollBarMode::Always);
        bar
    }

    /// Sets when the scrollbar shows.
    pub fn set_mode(&self, mode: ScrollBarMode) {
        self.0.mode.set(mode);
        self.0.settle();
    }

    /// Returns the active [`ScrollBarMode`].
    #[must_use]
    pub fn mode(&self) -> ScrollBarMode {
        self.0.mode.get()
    }

    /// Updates scrollbar geometry from a viewport's [`ScrollPos`] callback.
    pub fn follow(&self, p: ScrollPos) {
        self.0.follow(p);
    }

    /// Tracks `p` without pulsing an overlay bar visible (for programmatic scrolls).
    pub fn follow_quiet(&self, p: ScrollPos) {
        self.0.follow_quiet(p);
    }

    /// Constrains cross-axis bar placement to an outer scroll viewport's visible slice.
    pub fn follow_across(&self, p: ScrollPos) {
        self.0.outer.set(Some(p));
        self.0.layout();
    }

    /// Resets hover and drag state (e.g. when a panel hides or resets).
    pub fn release(&self) {
        self.0.release();
    }

    /// Returns a handler suitable for `El::on_scroll_offset` that calls [`Self::follow`].
    pub fn watch(&self) -> impl Fn(ScrollPos) + 'static {
        let bar = self.clone();
        move |p| bar.follow(p)
    }

    /// Returns `true` when the viewport overflows and the scrollbar can display.
    #[must_use]
    pub fn overflows(&self) -> bool {
        self.0.shows()
    }

    /// Returns `true` while the user is actively dragging this scrollbar's thumb.
    #[must_use]
    pub fn is_dragging(&self) -> bool {
        self.0.dragging.get()
    }

    /// Returns the latest observed [`ScrollPos`].
    #[must_use]
    pub fn pos(&self) -> ScrollPos {
        self.0.pos.get()
    }

    /// Wraps `listing` so pointer movement over the scroll area reveals an overlay scrollbar.
    #[must_use]
    pub fn area(&self, listing: El) -> El {
        let bar = self.clone();
        col()
            .w_full()
            .h_full()
            .min_h(0.0)
            .min_w(0.0)
            .on_pointer_move_any(move |_, tx| {
                tx.live_only();
                bar.0.reveal();
            })
            .child(listing)
    }

    /// Builds the interactive scrollbar [`El`] bound to scroll viewport `target`.
    #[must_use]
    pub fn build<S: 'static>(&self, key: &str, target: &str, look: ScrollBarLook) -> El {
        let inner = &self.0;
        *inner.target.borrow_mut() = target.to_owned();
        inner.restyle(look);
        let fade = if look.animations { FADE } else { Spring::NONE };
        let tint = if look.animations { TINT } else { Spring::NONE };
        let bind_rect = |live: &Live<[f32; 4]>| {
            if look.animations && look.hover_thickness.is_some() {
                live.smooth(tint)
            } else {
                live.into()
            }
        };
        let thumb = col()
            .key("thumb")
            .absolute(0.0, 0.0)
            .live_rect(bind_rect(&inner.thumb))
            .radius(look.thumb_radius)
            .fill(look.thumb);
        let mut trough = col()
            .key("trough")
            .absolute(0.0, 0.0)
            .live_rect(bind_rect(&inner.trough))
            .radius(look.trough_radius)
            .live_fill(inner.fill.smooth(tint))
            .child(thumb);
        if let Some(ring) = look.ring {
            trough = trough.outline(look.ring_width, -look.ring_width, ring);
        }
        let mut band = col()
            .key(key.to_owned())
            .absolute(0.0, 0.0)
            .live_rect(&inner.band)
            .live_opacity(inner.opacity.smooth(fade).rest(fade))
            .cursor(Cursor::Default)
            .a11y_hidden()
            .keeps_text_selection()
            .on_middle_press(|_: &mut S, tx: &mut Tx| tx.live_only())
            .on_secondary_press(|_: &mut S, _, tx: &mut Tx| tx.live_only());
        if let Some(base) = look.base {
            band = band.child(
                col()
                    .key("backdrop")
                    .absolute(0.0, 0.0)
                    .live_rect(bind_rect(&inner.backdrop))
                    .fill(base),
            );
        }
        let (hover, drag) = (self.clone(), self.clone());
        band.on_hover_change_any(move |inside, tx| {
            tx.live_only();
            hover.0.hover(inside);
        })
        .on_drag_any(move |d, tx| {
            tx.live_only();
            drag.0.drag(d, tx);
        })
        .child(trough)
    }
}

impl std::fmt::Debug for ScrollBar {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScrollBar")
            .field("mode", &self.0.mode.get())
            .field("offset", &self.0.pos.get().offset)
            .finish()
    }
}

/// Pins a scrollbar [`El`] at `(x, y)` in a zero-sized anchor so it overlays without affecting
/// sibling flex layout.
#[must_use]
pub fn anchor(x: f32, y: f32, bar: El) -> El {
    col()
        .pin(Some(x), Some(y), None, None)
        .w(0.0)
        .h(0.0)
        .child(bar)
}

/// Wraps a full-size `viewport` together with one or more overlay scrollbar elements.
#[must_use]
pub fn overlay(viewport: El, bars: impl IntoIterator<Item = El>) -> El {
    let mut out = col()
        .w_full()
        .h_full()
        .min_h(0.0)
        .min_w(0.0)
        .clip_soft(0.0)
        .child(viewport);
    for bar in bars {
        out = out.child(anchor(0.0, 0.0, bar));
    }
    out
}

/// Wraps a scrollable `viewport` with a paired [`ScrollBar`] that forwards wheel events to
/// `scroll_key`, matching Strata's `bounded_scroll_with_bar`.
#[must_use]
pub fn bounded_scroll_with_bar<S: 'static>(
    viewport: El,
    bar: &ScrollBar,
    bar_key: &str,
    scroll_key: &str,
    bar_look: ScrollBarLook,
) -> El {
    let bar_el = bar
        .build::<S>(bar_key, scroll_key, bar_look)
        .wheel_scrolls(scroll_key.to_owned());
    col()
        .w_full()
        .shrink()
        .min_h(0.0)
        .child(viewport)
        .child(anchor(0.0, 0.0, bar_el))
}

impl Inner {
    fn look(&self) -> Option<ScrollBarLook> {
        self.look.get()
    }

    fn track(&self) -> (f32, f32, bool) {
        let Some(look) = self.look() else {
            return (0.0, 0.0, false);
        };
        let p = self.pos.get();
        let a = look.along();
        let vp = finite_non_neg(p.viewport[a]);
        let max = finite_non_neg(p.max[a]);
        let start = finite_non_neg(look.start);
        let min_len = finite_non_neg(look.min_length);
        let trough = (vp - start).max(0.0);
        let track = finite_non_neg(look.track(trough));
        (trough, track, max > 0.5 && track > 0.0 && track >= min_len)
    }

    fn shows(&self) -> bool {
        self.track().2
    }

    fn held(&self) -> bool {
        self.over.get() || self.dragging.get()
    }

    fn rects(&self, look: ScrollBarLook) -> BarRects {
        let p = self.pos.get();
        let a = look.along();
        let (trough, track, shows) = self.track();
        let (trough, track) = if shows { (trough, track) } else { (0.0, 0.0) };
        let hit_thickness = finite_non_neg(look.expanded_thickness());
        let margin = finite_non_neg(look.margin);
        let hit_band = hit_thickness + 2.0 * margin;
        let (vis_thickness, vis_thumb_width) = look.active_widths(self.held());
        let vis_thickness = finite_non_neg(vis_thickness);
        let vis_thumb_width = finite_non_neg(vis_thumb_width);
        let vis_band = vis_thickness + 2.0 * margin;
        let edge = finite_non_neg(look.edge);
        let start_gap = finite_non_neg(look.start);
        let ends = finite_non_neg(look.ends);
        let across = (self.width_across(a, p) - edge - hit_band).max(0.0);
        let vis_offset = (hit_band - vis_band).max(0.0);
        let (start, len) = if shows {
            thumb(p.offset[a], p.max[a], p.viewport[a], track, look.min_length)
        } else {
            (0.0, 0.0)
        };
        let inset = ((vis_thickness - vis_thumb_width) / 2.0).max(0.0);
        BarRects {
            band: look.turned([across, start_gap, hit_band, trough]),
            backdrop: look.turned([vis_offset, 0.0, vis_band, trough]),
            trough: look.turned([vis_offset + margin, 0.0, vis_thickness, trough]),
            thumb: look.turned([
                inset,
                if shows { ends + start } else { 0.0 },
                vis_thumb_width,
                len,
            ]),
        }
    }

    fn layout(&self) {
        let Some(look) = self.look() else {
            return;
        };
        let rects = self.rects(look);
        self.band.snap(rects.band);
        self.backdrop.snap(rects.backdrop);
        self.trough.snap(rects.trough);
        self.thumb.snap(rects.thumb);
    }

    fn layout_resize(&self) {
        let Some(look) = self.look() else {
            return;
        };
        if look.hover_thickness.is_none() {
            return;
        }
        let rects = self.rects(look);
        self.band.snap(rects.band);
        if look.animations {
            self.backdrop.set(rects.backdrop);
            self.trough.set(rects.trough);
            self.thumb.set(rects.thumb);
        } else {
            self.backdrop.snap(rects.backdrop);
            self.trough.snap(rects.trough);
            self.thumb.snap(rects.thumb);
        }
    }

    fn width_across(&self, a: usize, p: ScrollPos) -> f32 {
        let own = finite_non_neg(p.viewport[1 - a]);
        match self.outer.get() {
            Some(o) => {
                let outer_end = finite_non_neg(o.offset[1 - a]) + finite_non_neg(o.drawn[1 - a]);
                if outer_end.is_finite() {
                    outer_end.min(own)
                } else {
                    own
                }
            }
            None => own,
        }
    }

    fn restyle(&self, look: ScrollBarLook) {
        if self.look.replace(Some(look)) != Some(look) {
            self.fill.snap(if self.held() {
                look.trough_hover
            } else {
                look.trough
            });
            self.layout();
            self.settle();
        }
    }

    fn settle(&self) {
        if !self.shows() {
            self.opacity.snap(0.0);
        } else if self.mode.get() == ScrollBarMode::Always || self.held() {
            self.opacity.snap(1.0);
        }
    }

    fn follow(&self, mut p: ScrollPos) {
        p.viewport = p.drawn;
        let prev = self.pos.replace(p);
        self.layout();
        let a = self.look().map_or(1, |l| l.along());
        if !self.shows() || self.mode.get() == ScrollBarMode::Always {
            self.settle();
        } else if (prev.offset[a] - p.offset[a]).abs() >= 0.5 {
            self.reveal();
        }
    }

    fn follow_quiet(&self, mut p: ScrollPos) {
        p.viewport = p.drawn;
        self.pos.set(p);
        self.layout();
        self.settle();
    }

    fn reveal(&self) {
        if !self.shows() || self.mode.get() == ScrollBarMode::Always {
            return;
        }
        if self.held() {
            self.opacity.set(1.0);
        } else {
            self.opacity.pulse(1.0, 0.0, HOLD);
        }
    }

    fn finish_hold_change(&self, was_held: bool) {
        self.tint();
        if self.held() != was_held {
            self.layout_resize();
        }
        self.reveal();
    }

    fn hover(&self, inside: bool) {
        let was_held = self.held();
        self.over.set(inside);
        self.finish_hold_change(was_held);
    }

    fn release(&self) {
        self.over.set(false);
        self.dragging.set(false);
        if let Some(look) = self.look() {
            self.fill.snap(look.trough);
        }
        self.layout();
        if self.mode.get() == ScrollBarMode::Overlay {
            self.opacity.snap(0.0);
        }
        self.settle();
    }

    fn tint(&self) {
        let Some(look) = self.look() else {
            return;
        };
        self.fill.set(if self.held() {
            look.trough_hover
        } else {
            look.trough
        });
    }

    fn drag(&self, d: &mut Drag, tx: &mut Tx) {
        let Some(look) = self.look() else {
            return;
        };
        let p = self.pos.get();
        let a = look.along();
        let (_, track, shows) = self.track();
        if d.phase == Phase::Up {
            let was_held = self.held();
            let was_dragging = self.dragging.replace(false);
            self.finish_hold_change(was_held);
            if was_dragging {
                tx.wake_after(Duration::ZERO);
            }
            return;
        }
        if !shows {
            return;
        }
        let along = if look.horizontal { d.x } else { d.y } - look.ends;
        let (start, len) = thumb(p.offset[a], p.max[a], p.viewport[a], track, look.min_length);
        if d.phase == Phase::Down {
            let was_held = self.held();
            self.dragging.set(true);
            self.finish_hold_change(was_held);
            let on_thumb = (start..=start + len).contains(&along);
            self.grab
                .set(if on_thumb { along - start } else { len / 2.0 });
            if on_thumb {
                return;
            }
        }
        let to = offset_at(
            along - self.grab.get(),
            p.max[a],
            p.viewport[a],
            track,
            look.min_length,
        );
        let at_end = to == 0.0 || to == p.max[a];
        if to == p.offset[a] || (!at_end && (to - p.offset[a]).abs() < 0.5) {
            return;
        }
        let target = self.target.borrow().clone();
        if look.horizontal {
            tx.scroll_to_instant(target, to, p.offset[1]);
        } else {
            tx.scroll_to_instant(target, p.offset[0], to);
        }
    }
}

#[cfg(test)]
mod tests {
    use rune::ScrollPos;
    use strata_kit::look::Look as StrataLook;

    use super::{
        ScrollBar, ScrollBarLook, ScrollBarMode, bounded_scroll_with_bar, offset_at, overlay, thumb,
    };
    use crate::look::Look as StartMenuLook;
    use crate::settings::{CornerRoundness, LauncherSettings, ScrollbarHoverWidth};

    fn pos(w: f32, offset: f32, max: f32, h: f32) -> ScrollPos {
        let mut p = ScrollPos::default();
        p.offset = [0.0, offset];
        p.max = [0.0, max];
        p.viewport = [w, h];
        p.drawn = p.viewport;
        p
    }

    #[test]
    fn thumb_mapping_reaches_ends_roundtrips_and_clamps() {
        let (top, len) = thumb(0.0, 1000.0, 500.0, 500.0, 32.0);
        assert_eq!(top, 0.0);
        assert_eq!(thumb(1000.0, 1000.0, 500.0, 500.0, 32.0).0 + len, 500.0);

        for offset in [0.0, 250.0, 9_999.0, 50_000.0] {
            let (t, _) = thumb(offset, 50_000.0, 600.0, 600.0, 32.0);
            let back = offset_at(t, 50_000.0, 600.0, 600.0, 32.0);
            assert!((back - offset).abs() < 0.5, "{offset} -> {t} -> {back}");
        }
        assert_eq!(offset_at(-50.0, 1000.0, 600.0, 600.0, 32.0), 0.0);
        assert_eq!(offset_at(5_000.0, 1000.0, 600.0, 600.0, 32.0), 1000.0);
    }

    #[test]
    fn scrollbar_look_respects_roundness_and_hover_width_for_both_look_types() {
        let square_settings = LauncherSettings {
            corner_roundness: CornerRoundness::SQUARE,
            scrollbar_expand_on_hover: true,
            scrollbar_hover_width: ScrollbarHoverWidth::new(14),
            ..LauncherSettings::default()
        };
        let sm_square = StartMenuLook::resolve(&square_settings, None, true);
        let bar_square = ScrollBarLook::from_startmenu_look(&sm_square);
        assert_eq!(bar_square.thickness, 4.0);
        assert_eq!(bar_square.hover_thickness, Some(14.0));
        assert_eq!(bar_square.thumb_radius, 0.0);
        assert_eq!(bar_square.trough_radius, 0.0);
        assert_eq!(bar_square.thumb, sm_square.kit.c.bg_accent);

        let rounded_settings = LauncherSettings {
            corner_roundness: CornerRoundness::new(100),
            scrollbar_expand_on_hover: false,
            scrollbar_hover_width: ScrollbarHoverWidth::new(18),
            ..LauncherSettings::default()
        };
        let sm_rounded = StartMenuLook::resolve(&rounded_settings, None, true);
        let bar_rounded = ScrollBarLook::from_startmenu_look(&sm_rounded);
        assert_eq!(bar_rounded.hover_thickness, None);
        assert!((bar_rounded.thumb_radius - 2.0).abs() < 0.01);
        assert!((bar_rounded.trough_radius - 2.0).abs() < 0.01);

        let mut strata = StrataLook::fallback(false);
        strata.roundness = 0.0;
        strata.slots.scroll.hover_width = Some(12.0);
        let from_strata_sq = ScrollBarLook::from_strata_look(&strata);
        assert_eq!(from_strata_sq.thickness, 4.0);
        assert_eq!(from_strata_sq.hover_thickness, Some(12.0));
        assert_eq!(from_strata_sq.thumb_radius, 0.0);
        assert_eq!(from_strata_sq.trough_radius, 0.0);

        strata.roundness = 1.0;
        let from_strata_rd = ScrollBarLook::from_strata_look(&strata);
        assert!((from_strata_rd.thumb_radius - 2.0).abs() < 0.01);
    }

    #[test]
    fn bar_visibility_modes_and_non_overflowing_guards() {
        let unbuilt = ScrollBar::always();
        unbuilt.follow(pos(800.0, 0.0, 5000.0, 600.0));
        assert!(!unbuilt.overflows());
        assert_eq!(unbuilt.0.opacity.get(), 0.0);

        let mut look = StrataLook::fallback(false);
        look.slots.scroll.hover_width = Some(16.0);
        let bar = ScrollBar::always();
        let _ = bar.build::<()>("vbar", "viewport", ScrollBarLook::from_strata_look(&look));
        bar.follow(pos(300.0, 0.0, 0.0, 200.0));
        assert!(!bar.overflows());
        assert_eq!(bar.0.opacity.get(), 0.0);
        assert_eq!(bar.0.band.get()[3], 0.0);
        assert_eq!(bar.0.trough.get()[3], 0.0);

        bar.follow(pos(300.0, 0.0, 1200.0, 200.0));
        assert!(bar.overflows());
        assert_eq!(bar.0.opacity.get(), 1.0);

        let overlay_bar = ScrollBar::new();
        assert_eq!(overlay_bar.mode(), ScrollBarMode::Overlay);
        let _ = overlay_bar.build::<()>("obar", "viewport", ScrollBarLook::from_strata_look(&look));
        overlay_bar.follow(pos(300.0, 0.0, 1200.0, 200.0));
        assert_eq!(overlay_bar.0.opacity.get(), 0.0);
    }

    #[test]
    fn runtime_hover_and_drag_expand_width_from_rest_and_scroll_viewport() {
        struct Host {
            bar: ScrollBar,
            look: StartMenuLook,
        }
        let spans = |bar: &ScrollBar| {
            let (b, t) = (bar.0.band.get(), bar.0.trough.get());
            ((b[0], b[2]), (b[0] + t[0], t[2], bar.0.thumb.get()[2]))
        };

        let settings = LauncherSettings {
            scrollbar_expand_on_hover: true,
            scrollbar_hover_width: ScrollbarHoverWidth::new(16),
            ..LauncherSettings::default()
        };
        let look = StartMenuLook::resolve(&settings, None, true);
        let bar = ScrollBar::always();
        let mut rt = rune::Runtime::new(
            Host { bar, look },
            |h: &Host, _| {
                let vp = rune::col()
                    .key("vp")
                    .w_full()
                    .h_full()
                    .scroll(rune::ScrollSpec {
                        stick_bottom: false,
                    })
                    .on_scroll_offset(h.bar.watch())
                    .child(rune::col().w_full().h(2000.0));
                let bar_look = ScrollBarLook::from_startmenu_look(&h.look).with_animations(false);
                let b = h.bar.build::<Host>("bar", "vp", bar_look);
                rune::col()
                    .w_full()
                    .h_full()
                    .hit()
                    .cursor(rune::Cursor::Grab)
                    .child(overlay(vp, [b]))
            },
            (300.0, 200.0),
            rune::Env::default(),
        );
        for _ in 0..4 {
            rt.frame(0.016);
        }
        // Rest: 4px visible aligned to right edge (296..300), 16px hit band (284..300).
        assert_eq!(spans(&rt.state.bar), ((284.0, 16.0), (296.0, 4.0, 4.0)));

        // Hover over bar expands trough and thumb to 16px.
        rt.pointer_move(286.0, 20.0);
        rt.frame(0.016);
        assert_eq!(spans(&rt.state.bar), ((284.0, 16.0), (284.0, 16.0, 16.0)));
        assert_eq!(rt.cursor(), rune::Cursor::Default);

        // Dragging down keeps 16px width even when pointer leaves band, and scrolls viewport.
        rt.pointer_down(286.0, 20.0);
        rt.frame(0.016);
        rt.pointer_move(100.0, 120.0);
        rt.frame(0.016);
        assert!(rt.state.bar.is_dragging());
        assert_eq!(spans(&rt.state.bar), ((284.0, 16.0), (284.0, 16.0, 16.0)));
        assert!(rt.state.bar.pos().offset[1] > 100.0);

        // Releasing outside collapses back to 4px rest thickness.
        rt.pointer_up(100.0, 120.0);
        rt.frame(0.016);
        assert!(!rt.state.bar.is_dragging());
        assert_eq!(spans(&rt.state.bar), ((284.0, 16.0), (296.0, 4.0, 4.0)));
    }

    #[test]
    fn bounded_scroll_with_bar_renders_cleanly_in_runtime() {
        struct Host {
            bar: ScrollBar,
            look: StartMenuLook,
        }
        let look = StartMenuLook::resolve(&LauncherSettings::default(), None, true);
        let bar = ScrollBar::always();
        let mut rt = rune::Runtime::new(
            Host { bar, look },
            |h: &Host, _| {
                let vp = rune::col()
                    .key("bounded-vp")
                    .w_full()
                    .max_h(120.0)
                    .shrink()
                    .min_h(0.0)
                    .scroll(rune::ScrollSpec {
                        stick_bottom: false,
                    })
                    .on_scroll_offset(h.bar.watch())
                    .child(rune::col().w_full().h(600.0));
                let bar_look = ScrollBarLook::from_startmenu_look(&h.look)
                    .with_insets(2.0, 4.0)
                    .with_animations(false);
                bounded_scroll_with_bar::<Host>(vp, &h.bar, "bounded-bar", "bounded-vp", bar_look)
            },
            (300.0, 200.0),
            rune::Env::default(),
        );
        for _ in 0..4 {
            rt.frame(0.016);
        }
        assert!(rt.state.bar.overflows());
        // Default hover_width = 8px, edge = 2px -> band ends at 298, starts at 290.
        assert_eq!(rt.state.bar.0.band.get()[0], 290.0);
        assert_eq!(rt.state.bar.0.band.get()[2], 8.0);
        assert_eq!(rt.state.bar.0.trough.get()[2], 4.0);
    }

    #[test]
    fn geometry_and_rects_guard_zero_and_non_finite_inputs() {
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -10.0, 0.0] {
            let (s1, l1) = thumb(bad, 1000.0, 500.0, 500.0, 32.0);
            assert!(s1.is_finite() && l1.is_finite() && s1 >= 0.0 && l1 >= 0.0);
            let (s2, l2) = thumb(100.0, bad, 500.0, 500.0, 32.0);
            assert!(s2.is_finite() && l2.is_finite() && s2 >= 0.0 && l2 >= 0.0);
            let (s3, l3) = thumb(100.0, 1000.0, bad, 500.0, 32.0);
            assert!(s3.is_finite() && l3.is_finite() && s3 >= 0.0 && l3 >= 0.0);
            let (s4, l4) = thumb(100.0, 1000.0, 500.0, bad, 32.0);
            assert_eq!((s4, l4), (0.0, 0.0));
            let (s5, l5) = thumb(100.0, 1000.0, 500.0, 500.0, bad);
            assert!(s5.is_finite() && l5.is_finite() && s5 >= 0.0 && l5 >= 0.0);

            assert!(offset_at(bad, 1000.0, 500.0, 500.0, 32.0).is_finite());
            assert_eq!(offset_at(100.0, bad, 500.0, 500.0, 32.0), 0.0);
            assert!(offset_at(100.0, 1000.0, bad, 500.0, 32.0).is_finite());
            assert_eq!(offset_at(100.0, 1000.0, 500.0, bad, 32.0), 0.0);
        }

        let mut look = StrataLook::fallback(false);
        look.slots.scroll.hover_width = Some(12.0);
        let bar = ScrollBar::always();
        let _ = bar.build::<()>(
            "guard-bar",
            "vp",
            ScrollBarLook::from_strata_look(&look).with_insets(2.0, 4.0),
        );

        let assert_all_finite_hidden = |bar: &ScrollBar| {
            assert!(!bar.overflows());
            assert_eq!(bar.0.opacity.get(), 0.0);
            for rect in [
                bar.0.band.get(),
                bar.0.backdrop.get(),
                bar.0.trough.get(),
                bar.0.thumb.get(),
            ] {
                assert!(
                    rect.iter().all(|v| v.is_finite()),
                    "non-finite rect: {rect:?}"
                );
            }
            assert_eq!(bar.0.band.get()[3], 0.0);
            assert_eq!(bar.0.trough.get()[3], 0.0);
            assert_eq!(bar.0.thumb.get()[1], 0.0);
            assert_eq!(bar.0.thumb.get()[3], 0.0);
        };

        // 0x0 viewport
        bar.follow(pos(0.0, 0.0, 500.0, 0.0));
        assert_all_finite_hidden(&bar);

        // Non-finite viewport, max, offset, and outer scroll pos
        let mut nan_pos = ScrollPos::default();
        nan_pos.offset = [f32::NAN, f32::INFINITY];
        nan_pos.max = [f32::NEG_INFINITY, f32::NAN];
        nan_pos.viewport = [f32::NAN, f32::INFINITY];
        nan_pos.drawn = nan_pos.viewport;
        bar.follow_across(nan_pos);
        bar.follow(nan_pos);
        assert_all_finite_hidden(&bar);
    }
}
