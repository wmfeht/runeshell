//! 5-zone bar layout composer, Omarchy-scaled [`BarMetrics`], optical icon/glyph rendering, and
//! background mode styling (`WI-03`).

use rune::{Color, Cursor, El, Family, Icon, TextStyle, col, el, icon, row, spacer, text};
use runeshell_core::BarEdge;
use runeshell_services::SurfaceEffects;
use strata_kit::icons::{IconName, lucide};
use strata_kit::look::Look;

/// Default fallback Nerd Font family name for bar icon glyphs.
pub const NERD_FONT_FAMILY: &str = runeshell_core::DEFAULT_NERD_FONT_FAMILY;
/// Omarchy custom icon font family name (e.g. `\u{e900}` logo glyph).
pub const OMARCHY_ICON_FONT_FAMILY: &str = runeshell_core::OMARCHY_ICON_FONT_FAMILY;

/// Returns the active registered system Nerd Font family name (dynamically discovered and
/// registered into Rune via [`runeshell_core::shell_fonts`]).
#[must_use]
pub fn nerd_font_family() -> &'static str {
    runeshell_core::active_nerd_font_family()
}

/// Omarchy-scaled bar geometry metrics derived from `[font] base-size` (`font_scale = base_size / 12.0`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BarMetrics {
    pub base_size: f32,
    pub font_scale: f32,
    /// Bar height when docked horizontally (`Top` / `Bottom`): `30.0 * font_scale`.
    pub size_horizontal: f32,
    /// Bar width when docked vertically (`Left` / `Right`): `32.0 * font_scale`.
    pub size_vertical: f32,
    /// Standard interactive icon button width: `30.0 * font_scale`.
    pub icon_slot: f32,
    /// Compact status indicator slot width: `24.0 * font_scale`.
    pub status_slot: f32,
    /// Square optical ink box inside each icon slot: `18.0 * font_scale`.
    pub icon_canvas: f32,
    /// Vector SVG icon point size: `14.0 * font_scale`.
    pub icon_size: f32,
    /// Font-based glyph (Nerd Font / `omarchy`) point size: `14.5 * font_scale`.
    pub icon_font: f32,
    /// Outer margin at start/end edges of the bar: `8.0 * font_scale`.
    pub edge_margin: f32,
    /// Bar inner-edge border thickness (default `1.0`).
    pub border_width: f32,
    /// Corner radius applied to the bar chrome (default `0.0`, synced to Hyprland rounding).
    pub corner_radius: f32,
    /// Inner-edge accent indicator thickness for the active popup owner (default `2.0`).
    pub active_indicator_thickness: f32,
}

impl Default for BarMetrics {
    fn default() -> Self {
        Self::from_base_size(12.0)
    }
}

impl BarMetrics {
    /// Computes all Omarchy bar metrics scaled from `base_size` (`font_scale = base_size / 12.0`).
    #[must_use]
    pub fn from_base_size(base_size: f32) -> Self {
        let base = if base_size.is_finite() && base_size > 0.0 {
            base_size
        } else {
            12.0
        };
        let scale = base / 12.0;
        Self {
            base_size: base,
            font_scale: scale,
            size_horizontal: 30.0 * scale,
            size_vertical: 32.0 * scale,
            icon_slot: 30.0 * scale,
            status_slot: 24.0 * scale,
            icon_canvas: 18.0 * scale,
            icon_size: 14.0 * scale,
            icon_font: 14.5 * scale,
            edge_margin: 8.0 * scale,
            border_width: 1.0,
            corner_radius: 0.0,
            active_indicator_thickness: 2.0,
        }
    }

    /// Overrides the bar border width.
    #[must_use]
    pub const fn with_border_width(mut self, width: f32) -> Self {
        self.border_width = width;
        self
    }

    /// Overrides the bar corner radius.
    #[must_use]
    pub const fn with_corner_radius(mut self, radius: f32) -> Self {
        self.corner_radius = radius;
        self
    }

    /// Returns the bar thickness (height for horizontal edges, width for vertical edges).
    #[must_use]
    pub const fn bar_thickness(&self, edge: BarEdge) -> f32 {
        if edge.is_horizontal() {
            self.size_horizontal
        } else {
            self.size_vertical
        }
    }
}

/// Bar background material mode (`bar.background` in Omarchy `shell.json`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BarBackgroundMode {
    #[default]
    Opaque,
    Glassy,
    Transparent,
}

impl BarBackgroundMode {
    /// Parses `"opaque"`, `"glassy"`, `"none"`, or `"transparent"`.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "opaque" => Some(Self::Opaque),
            "glassy" => Some(Self::Glassy),
            "none" | "transparent" => Some(Self::Transparent),
            _ => None,
        }
    }

    /// Cycles `Opaque -> Glassy -> Transparent -> Opaque` (empty-bar double-click gesture).
    #[must_use]
    pub const fn cycle(self) -> Self {
        match self {
            Self::Opaque => Self::Glassy,
            Self::Glassy => Self::Transparent,
            Self::Transparent => Self::Opaque,
        }
    }
}

/// Resolved bar chrome colors derived from a Strata [`Look`] and [`BarBackgroundMode`].
#[derive(Clone, Copy, Debug)]
pub struct BarChromePalette {
    pub bg: Color,
    pub border: Color,
    pub fg: Color,
    pub fg_muted: Color,
    pub accent: Color,
    pub hover_subtle: Color,
    pub hover_fill: Color,
    pub press_fill: Color,
    pub press_strong: Color,
}

impl BarChromePalette {
    /// Computes bar surface and interactive state colors (blending `Glassy`/`Transparent` to
    /// `Opaque` whenever the Quake console `special:qconsole` is active).
    #[must_use]
    pub fn from_look(look: &Look, mode: BarBackgroundMode, quake_console_active: bool) -> Self {
        let kit = &look.kit;
        let effective_mode = if quake_console_active {
            BarBackgroundMode::Opaque
        } else {
            mode
        };

        let (bg, border) = match effective_mode {
            BarBackgroundMode::Opaque => {
                (look.transparency.opaque(kit.c.bg_base), kit.c.border_muted)
            }
            BarBackgroundMode::Glassy => (
                kit.alpha(kit.c.bg_base, 0.72),
                kit.alpha(kit.c.border_base, 0.65),
            ),
            BarBackgroundMode::Transparent => (
                kit.alpha(kit.c.bg_base, 0.0),
                kit.alpha(kit.c.border_muted, 0.0),
            ),
        };

        Self {
            bg,
            border,
            fg: kit.c.text_strong,
            fg_muted: kit.c.text_muted,
            accent: kit.c.bg_accent,
            hover_subtle: kit.alpha(kit.c.text_strong, 0.04),
            hover_fill: kit.alpha(kit.c.text_strong, 0.08),
            press_fill: kit.alpha(kit.c.text_strong, 0.18),
            press_strong: kit.alpha(kit.c.text_strong, 0.22),
        }
    }
}

// ============================================================================
// Pure 5-Zone Layout Geometry Math & Rune El Composer
// ============================================================================

/// 1D span `[start, start + length)` along the bar's main axis.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ZoneSpan {
    pub start: f32,
    pub length: f32,
}

impl ZoneSpan {
    /// Returns the exclusive end coordinate (`start + length`).
    #[must_use]
    pub fn end(self) -> f32 {
        self.start + self.length
    }
}

/// Measured main-axis lengths of the five bar zones.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FiveZoneSizes {
    pub left: f32,
    pub center_begin: f32,
    pub center: f32,
    pub center_end: f32,
    pub right: f32,
}

/// Resolved main-axis positions for all five bar zones.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FiveZoneGeometry {
    pub left: ZoneSpan,
    pub center_begin: ZoneSpan,
    pub center: ZoneSpan,
    pub center_end: ZoneSpan,
    pub right: ZoneSpan,
}

/// Computes exact Omarchy 5-zone main-axis coordinates:
/// - `left` flush-left at `edge_margin`
/// - `right` flush-right at `bar_span - edge_margin - right`
/// - When `center_beside_right == false`:
///   - `center` dead-centered at `round((bar_span - center) / 2)`
///   - `center_begin` flush-left of `center`
///   - `center_end` flush-right of `center`
/// - When `center_beside_right == true` (notched top-bar monitor):
///   - `[center_begin][center][center_end]` sits flush to the left of `right` separated by
///     `cluster_gap`, completely clearing the top-center hardware notch.
#[must_use]
pub fn compute_five_zone_geometry(
    bar_span: f32,
    edge_margin: f32,
    cluster_gap: f32,
    center_beside_right: bool,
    sizes: FiveZoneSizes,
) -> FiveZoneGeometry {
    let span = bar_span.max(0.0);
    let margin = edge_margin.max(0.0);
    let gap = cluster_gap.max(0.0);

    let left = ZoneSpan {
        start: margin,
        length: sizes.left.max(0.0),
    };
    let right_len = sizes.right.max(0.0);
    let right = ZoneSpan {
        start: (span - margin - right_len).max(margin),
        length: right_len,
    };

    let cb_len = sizes.center_begin.max(0.0);
    let c_len = sizes.center.max(0.0);
    let ce_len = sizes.center_end.max(0.0);

    let (center_begin, center, center_end) = if center_beside_right {
        let ce_start = right.start - gap - ce_len;
        let c_start = ce_start - c_len;
        let cb_start = c_start - cb_len;
        (
            ZoneSpan {
                start: cb_start,
                length: cb_len,
            },
            ZoneSpan {
                start: c_start,
                length: c_len,
            },
            ZoneSpan {
                start: ce_start,
                length: ce_len,
            },
        )
    } else {
        let c_start = ((span - c_len) * 0.5).round();
        let cb_start = c_start - cb_len;
        let ce_start = c_start + c_len;
        (
            ZoneSpan {
                start: cb_start,
                length: cb_len,
            },
            ZoneSpan {
                start: c_start,
                length: c_len,
            },
            ZoneSpan {
                start: ce_start,
                length: ce_len,
            },
        )
    };

    FiveZoneGeometry {
        left,
        center_begin,
        center,
        center_end,
        right,
    }
}

/// Elements populating each of the 5 bar zones.
#[derive(Default)]
pub struct FiveZoneSlots {
    pub left: Vec<El>,
    pub center_begin: Vec<El>,
    pub center: Vec<El>,
    pub center_end: Vec<El>,
    pub right: Vec<El>,
}

/// Layout and visual options for [`compose_five_zone_bar`].
#[derive(Clone, Copy, Debug)]
pub struct FiveZoneBarOptions<'a> {
    pub key: &'a str,
    pub edge: BarEdge,
    pub metrics: BarMetrics,
    pub background: BarBackgroundMode,
    pub floating: bool,
    pub center_beside_right: bool,
    pub quake_console_active: bool,
    /// Optional notch-adjusted bar thickness (overrides `metrics.bar_thickness(edge)` when larger).
    pub notch_floor: Option<f32>,
    /// Gap between adjacent items within each zone.
    pub item_gap: f32,
    /// Optional live glow/shadow effects applied to the status bar.
    pub effects: Option<SurfaceEffects>,
    /// Transparent inward bleed (in logical pixels) reserved inside the Wayland bar surface so
    /// glow and drop-shadow effects render unclipped while clicks pass through the bleed zone.
    pub shadow_bleed: f32,
    /// Transparent outer-edge bleed (in logical pixels) for floating bars (`0.0` when docked).
    pub shadow_bleed_outer: f32,
    /// Transparent symmetric main-axis side bleed (in logical pixels) for floating bars (`0.0`
    /// when docked).
    pub shadow_bleed_side: f32,
    /// Whether to draw the bar's border (inner edge only when docked, all 4 sides when floating).
    pub show_border: bool,
}

impl Default for FiveZoneBarOptions<'_> {
    fn default() -> Self {
        Self {
            key: "omarchy-bar",
            edge: BarEdge::Top,
            metrics: BarMetrics::default(),
            background: BarBackgroundMode::Opaque,
            floating: false,
            center_beside_right: false,
            quake_console_active: false,
            notch_floor: None,
            item_gap: 2.0,
            effects: None,
            shadow_bleed: 0.0,
            shadow_bleed_outer: 0.0,
            shadow_bleed_side: 0.0,
            show_border: false,
        }
    }
}

/// Resolves the `[top, right, bottom, left]` border widths for a status bar given its screen edge,
/// docked/floating mode, configured border width, and `show_border` toggle.
///
/// - When `show_border == false` or `border_width <= 0.0`: returns `None`.
/// - When `floating == true`: returns `Some([bw, bw, bw, bw])` (all 4 sides).
/// - When `floating == false` (docked): returns only the single inner edge facing the workspace
///   (bottom edge for `Top` bar, top edge for `Bottom` bar, right edge for `Left` bar, left edge
///   for `Right` bar).
#[must_use]
pub const fn bar_border_sides(
    edge: BarEdge,
    floating: bool,
    border_width: f32,
    show_border: bool,
) -> Option<[f32; 4]> {
    if !show_border || border_width <= 0.0 {
        return None;
    }
    if floating {
        Some([border_width, border_width, border_width, border_width])
    } else {
        Some(match edge {
            BarEdge::Top => [0.0, 0.0, border_width, 0.0],
            BarEdge::Bottom => [border_width, 0.0, 0.0, 0.0],
            BarEdge::Left => [0.0, border_width, 0.0, 0.0],
            BarEdge::Right => [0.0, 0.0, 0.0, border_width],
        })
    }
}

/// Composes a horizontal (`Top`/`Bottom`) or vertical (`Left`/`Right`) 5-zone bar element tree.
///
/// In standard mode, the `center` zone is mathematically dead-centered (`(bar_span - center_span) / 2`)
/// using two equal `grow(1.0)` half-tracks flanking `center`, with `center_begin` flush-left of
/// `center` and `center_end` flush-right of `center`. When `center_beside_right` is active (on a
/// notched top-bar display), the entire `[center_begin, center, center_end]` cluster shifts
/// immediately left of `right`.
#[must_use]
pub fn compose_five_zone_bar(
    options: FiveZoneBarOptions<'_>,
    zones: FiveZoneSlots,
    look: &Look,
) -> El {
    let palette =
        BarChromePalette::from_look(look, options.background, options.quake_console_active);
    let base_thickness = options.metrics.bar_thickness(options.edge);
    let thickness = options
        .notch_floor
        .map_or(base_thickness, |floor| base_thickness.max(floor));
    let margin = options.metrics.edge_margin;
    let gap = options.item_gap;
    let radius = if options.floating {
        look.round(10.0)
    } else {
        options.metrics.corner_radius
    };

    let mut bar = if options.edge.is_horizontal() {
        let left_group = row()
            .key(format!("{}-zone-left", options.key))
            .h_full()
            .gap(gap)
            .items_center()
            .children(zones.left);
        let center_begin_group = row()
            .key(format!("{}-zone-center-begin", options.key))
            .h_full()
            .gap(gap)
            .items_center()
            .children(zones.center_begin);
        let center_group = row()
            .key(format!("{}-zone-center", options.key))
            .h_full()
            .gap(gap)
            .items_center()
            .children(zones.center);
        let center_end_group = row()
            .key(format!("{}-zone-center-end", options.key))
            .h_full()
            .gap(gap)
            .items_center()
            .children(zones.center_end);
        let right_group = row()
            .key(format!("{}-zone-right", options.key))
            .h_full()
            .gap(gap)
            .items_center()
            .children(zones.right);

        let container = row()
            .key(options.key)
            .role("toolbar")
            .label("RuneShell Status Bar")
            .w_full()
            .h(thickness)
            .px(margin)
            .items_center();

        if options.center_beside_right {
            container
                .child(left_group)
                .child(spacer())
                .child(
                    row()
                        .key(format!("{}-notched-center-cluster", options.key))
                        .h_full()
                        .items_center()
                        .pr(margin)
                        .child(center_begin_group)
                        .child(center_group)
                        .child(center_end_group),
                )
                .child(right_group)
        } else {
            let left_half = row()
                .key(format!("{}-half-left", options.key))
                .grow(1.0)
                .min_w(0.0)
                .h_full()
                .items_center()
                .child(left_group)
                .child(spacer())
                .child(center_begin_group);

            let right_half = row()
                .key(format!("{}-half-right", options.key))
                .grow(1.0)
                .min_w(0.0)
                .h_full()
                .items_center()
                .child(center_end_group)
                .child(spacer())
                .child(right_group);

            container
                .child(left_half)
                .child(center_group)
                .child(right_half)
        }
    } else {
        let left_group = col()
            .key(format!("{}-zone-left", options.key))
            .w_full()
            .gap(gap)
            .items_center()
            .children(zones.left);
        let center_begin_group = col()
            .key(format!("{}-zone-center-begin", options.key))
            .w_full()
            .gap(gap)
            .items_center()
            .children(zones.center_begin);
        let center_group = col()
            .key(format!("{}-zone-center", options.key))
            .w_full()
            .gap(gap)
            .items_center()
            .children(zones.center);
        let center_end_group = col()
            .key(format!("{}-zone-center-end", options.key))
            .w_full()
            .gap(gap)
            .items_center()
            .children(zones.center_end);
        let right_group = col()
            .key(format!("{}-zone-right", options.key))
            .w_full()
            .gap(gap)
            .items_center()
            .children(zones.right);

        let top_half = col()
            .key(format!("{}-half-top", options.key))
            .grow(1.0)
            .min_h(0.0)
            .w_full()
            .items_center()
            .child(left_group)
            .child(spacer())
            .child(center_begin_group);

        let bottom_half = col()
            .key(format!("{}-half-bottom", options.key))
            .grow(1.0)
            .min_h(0.0)
            .w_full()
            .items_center()
            .child(center_end_group)
            .child(spacer())
            .child(right_group);

        col()
            .key(options.key)
            .role("toolbar")
            .label("RuneShell Status Bar")
            .w(thickness)
            .h_full()
            .py(margin)
            .items_center()
            .child(top_half)
            .child(center_group)
            .child(bottom_half)
    };

    bar = bar.radius(radius).fill(palette.bg);

    let bw = options.metrics.border_width;
    if palette.border.a > 0.0
        && let Some(sides) =
            bar_border_sides(options.edge, options.floating, bw, options.show_border)
    {
        bar = if options.floating {
            bar.border(bw, palette.border)
        } else {
            bar.border_sides(sides, palette.border)
        };
    }

    if let Some(fx) = options.effects {
        if fx.glow_on || fx.shadow_on {
            bar = fx.apply_to(bar);
        }
    } else if options.floating && look.glow.on {
        bar = bar.shadow(
            2.0,
            look.glow.radius * 0.75,
            look.glow.color.alpha(look.glow.opacity * 0.7),
        );
    }

    let inward = if options.shadow_bleed.is_finite() {
        options.shadow_bleed.max(0.0)
    } else {
        0.0
    };
    let outer = if options.floating && options.shadow_bleed_outer.is_finite() {
        options.shadow_bleed_outer.max(0.0)
    } else {
        0.0
    };
    let side = if options.floating && options.shadow_bleed_side.is_finite() {
        options.shadow_bleed_side.max(0.0)
    } else {
        0.0
    };

    if inward > 0.0 || outer > 0.0 || side > 0.0 {
        bar = bar.hit();
        if options.edge.is_horizontal() {
            let total_h = thickness + outer + inward;
            let (pad_top, pad_bottom) = match options.edge {
                BarEdge::Top => (outer, inward),
                BarEdge::Bottom => (inward, outer),
                BarEdge::Left | BarEdge::Right => unreachable!(),
            };
            col()
                .key(format!("{}-bleed-wrap", options.key))
                .w_full()
                .h(total_h)
                .px(side)
                .pt(pad_top)
                .pb(pad_bottom)
                .child(bar)
        } else {
            let total_w = thickness + outer + inward;
            let (pad_left, pad_right) = match options.edge {
                BarEdge::Left => (outer, inward),
                BarEdge::Right => (inward, outer),
                BarEdge::Top | BarEdge::Bottom => unreachable!(),
            };
            row()
                .key(format!("{}-bleed-wrap", options.key))
                .h_full()
                .w(total_w)
                .py(side)
                .pl(pad_left)
                .pr(pad_right)
                .child(bar)
        }
    } else {
        bar
    }
}

// ============================================================================
// Optical Icon / Font Glyph & Bar Icon Button Helpers
// ============================================================================

/// Source for an optically centered bar glyph or vector icon.
#[derive(Clone, Copy, Debug)]
pub enum BarGlyph<'a> {
    /// Nerd Font text glyph rendered with `JetBrainsMono Nerd Font`.
    NerdFont(&'a str),
    /// Omarchy icon font glyph (e.g. `"\u{e900}"`) rendered with the `"omarchy"` family.
    OmarchyIcon(&'a str),
    /// Arbitrary crisp SVG icon rendered via `rune::icon`.
    Svg(&'static Icon),
    /// Named Lucide SVG icon from `strata_kit::icons::lucide`.
    Lucide(IconName),
}

/// Slot sizing mode for [`bar_icon_button`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BarSlotKind {
    /// Standard `30px * font_scale` bar icon slot.
    #[default]
    Icon,
    /// Compact `24px * font_scale` status indicator slot.
    Status,
    /// Intrinsic width with horizontal padding.
    Auto,
}

/// Renders a Nerd Font glyph, `"omarchy"` icon font glyph, or Lucide/custom SVG icon inside a
/// uniform `icon_canvas × icon_canvas` (`18px * scale`) optical alignment box.
#[must_use]
pub fn optical_glyph(glyph: BarGlyph<'_>, metrics: &BarMetrics, color: Color) -> El {
    let inner = match glyph {
        BarGlyph::NerdFont(symbol) => text(symbol)
            .font(
                TextStyle::new(metrics.icon_font, 400.0)
                    .family(Family::Named(nerd_font_family()))
                    .lh(1.0),
            )
            .color(color),
        BarGlyph::OmarchyIcon(symbol) => text(symbol)
            .font(
                TextStyle::new(metrics.icon_font, 400.0)
                    .family(Family::Named(OMARCHY_ICON_FONT_FAMILY))
                    .lh(1.0),
            )
            .color(color),
        BarGlyph::Svg(svg_icon) => icon(svg_icon, metrics.icon_size).color(color),
        BarGlyph::Lucide(name) => {
            let svg_icon = (lucide::SET.icon)(name);
            icon(svg_icon, metrics.icon_size).color(color)
        }
    };

    el().size(metrics.icon_canvas, metrics.icon_canvas)
        .center()
        .child(inner)
}

/// Configuration for [`bar_icon_button`] and [`bar_icon_button_el`].
#[derive(Clone, Copy, Debug)]
pub struct BarIconButtonSpec<'a> {
    pub key: &'a str,
    pub a11y_label: &'a str,
    pub glyph: BarGlyph<'a>,
    pub slot: BarSlotKind,
    pub bar_edge: BarEdge,
    /// Draws a `2px` `Color.accent` inner-edge indicator when this button owns an active popup.
    pub active: bool,
    pub icon_color: Option<Color>,
    pub accent_color: Option<Color>,
    pub metrics: BarMetrics,
}

/// Builds a bar icon button element (without an attached click handler so callers can chain
/// `.on_press`, `.on_secondary_press`, `.on_hover_change`, and `.on_layout`).
#[must_use]
pub fn bar_icon_button_el(spec: BarIconButtonSpec<'_>, look: &Look) -> El {
    let palette = BarChromePalette::from_look(look, BarBackgroundMode::Opaque, false);
    let accent = spec.accent_color.unwrap_or(palette.accent);
    let fg = spec
        .icon_color
        .unwrap_or(if spec.active { accent } else { palette.fg });
    let thickness = spec.metrics.bar_thickness(spec.bar_edge);

    let mut button = el()
        .key(spec.key)
        .role("button")
        .label(spec.a11y_label)
        .center()
        .radius(spec.metrics.corner_radius)
        .fill(if spec.active {
            palette.hover_subtle
        } else {
            look.kit.alpha(look.kit.c.bg_base, 0.0)
        })
        .hover_fill(palette.hover_fill)
        .press_fill(palette.press_fill)
        .press_scale(0.9)
        .cursor(Cursor::Pointer)
        .child(optical_glyph(spec.glyph, &spec.metrics, fg));

    button = if spec.bar_edge.is_horizontal() {
        let btn = button.h(thickness);
        match spec.slot {
            BarSlotKind::Icon => btn.w(spec.metrics.icon_slot),
            BarSlotKind::Status => btn.w(spec.metrics.status_slot),
            BarSlotKind::Auto => btn.px(6.0 * spec.metrics.font_scale),
        }
    } else {
        let btn = button.w(thickness);
        match spec.slot {
            BarSlotKind::Icon => btn.h(spec.metrics.icon_slot),
            BarSlotKind::Status => btn.h(spec.metrics.status_slot),
            BarSlotKind::Auto => btn.py(6.0 * spec.metrics.font_scale),
        }
    };

    if spec.active {
        let ind = spec.metrics.active_indicator_thickness;
        let sides = match spec.bar_edge {
            BarEdge::Top => [0.0, 0.0, ind, 0.0],
            BarEdge::Bottom => [ind, 0.0, 0.0, 0.0],
            BarEdge::Left => [0.0, ind, 0.0, 0.0],
            BarEdge::Right => [0.0, 0.0, 0.0, ind],
        };
        button = button.border_sides(sides, accent);
    }

    button
}

/// Builds a complete interactive bar icon button wired to `on_press`.
#[must_use]
pub fn bar_icon_button<S: 'static>(
    spec: BarIconButtonSpec<'_>,
    look: &Look,
    on_press: impl Fn(&mut S) + 'static,
) -> El {
    bar_icon_button_el(spec, look).on_press(on_press)
}
