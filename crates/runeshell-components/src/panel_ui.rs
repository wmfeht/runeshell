//! Shared Strata-styled panel UI primitives (`WI-04`).
//!
//! Reusable across both native Rust components (e.g. [`crate::QuickPanel`]) and the Wave 2 Luau
//! `ViewNode` renderer (`ui.panel_hero`, `ui.section_header`, `ui.separator`, `ui.toggle`,
//! `ui.segmented`, `ui.slider`, `ui.button`, `ui.menu_row`).

use rune::{Color, Cursor, Drag, El, TextStyle, Tx, col, el, row, spacer, text};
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

/// Wraps panel body children in a standard Omarchy / Strata panel card frame (`1px` border,
/// elevated surface fill, configurable corner radius, optional glow shadow).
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
    let kit = &look.kit;
    let mut card = col()
        .key(key)
        .role("dialog")
        .label(a11y_label)
        .w(width)
        .padding(14.0)
        .gap(10.0)
        .radius(corner_radius)
        .fill(kit.alpha(kit.c.bg_base, 0.96))
        .border(border_width, kit.c.border_base)
        .children(children);

    if look.glow.on {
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
    let kit = &look.kit;
    let hero_metrics = BarMetrics {
        icon_canvas: 36.0,
        icon_size: 24.0,
        icon_font: 26.0,
        ..BarMetrics::default()
    };

    let mut text_col = col().gap(2.0).child(
        text(title)
            .font(look.ty.title)
            .color(kit.c.text_strong)
            .truncate(),
    );
    if let Some(sub) = subtitle
        && !sub.is_empty()
    {
        text_col = text_col.child(
            text(sub)
                .font(kit.ty.small)
                .color(kit.c.text_muted)
                .truncate(),
        );
    }

    let mut hero = row().key(key).w_full().gap(10.0).items_center();

    if let Some(g) = glyph {
        hero = hero.child(
            el().size(40.0, 40.0)
                .center()
                .radius(look.round(6.0))
                .fill(kit.alpha(kit.c.bg_accent, 0.14))
                .border(1.0, kit.alpha(kit.c.bg_accent, 0.28))
                .child(optical_glyph(g, &hero_metrics, kit.c.text_accent)),
        );
    }

    hero = hero.child(text_col).child(spacer());
    if let Some(right) = trailing {
        hero = hero.child(right);
    }
    hero
}

/// Compact muted section header row with optional trailing label or control.
#[must_use]
pub fn panel_section_header(key: &str, title: &str, trailing: Option<El>, look: &Look) -> El {
    let kit = &look.kit;
    let mut header = row()
        .key(key)
        .w_full()
        .py(2.0)
        .items_center()
        .child(
            text(title.to_ascii_uppercase())
                .font(TextStyle::new(10.5, 600.0).tracking(0.6))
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
    let kit = &look.kit;
    let track_w = 34.0;
    let track_h = 18.0;
    let knob_d = 12.0;
    let knob_x = if checked { track_w - knob_d - 3.0 } else { 3.0 };

    let track_fill = if checked {
        kit.c.bg_accent
    } else {
        kit.c.layer_02
    };
    let knob_fill = if checked { kit.c.knob_on } else { kit.c.knob };

    let pill = el()
        .size(track_w, track_h)
        .radius(track_h * 0.5)
        .fill(track_fill)
        .border(
            1.0,
            if checked {
                kit.c.bg_accent
            } else {
                kit.c.border_muted
            },
        )
        .child(
            el().absolute(knob_x, (track_h - knob_d) * 0.5)
                .size(knob_d, knob_d)
                .radius(knob_d * 0.5)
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
        .radius(look.round(6.0))
        .hover_fill(kit.c.hover)
        .cursor(Cursor::Pointer)
        .on_press(on_toggle)
        .child(
            text(label)
                .font(kit.ty.ui_compact)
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
    let kit = &look.kit;
    let mut bar = row()
        .key(key)
        .role("radiogroup")
        .w_full()
        .padding(2.0)
        .gap(2.0)
        .items_center()
        .radius(look.round(6.0))
        .fill(kit.c.layer_01)
        .border(1.0, kit.c.border_muted);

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
            .radius(look.round(4.0))
            .fill(if active {
                kit.c.bg_accent
            } else {
                kit.alpha(kit.c.bg_base, 0.0)
            })
            .hover_fill(if active { kit.c.bg_accent } else { kit.c.hover })
            .cursor(Cursor::Pointer)
            .on_press(move |state: &mut S| cb(state, idx))
            .child(
                text(opt.label)
                    .font(kit.ty.small_medium)
                    .color(if active {
                        kit.c.text_inverse
                    } else {
                        kit.c.text_base
                    })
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
    let kit = &look.kit;
    let clamped = spec.value.clamp(0.0, 1.0);
    let track_w = spec.track_width.max(60.0);
    let track_h = 6.0;
    let hit_h = 20.0;
    let knob_d = 12.0;
    let fill_w = (track_w * clamped).clamp(0.0, track_w);
    let knob_x = (fill_w - knob_d * 0.5).clamp(0.0, (track_w - knob_d).max(0.0));

    let mut header = row()
        .w_full()
        .items_center()
        .child(
            text(spec.label)
                .font(kit.ty.small_medium)
                .color(kit.c.text_base),
        )
        .child(spacer());
    if let Some(val_txt) = spec.value_label {
        header = header.child(text(val_txt).font(kit.ty.small).color(kit.c.text_muted));
    }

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
                .radius(track_h * 0.5)
                .fill(kit.c.layer_02),
        )
        .child(
            el().absolute(0.0, (hit_h - track_h) * 0.5)
                .size(fill_w, track_h)
                .radius(track_h * 0.5)
                .fill(kit.c.bg_accent),
        );

    if spec.ticks >= 2 {
        for idx in 0..spec.ticks {
            let frac = idx as f32 / (spec.ticks - 1) as f32;
            let tx_pos = (frac * (track_w - 2.0)).clamp(0.0, track_w - 2.0);
            track = track.child(
                el().absolute(tx_pos, (hit_h - 2.0) * 0.5)
                    .size(2.0, 2.0)
                    .radius(1.0)
                    .fill(kit.alpha(kit.c.text_muted, 0.5)),
            );
        }
    }

    track = track.child(
        el().absolute(knob_x, (hit_h - knob_d) * 0.5)
            .size(knob_d, knob_d)
            .radius(knob_d * 0.5)
            .fill(kit.c.knob_on)
            .border(1.0, kit.c.border_strong),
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
    let kit = &look.kit;
    let (fill, hover, border, ink): (Color, Color, Color, Color) = match tone {
        ActionTone::Neutral => (
            kit.c.layer_01,
            kit.c.hover,
            kit.c.border_muted,
            kit.c.text_base,
        ),
        ActionTone::Accent => (
            kit.c.bg_accent,
            kit.c.submit_hover,
            kit.c.bg_accent,
            kit.c.text_inverse,
        ),
        ActionTone::Danger => (
            kit.c.danger.bg,
            kit.alpha(kit.c.danger.fg, 0.22),
            kit.c.danger.border,
            kit.c.danger.fg,
        ),
    };

    let metrics = BarMetrics::default();
    let mut btn = row()
        .key(key)
        .role("button")
        .label(label)
        .w_full()
        .h(32.0)
        .px(10.0)
        .gap(8.0)
        .items_center()
        .radius(look.round(6.0))
        .fill(fill)
        .hover_fill(hover)
        .press_scale(0.98)
        .border(1.0, border)
        .cursor(Cursor::Pointer)
        .on_press(on_press);

    if let Some(g) = glyph {
        btn = btn.child(optical_glyph(g, &metrics, ink));
    }

    btn.child(text(label).font(kit.ty.ui_compact).color(ink).truncate())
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
        .radius(look.round(5.0))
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
                .font(kit.ty.ui_compact)
                .color(fg)
                .truncate(),
        )
        .child(spacer());

    if let Some(right_txt) = spec.trailing
        && !right_txt.is_empty()
    {
        item = item.child(text(right_txt).font(kit.ty.small).color(if spec.selected {
            kit.c.text_accent
        } else {
            kit.c.text_muted
        }));
    }

    item
}
