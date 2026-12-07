//! Shared Strata-styled panel UI primitives (`WI-04`).
//!
//! Reusable across both native Rust components (e.g. [`crate::QuickPanel`]) and the Wave 2 Luau
//! `ViewNode` renderer (`ui.panel_hero`, `ui.section_header`, `ui.separator`, `ui.toggle`,
//! `ui.segmented`, `ui.slider`, `ui.button`, `ui.menu_row`).

use rune::{Color, Cursor, Drag, El, TextStyle, Tx, col, el, row, spacer, text};
use runeshell_services::SurfaceEffects;
use strata_kit::look::Look;

use crate::bar_chrome::{BarGlyph, BarMetrics, optical_glyph};

/// Visual tone for [`panel_action_button`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ActionTone {
    #[default]
    Neutral,
    Accent,
    Danger,
}

/// Minimum WCAG non-text / UI component contrast ratio enforced across rest, hover, and press
/// states on both dark and light themes.
const MIN_INTERACTIVE_CONTRAST: f32 = 3.0;

fn linear_to_srgb(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

fn srgb_to_linear(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// Composites `fg` over opaque linear `bg` using sRGB alpha blending (matching Rune's render
/// target compositing) and returns the resulting opaque linear [`Color`].
#[must_use]
pub(crate) fn composite_srgb_over(fg: Color, bg: Color) -> Color {
    let a = fg.a.clamp(0.0, 1.0);
    let blend = |f: f32, b: f32| {
        let out_srgb = linear_to_srgb(f) * a + linear_to_srgb(b) * (1.0 - a);
        srgb_to_linear(out_srgb)
    };
    Color {
        r: blend(fg.r, bg.r),
        g: blend(fg.g, bg.g),
        b: blend(fg.b, bg.b),
        a: 1.0,
    }
}

/// Computes the WCAG 2.1 contrast ratio between two opaque linear RGB colors.
#[must_use]
pub(crate) fn linear_contrast_ratio(a: Color, b: Color) -> f32 {
    let lum = |c: Color| 0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b;
    let l1 = lum(a);
    let l2 = lum(b);
    let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
    (hi + 0.05) / (lo + 0.05)
}

/// Picks a foreground ink for an accent-tinted control that maintains at least `3.0:1` WCAG
/// contrast across `rest_fill`, `hover_fill`, and `press_fill` composited over `backdrop`.
///
/// Prefers `look.kit.c.text_accent` (preserving Strata's crisp accent ink on dark themes like
/// Everforest and Catppuccin Mocha), and falls back to the highest-contrast readable ink
/// (`text_strong` / `text_inverse`) on light or low-contrast themes where accent-on-accent-tint
/// would otherwise dip below `3.0:1`.
#[must_use]
pub(crate) fn readable_accent_ink(
    look: &Look,
    backdrop: Color,
    rest_fill: Color,
    hover_fill: Color,
    press_fill: Color,
) -> Color {
    let c = &look.kit.c;
    let opaque_backdrop = composite_srgb_over(backdrop, Color::BLACK);
    let surfaces = [
        composite_srgb_over(rest_fill, opaque_backdrop),
        composite_srgb_over(hover_fill, opaque_backdrop),
        composite_srgb_over(press_fill, opaque_backdrop),
    ];
    let min_contrast = |ink: Color| -> f32 {
        surfaces
            .into_iter()
            .map(|bg| linear_contrast_ratio(ink, bg))
            .fold(f32::INFINITY, f32::min)
    };

    if min_contrast(c.text_accent) >= MIN_INTERACTIVE_CONTRAST {
        return c.text_accent;
    }

    // Tier 1: pick the highest-contrast theme-palette ink that meets >= 3.0:1 before
    // considering raw black/white extrema.
    let best_of = |candidates: &[Color]| -> (Color, f32) {
        let mut best = candidates[0];
        let mut best_ratio = min_contrast(best);
        for &candidate in &candidates[1..] {
            let ratio = min_contrast(candidate);
            if ratio > best_ratio {
                best = candidate;
                best_ratio = ratio;
            }
        }
        (best, best_ratio)
    };

    let (theme_ink, theme_ratio) = best_of(&[c.text_strong, c.text_inverse]);
    if theme_ratio >= MIN_INTERACTIVE_CONTRAST {
        return theme_ink;
    }

    // Tier 2: raw black/white fallback only if no theme-palette ink reaches 3.0:1.
    let (extreme_ink, extreme_ratio) = best_of(&[Color::BLACK, Color::WHITE]);
    if extreme_ratio > theme_ratio {
        extreme_ink
    } else {
        theme_ink
    }
}

/// Resolves a checked toggle's `(track_fill, track_border, knob_fill)` so the knob remains at
/// least `3.0:1` contrast against the track across rest, hovered, and pressed row states on both
/// dark and light themes.
#[must_use]
fn readable_checked_toggle_colors(look: &Look) -> (Color, Color, Color) {
    let kit = &look.kit;
    let c = &kit.c;
    let base_bg = composite_srgb_over(c.bg_base, Color::BLACK);
    let row_states = [
        base_bg,
        composite_srgb_over(c.hover, base_bg),
        composite_srgb_over(c.pressed, base_bg),
    ];

    let translucent_fill = kit.alpha(c.bg_accent, 0.25);
    let translucent_border = kit.alpha(c.bg_accent, 0.65);
    let min_over_track = |track_fill: Color, knob: Color| -> f32 {
        row_states
            .into_iter()
            .map(|row_bg| linear_contrast_ratio(knob, composite_srgb_over(track_fill, row_bg)))
            .fold(f32::INFINITY, f32::min)
    };
    let best_over_track = |track_fill: Color, candidates: &[Color]| -> (Color, f32) {
        let mut best = candidates[0];
        let mut best_ratio = min_over_track(track_fill, best);
        for &candidate in &candidates[1..] {
            let ratio = min_over_track(track_fill, candidate);
            if ratio > best_ratio {
                best = candidate;
                best_ratio = ratio;
            }
        }
        (best, best_ratio)
    };

    // Prefer Strata's translucent accent track + accent thumb whenever it holds >= 3.0:1.
    if min_over_track(translucent_fill, c.bg_accent) >= MIN_INTERACTIVE_CONTRAST {
        return (translucent_fill, translucent_border, c.bg_accent);
    }

    // Tier 1: keep Strata's translucent track with the highest-contrast theme-palette knob
    // (works cleanly on light themes such as omarchy-light, catppuccin-latte, everforest-light).
    let (theme_translucent, theme_translucent_ratio) = best_over_track(
        translucent_fill,
        &[
            c.text_strong,
            look.transparency.opaque(c.surface_raised),
            c.text_inverse,
        ],
    );
    if theme_translucent_ratio >= MIN_INTERACTIVE_CONTRAST {
        return (translucent_fill, translucent_border, theme_translucent);
    }

    // Tier 2: solid accent track with highest-contrast theme-palette knob.
    let (theme_solid, theme_solid_ratio) = best_over_track(
        c.bg_accent,
        &[
            c.text_inverse,
            c.text_strong,
            look.transparency.opaque(c.surface_raised),
        ],
    );
    if theme_solid_ratio >= MIN_INTERACTIVE_CONTRAST {
        return (c.bg_accent, c.bg_accent, theme_solid);
    }

    // Tier 3: raw black/white fallback only if no theme-palette knob reaches 3.0:1.
    let (extreme_translucent, extreme_translucent_ratio) =
        best_over_track(translucent_fill, &[Color::BLACK, Color::WHITE]);
    if extreme_translucent_ratio >= MIN_INTERACTIVE_CONTRAST {
        return (translucent_fill, translucent_border, extreme_translucent);
    }

    let (extreme_solid, _) = best_over_track(c.bg_accent, &[Color::WHITE, Color::BLACK]);
    (c.bg_accent, c.bg_accent, extreme_solid)
}

/// Panel-level corner rounding and typography scale overrides propagated into panel UI primitives.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PanelStyle {
    /// Effective surface corner radius (`0.0` for strict square corners).
    pub corner_radius: f32,
    /// Typography scale factor (`base_size / 12.0`, clamped to `[0.5, 2.5]`).
    pub font_scale: f32,
}

impl Default for PanelStyle {
    fn default() -> Self {
        Self {
            corner_radius: 100.0,
            font_scale: 1.0,
        }
    }
}

/// Clamps a typography scale factor into a safe rendering range (`[0.5, 2.5]`, defaulting to `1.0`).
#[must_use]
pub fn clamp_font_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 {
        scale.clamp(0.5, 2.5)
    } else {
        1.0
    }
}

/// Scales a Rune [`TextStyle`] by `font_scale` while preserving family, weight, features, and
/// proportional line-height.
#[must_use]
pub fn scale_text_style(mut style: TextStyle, font_scale: f32) -> TextStyle {
    let scale = clamp_font_scale(font_scale);
    if (scale - 1.0).abs() < f32::EPSILON {
        return style;
    }
    style.size = (style.size * scale).max(1.0);
    if style.line_height > 0.0 {
        style.line_height *= scale;
    }
    style
}

/// Resolves a requested corner radius against the active surface `corner_radius`.
///
/// When `corner_radius <= 0.0` (e.g. Hyprland `decoration:rounding = 0`), always returns `0.0`
/// for strict square corners. When positive, clamps normal box/control radii to `corner_radius`
/// while preserving explicit pill radii (`>= 50.0`).
#[must_use]
pub fn resolve_panel_radius(requested: f32, corner_radius: f32) -> f32 {
    if !corner_radius.is_finite()
        || corner_radius <= 0.0
        || !requested.is_finite()
        || requested <= 0.0
    {
        return 0.0;
    }
    if requested >= 50.0 {
        requested
    } else {
        requested.min(corner_radius)
    }
}

/// Resolves a pill/circular control radius (such as toggle tracks/knobs or slider tracks/thumbs)
/// against the active surface `corner_radius`. Returns `0.0` when `corner_radius <= 0.0`.
#[must_use]
pub fn resolve_pill_radius(pill_radius: f32, corner_radius: f32) -> f32 {
    if !corner_radius.is_finite()
        || corner_radius <= 0.0
        || !pill_radius.is_finite()
        || pill_radius <= 0.0
    {
        0.0
    } else {
        pill_radius
    }
}

/// Wraps panel body children in a standard Omarchy / Strata panel card frame (`1px` border,
/// elevated surface fill, configurable corner radius, optional glow/shadow effects).
#[must_use]
pub fn panel_card_frame(
    key: &str,
    a11y_label: &str,
    width: f32,
    corner_radius: f32,
    border_width: f32,
    look: &Look,
    children: impl IntoIterator<Item = El>,
) -> El {
    panel_card_frame_with_effects(
        key,
        a11y_label,
        width,
        corner_radius,
        border_width,
        look,
        None,
        children,
    )
}

/// Resolves a panel card's effective `(border_width, border_color)` from default theme styling
/// and optional [`SurfaceEffects`].
///
/// When `effects.panel_border` is `false`, returns `(0.0, Color::TRANSPARENT)` so bar popout
/// panels match the Start Menu's borderless presentation. When enabled, honors explicit
/// `panel_border_width` / `panel_border_color` overrides (such as Hyprland's active window border).
#[must_use]
pub fn resolve_panel_card_border(
    default_width: f32,
    default_color: Color,
    effects: Option<&SurfaceEffects>,
) -> (f32, Color) {
    let base_width = if default_width.is_finite() {
        default_width.max(0.0)
    } else {
        0.0
    };
    match effects {
        Some(fx) if !fx.panel_border => (0.0, Color::TRANSPARENT),
        Some(fx) => {
            let width = fx
                .panel_border_width
                .filter(|w| w.is_finite() && *w > 0.0)
                .unwrap_or(base_width);
            let color = fx.panel_border_color.unwrap_or(default_color);
            (width, color)
        }
        None => (base_width, default_color),
    }
}

/// Wraps panel body children in a standard Omarchy / Strata panel card frame with explicit
/// [`SurfaceEffects`] (glow blur/spread/offset, optional drop shadow, and unified panel border).
#[must_use]
#[expect(
    clippy::too_many_arguments,
    reason = "mirrors panel_card_frame signature with optional live SurfaceEffects"
)]
pub fn panel_card_frame_with_effects(
    key: &str,
    a11y_label: &str,
    width: f32,
    corner_radius: f32,
    border_width: f32,
    look: &Look,
    effects: Option<&SurfaceEffects>,
    children: impl IntoIterator<Item = El>,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let safe_radius = if corner_radius.is_finite() {
        corner_radius.max(0.0)
    } else {
        0.0
    };
    let card_fill = if look.transparency.enabled {
        look.transparency.overlay_color(c.bg_base)
    } else {
        kit.alpha(c.bg_base, 0.98)
    };
    let default_border = kit.alpha(c.std_border, c.std_border.a * 0.65);
    let (resolved_border_w, resolved_border_color) =
        resolve_panel_card_border(border_width, default_border, effects);
    let mut card = col()
        .key(key)
        .role("dialog")
        .label(a11y_label)
        .w(width)
        .padding(14.0)
        .gap(10.0)
        .radius(safe_radius)
        .fill(card_fill);
    if resolved_border_w > 0.0 {
        card = card.border(resolved_border_w, resolved_border_color);
    }
    card = card.children(children);

    if let Some(fx) = effects {
        card = fx.apply_to(card);
    } else if look.glow.on {
        card = card.shadow(
            4.0,
            look.glow.radius,
            look.glow.color.alpha(look.glow.opacity),
        );
    }
    card
}

/// Panel hero banner featuring an optical icon/glyph alongside primary title and optional
/// subtitle/trailing badge (e.g. Clock today banner, Weather current conditions, Battery summary).
#[must_use]
pub fn panel_hero(
    key: &str,
    glyph: Option<BarGlyph<'_>>,
    title: &str,
    subtitle: Option<&str>,
    trailing: Option<El>,
    look: &Look,
) -> El {
    panel_hero_styled(
        key,
        glyph,
        title,
        subtitle,
        trailing,
        look,
        PanelStyle::default(),
    )
}

/// Panel hero banner respecting [`PanelStyle`] corner rounding and font scaling.
#[must_use]
pub fn panel_hero_styled(
    key: &str,
    glyph: Option<BarGlyph<'_>>,
    title: &str,
    subtitle: Option<&str>,
    trailing: Option<El>,
    look: &Look,
    style: PanelStyle,
) -> El {
    let kit = &look.kit;
    let hero_metrics = BarMetrics {
        icon_canvas: 36.0,
        icon_size: 24.0,
        icon_font: 26.0,
        ..BarMetrics::default()
    };

    let mut text_col = col().grow(1.0).min_w(0.0).gap(2.0).child(
        text(title)
            .font(scale_text_style(look.ty.title, style.font_scale))
            .color(kit.c.text_strong)
            .truncate(),
    );
    if let Some(sub) = subtitle
        && !sub.is_empty()
    {
        text_col = text_col.child(
            text(sub)
                .font(scale_text_style(kit.ty.small, style.font_scale))
                .color(kit.c.text_muted)
                .truncate(),
        );
    }

    let mut hero = row().key(key).w_full().min_w(0.0).gap(10.0).items_center();

    if let Some(g) = glyph {
        hero = hero.child(
            el().size(40.0, 40.0)
                .center()
                .radius(resolve_panel_radius(look.round(6.0), style.corner_radius))
                .fill(kit.alpha(kit.c.bg_accent, 0.14))
                .border(1.0, kit.alpha(kit.c.bg_accent, 0.28))
                .child(optical_glyph(g, &hero_metrics, kit.c.text_accent)),
        );
    }

    hero = hero.child(text_col);
    if let Some(right) = trailing {
        hero = hero.child(right);
    }
    hero
}

/// Compact muted section header row with optional trailing label or control.
#[must_use]
pub fn panel_section_header(key: &str, title: &str, trailing: Option<El>, look: &Look) -> El {
    panel_section_header_styled(key, title, trailing, look, PanelStyle::default())
}

/// Compact muted section header row respecting [`PanelStyle`] font scaling.
#[must_use]
pub fn panel_section_header_styled(
    key: &str,
    title: &str,
    trailing: Option<El>,
    look: &Look,
    style: PanelStyle,
) -> El {
    let kit = &look.kit;
    let mut header = row()
        .key(key)
        .w_full()
        .py(2.0)
        .items_center()
        .child(
            text(title.to_ascii_uppercase())
                .font(scale_text_style(
                    TextStyle::new(10.5, 600.0).tracking(0.6),
                    style.font_scale,
                ))
                .color(kit.c.text_muted),
        )
        .child(spacer());

    if let Some(right) = trailing {
        header = header.child(right);
    }
    header
}

/// Crisp `1px` horizontal panel separator using the theme's muted border token.
#[must_use]
pub fn panel_separator(look: &Look) -> El {
    el().w_full().h(1.0).fill(look.kit.c.border_muted)
}

/// Strata-styled interactive boolean toggle switch row (optional label + on/off pill track).
#[must_use]
pub fn toggle_switch<S: 'static>(
    key: &str,
    label: &str,
    checked: bool,
    look: &Look,
    on_toggle: impl Fn(&mut S) + 'static,
) -> El {
    toggle_switch_styled(key, label, checked, look, PanelStyle::default(), on_toggle)
}

/// Strata-styled interactive boolean toggle switch row respecting [`PanelStyle`] corner rounding
/// and font scaling.
#[must_use]
pub fn toggle_switch_styled<S: 'static>(
    key: &str,
    label: &str,
    checked: bool,
    look: &Look,
    style: PanelStyle,
    on_toggle: impl Fn(&mut S) + 'static,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let track_w = 34.0;
    let track_h = 18.0;
    let knob_d = 12.0;
    let knob_x = if checked { track_w - knob_d - 3.0 } else { 3.0 };

    let (track_fill, track_border, knob_fill) = if checked {
        readable_checked_toggle_colors(look)
    } else {
        let base_bg = composite_srgb_over(c.bg_base, Color::BLACK);
        let track_bg = composite_srgb_over(look.fill.muted, base_bg);
        let knob = if linear_contrast_ratio(c.text_muted, track_bg) >= MIN_INTERACTIVE_CONTRAST {
            c.text_muted
        } else {
            c.text_strong
        };
        (look.fill.muted, c.border_strong, knob)
    };

    let pill = el()
        .key(format!("{key}-track"))
        .size(track_w, track_h)
        .radius(resolve_pill_radius(track_h * 0.5, style.corner_radius))
        .fill(track_fill)
        .border(1.0, track_border)
        .child(
            el().key(format!("{key}-knob"))
                .absolute(knob_x, (track_h - knob_d) * 0.5)
                .size(knob_d, knob_d)
                .radius(resolve_pill_radius(knob_d * 0.5, style.corner_radius))
                .fill(knob_fill),
        );

    row()
        .key(key)
        .role("switch")
        .label(label)
        .w_full()
        .h(30.0)
        .px(8.0)
        .gap(10.0)
        .items_center()
        .radius(resolve_panel_radius(look.round(6.0), style.corner_radius))
        .hover_fill(kit.c.hover)
        .press_fill(kit.c.pressed)
        .cursor(Cursor::Pointer)
        .on_press(on_toggle)
        .child(
            text(label)
                .font(scale_text_style(kit.ty.ui_compact, style.font_scale))
                .color(kit.c.text_base)
                .truncate(),
        )
        .child(spacer())
        .child(pill)
}

/// Single segment entry for [`segmented_control`].
pub struct SegmentOption<'a> {
    pub id: &'a str,
    pub label: &'a str,
}

/// Horizontal multi-option segmented control with active segment fill and per-option callback.
#[must_use]
pub fn segmented_control<S: 'static>(
    key: &str,
    options: &[SegmentOption<'_>],
    selected_index: usize,
    look: &Look,
    on_select: impl Fn(&mut S, usize) + Clone + 'static,
) -> El {
    segmented_control_styled(
        key,
        options,
        selected_index,
        look,
        PanelStyle::default(),
        on_select,
    )
}

/// Horizontal multi-option segmented control respecting [`PanelStyle`] corner rounding and font
/// scaling.
#[must_use]
pub fn segmented_control_styled<S: 'static>(
    key: &str,
    options: &[SegmentOption<'_>],
    selected_index: usize,
    look: &Look,
    style: PanelStyle,
    on_select: impl Fn(&mut S, usize) + Clone + 'static,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let mut bar = row()
        .key(key)
        .role("radiogroup")
        .w_full()
        .padding(2.0)
        .gap(2.0)
        .items_center()
        .radius(resolve_panel_radius(look.round(6.0), style.corner_radius))
        .fill(look.fill.muted)
        .border(1.0, kit.alpha(c.std_border, c.std_border.a * 0.55));

    let seg_radius = resolve_panel_radius(look.round(4.0), style.corner_radius);
    let seg_font = scale_text_style(kit.ty.small_medium, style.font_scale);
    let active_fill = kit.alpha(c.bg_accent, 0.20);
    let active_hover = kit.alpha(c.bg_accent, 0.26);
    let active_press = kit.alpha(c.bg_accent, 0.31);
    let seg_backdrop = composite_srgb_over(look.fill.muted, c.bg_base);
    let active_ink =
        readable_accent_ink(look, seg_backdrop, active_fill, active_hover, active_press);

    for (idx, opt) in options.iter().enumerate() {
        let active = idx == selected_index;
        let cb = on_select.clone();
        let seg = el()
            .key(format!("{key}-{}", opt.id))
            .role("radio")
            .label(opt.label)
            .grow(1.0)
            .min_w(0.0)
            .h(26.0)
            .px(8.0)
            .center()
            .radius(seg_radius)
            .fill(if active {
                active_fill
            } else {
                Color::TRANSPARENT
            })
            .hover_fill(if active { active_hover } else { c.hover })
            .press_fill(if active { active_press } else { c.pressed })
            .cursor(Cursor::Pointer)
            .on_press(move |state: &mut S| cb(state, idx))
            .child(
                text(opt.label)
                    .font(seg_font)
                    .color(if active { active_ink } else { c.text_muted })
                    .truncate(),
            );
        bar = bar.child(seg);
    }
    bar
}

/// Configuration for [`panel_slider`].
#[derive(Clone, Copy, Debug)]
pub struct PanelSliderSpec<'a> {
    pub key: &'a str,
    pub label: &'a str,
    pub value_label: Option<&'a str>,
    /// Normalized slider value in `0.0..=1.0`.
    pub value: f32,
    /// Optional number of evenly spaced tick marks along the track.
    pub ticks: usize,
    /// Visual track width in logical points (used for thumb placement).
    pub track_width: f32,
}

/// Normalizes a pointer X coordinate inside a slider track `[0..width]` into `0.0..=1.0`.
#[must_use]
pub fn normalize_slider_position(x: f32, width: f32) -> f32 {
    if !x.is_finite() || !width.is_finite() || width <= 0.0 {
        return 0.0;
    }
    (x / width).clamp(0.0, 1.0)
}

/// Strata-styled horizontal slider with header readout, filled progress track, thumb knob,
/// optional tick markers, and drag interaction emitting normalized `0.0..=1.0` values.
#[must_use]
pub fn panel_slider<S: 'static>(
    spec: PanelSliderSpec<'_>,
    look: &Look,
    on_change: impl Fn(&mut S, f32, &mut Tx) + 'static,
) -> El {
    panel_slider_styled(spec, look, PanelStyle::default(), on_change)
}

/// Strata-styled horizontal slider respecting [`PanelStyle`] corner rounding and font scaling.
#[must_use]
pub fn panel_slider_styled<S: 'static>(
    spec: PanelSliderSpec<'_>,
    look: &Look,
    style: PanelStyle,
    on_change: impl Fn(&mut S, f32, &mut Tx) + 'static,
) -> El {
    let kit = &look.kit;
    let clamped = spec.value.clamp(0.0, 1.0);
    let track_w = spec.track_width.max(60.0);
    let track_h = 6.0;
    let hit_h = 20.0;
    let knob_d = 12.0;
    let fill_w = (track_w * clamped).clamp(0.0, track_w);
    let knob_x = (fill_w - knob_d * 0.5).clamp(0.0, (track_w - knob_d).max(0.0));
    let track_r = resolve_pill_radius(track_h * 0.5, style.corner_radius);
    let tick_r = resolve_pill_radius(1.0, style.corner_radius);
    let knob_r = resolve_pill_radius(knob_d * 0.5, style.corner_radius);

    let mut header = row()
        .w_full()
        .items_center()
        .child(
            text(spec.label)
                .font(scale_text_style(kit.ty.small_medium, style.font_scale))
                .color(kit.c.text_base),
        )
        .child(spacer());
    if let Some(val_txt) = spec.value_label {
        header = header.child(
            text(val_txt)
                .font(scale_text_style(kit.ty.small, style.font_scale))
                .color(kit.c.text_muted),
        );
    }

    let track_fill = kit.alpha(look.fill.muted, look.fill.muted.a * 0.72);
    let track_border = kit.alpha(kit.c.std_border, kit.c.std_border.a * 0.68);
    let mut track = el()
        .key(format!("{}-track", spec.key))
        .role("slider")
        .label(spec.label)
        .w(track_w)
        .h(hit_h)
        .cursor(Cursor::Pointer)
        .drag_threshold(0.0)
        .on_drag(move |state: &mut S, drag: &mut Drag, tx: &mut Tx| {
            let next = normalize_slider_position(drag.x, drag.w);
            on_change(state, next, tx);
        })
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

    if spec.ticks >= 2 {
        for idx in 0..spec.ticks {
            let frac = idx as f32 / (spec.ticks - 1) as f32;
            let tx_pos = (frac * (track_w - 2.0)).clamp(0.0, track_w - 2.0);
            track = track.child(
                el().absolute(tx_pos, (hit_h - 2.0) * 0.5)
                    .size(2.0, 2.0)
                    .radius(tick_r)
                    .fill(kit.alpha(kit.c.text_muted, 0.5)),
            );
        }
    }

    track = track.child(
        el().absolute(knob_x, (hit_h - knob_d) * 0.5)
            .size(knob_d, knob_d)
            .radius(knob_r)
            .fill(look.transparency.opaque(kit.c.surface_raised))
            .border(2.0, kit.c.border_active),
    );

    col()
        .key(spec.key)
        .w_full()
        .gap(4.0)
        .child(header)
        .child(track)
}

/// Strata-styled panel action button supporting [`ActionTone::{Neutral, Accent, Danger}`], optional
/// leading glyph, and hover/press feedback.
#[must_use]
pub fn panel_action_button<S: 'static>(
    key: &str,
    label: &str,
    glyph: Option<BarGlyph<'_>>,
    tone: ActionTone,
    look: &Look,
    on_press: impl Fn(&mut S) + 'static,
) -> El {
    panel_action_button_styled(
        key,
        label,
        glyph,
        tone,
        look,
        PanelStyle::default(),
        on_press,
    )
}

/// Strata-styled panel action button respecting [`PanelStyle`] corner rounding and font scaling.
#[must_use]
pub fn panel_action_button_styled<S: 'static>(
    key: &str,
    label: &str,
    glyph: Option<BarGlyph<'_>>,
    tone: ActionTone,
    look: &Look,
    style: PanelStyle,
    on_press: impl Fn(&mut S) + 'static,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let (fill, hover, press, border, ink): (Color, Color, Color, Color, Color) = match tone {
        ActionTone::Neutral => (
            look.fill.muted,
            c.hover,
            c.pressed,
            kit.alpha(c.std_border, c.std_border.a * 0.85),
            c.text_base,
        ),
        ActionTone::Accent => {
            let fill = kit.alpha(c.bg_accent, 0.20);
            let hover = kit.alpha(c.bg_accent, 0.28);
            let press = kit.alpha(c.bg_accent, 0.36);
            let ink = readable_accent_ink(look, c.bg_base, fill, hover, press);
            (fill, hover, press, kit.alpha(c.bg_accent, 0.65), ink)
        }
        ActionTone::Danger => (
            c.danger.bg,
            kit.alpha(c.danger.fg, 0.22),
            kit.alpha(c.danger.fg, 0.30),
            c.danger.border,
            c.danger.fg,
        ),
    };

    let icon_only = label.is_empty() && glyph.is_some();
    let metrics = BarMetrics::default();
    let mut btn = row()
        .key(key)
        .role("button")
        .label(label)
        .w_full()
        .h(32.0)
        .px(if icon_only { 0.0 } else { 10.0 })
        .gap(if icon_only { 0.0 } else { 8.0 })
        .items_center()
        .radius(resolve_panel_radius(look.round(6.0), style.corner_radius))
        .fill(fill)
        .hover_fill(hover)
        .press_fill(press)
        .press_scale(0.98)
        .border(1.0, border)
        .cursor(Cursor::Pointer)
        .on_press(on_press);

    if icon_only {
        btn = btn.justify_center();
    }

    if let Some(g) = glyph {
        btn = btn.child(optical_glyph(g, &metrics, ink));
    }

    if !icon_only {
        btn = btn.child(
            text(label)
                .font(scale_text_style(kit.ty.ui_compact, style.font_scale))
                .color(ink)
                .truncate(),
        );
    }

    btn
}

/// Configuration for [`menu_row`].
#[derive(Clone, Copy, Debug)]
pub struct MenuRowSpec<'a> {
    pub key: &'a str,
    pub label: &'a str,
    pub trailing: Option<&'a str>,
    pub glyph: Option<BarGlyph<'a>>,
    pub selected: bool,
    pub disabled: bool,
}

/// Interactive panel/popup menu row with optional leading glyph, primary label, trailing hint or
/// chevron, selected highlight, and hover feedback.
#[must_use]
pub fn menu_row<S: 'static>(
    spec: MenuRowSpec<'_>,
    look: &Look,
    on_press: impl Fn(&mut S) + 'static,
) -> El {
    menu_row_styled(spec, look, PanelStyle::default(), on_press)
}

/// Interactive panel/popup menu row respecting [`PanelStyle`] corner rounding and font scaling.
#[must_use]
pub fn menu_row_styled<S: 'static>(
    spec: MenuRowSpec<'_>,
    look: &Look,
    style: PanelStyle,
    on_press: impl Fn(&mut S) + 'static,
) -> El {
    let kit = &look.kit;
    let metrics = BarMetrics::default();
    let fg = if spec.disabled {
        kit.c.text_faint
    } else if spec.selected {
        kit.c.text_accent
    } else {
        kit.c.text_base
    };
    let fill = if spec.selected {
        kit.alpha(kit.c.bg_accent, 0.14)
    } else {
        kit.alpha(kit.c.bg_base, 0.0)
    };

    let mut item = row()
        .key(spec.key)
        .role("menuitem")
        .label(spec.label)
        .w_full()
        .h(30.0)
        .px(10.0)
        .gap(8.0)
        .items_center()
        .radius(resolve_panel_radius(look.round(5.0), style.corner_radius))
        .fill(fill);

    if !spec.disabled {
        item = item
            .hover_fill(kit.c.hover)
            .press_fill(kit.c.pressed)
            .cursor(Cursor::Pointer)
            .on_press(on_press);
    }

    if let Some(g) = spec.glyph {
        item = item.child(optical_glyph(g, &metrics, fg));
    }

    item = item
        .child(
            text(spec.label)
                .font(scale_text_style(kit.ty.ui_compact, style.font_scale))
                .color(fg)
                .truncate(),
        )
        .child(spacer());

    if let Some(right_txt) = spec.trailing
        && !right_txt.is_empty()
    {
        item = item.child(
            text(right_txt)
                .font(scale_text_style(kit.ty.small, style.font_scale))
                .color(if spec.selected {
                    kit.c.text_accent
                } else {
                    kit.c.text_muted
                }),
        );
    }

    item
}
