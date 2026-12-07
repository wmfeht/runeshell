//! Strata-modeled reusable controls and layout primitives for the launcher Settings window.

use std::borrow::Cow;
use std::rc::Rc;

use rune::{
    Align, Color, Cursor, Drag, El, Key, KeyEvent, Phase, ScrollSpec, TextEdit, TextStyle, Tx,
    WheelEvent, col, el, row, text, text_input,
};
use rune_kit::{Placement, popover};
use startmenu_style::{IconName, Look, ScrollBar, ScrollBarLook, hinted};

use super::SettingsState;

pub const DISABLED_OPACITY: f32 = 0.45;
pub const SCROLLBAR_EDGE_INSET: f32 = 2.0;
pub const SCROLLBAR_END_INSET: f32 = 4.0;
const SLIDER_WIDTH: f32 = 176.0;
const FIELD_SLOT_WIDTH: f32 = 72.0;
const WHEEL_PITCH: f32 = 40.0;
const EPSILON: f64 = 1e-9;

/// Creates a Settings scrollbar shown whenever its viewport overflows and hidden when it fits.
#[must_use]
pub fn settings_bar() -> ScrollBar {
    ScrollBar::always()
}

/// Builds a Strata-styled [`ScrollBarLook`] for Settings scroll viewports with explicit edge/end
/// insets.
#[must_use]
pub fn settings_bar_look(look: &Look, edge: f32, ends: f32) -> ScrollBarLook {
    ScrollBarLook::from_startmenu_look(look).with_insets(edge, ends)
}

/// Bounded numeric range with step and display precision, matching Strata's slider/number-field `Range`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Range {
    min: f64,
    max: f64,
    step: f64,
    page: f64,
    decimals: u8,
}

impl Range {
    #[must_use]
    pub fn new(min: f64, max: f64, step: f64) -> Self {
        Self {
            min,
            max,
            step,
            page: step * 10.0,
            decimals: decimals_of(step),
        }
    }

    #[must_use]
    pub fn page(mut self, page: f64) -> Self {
        self.page = page.max(self.step);
        self
    }

    #[must_use]
    pub const fn min(self) -> f64 {
        self.min
    }

    #[must_use]
    pub const fn max(self) -> f64 {
        self.max
    }

    #[must_use]
    pub const fn step(self) -> f64 {
        self.step
    }

    #[must_use]
    pub fn page_steps(self) -> i32 {
        ((self.page / self.step).round() as i32).max(1)
    }

    #[must_use]
    pub const fn decimal_places(self) -> u8 {
        self.decimals
    }

    #[must_use]
    pub fn clamp(self, value: f64) -> f64 {
        if !value.is_finite() {
            return self.min;
        }
        self.round(value.clamp(self.min, self.max))
    }

    #[must_use]
    pub fn round(self, value: f64) -> f64 {
        let factor = 10_f64.powi(i32::from(self.decimals));
        let rounded = (value * factor).round() / factor;
        if rounded == 0.0 { 0.0 } else { rounded }
    }

    #[must_use]
    pub fn snap_to_grid(self, value: f64) -> f64 {
        if !value.is_finite() {
            return self.min;
        }
        let clamped = value.clamp(self.min, self.max);
        let k = ((clamped - self.min) / self.step).round();
        let on = self.min + k * self.step;
        let on = if on > self.max + EPSILON || (self.max - clamped).abs() < (on - clamped).abs() {
            self.max
        } else {
            on
        };
        self.clamp(on)
    }

    #[must_use]
    pub fn stepped(self, value: f64, steps: i32) -> f64 {
        let clamped = self.clamp(value);
        if steps == 0 {
            return clamped;
        }
        let at = (clamped - self.min) / self.step;
        let base = if steps > 0 {
            (at + EPSILON).floor()
        } else {
            (at - EPSILON).ceil()
        };
        self.clamp(self.min + (base + f64::from(steps)) * self.step)
    }

    #[must_use]
    pub fn fraction(self, value: f64) -> f64 {
        if !value.is_finite() || self.max <= self.min {
            return 0.0;
        }
        ((value - self.min) / (self.max - self.min)).clamp(0.0, 1.0)
    }

    #[must_use]
    pub fn at(self, frac: f64) -> f64 {
        if !frac.is_finite() {
            return self.min;
        }
        self.min + frac.clamp(0.0, 1.0) * (self.max - self.min)
    }

    #[must_use]
    pub fn format(self, value: f64) -> String {
        format!("{:.*}", usize::from(self.decimals), self.clamp(value))
    }
}

fn decimals_of(step: f64) -> u8 {
    let mut s = format!("{step:.6}");
    while s.ends_with('0') {
        s.pop();
    }
    s.split_once('.')
        .map_or(0, |(_, frac)| frac.len().min(6) as u8)
}

fn takes_wheel(w: &WheelEvent) -> bool {
    let m = w.mods;
    w.dy != 0.0 && !(m.ctrl || m.alt || m.cmd || m.logo)
}

fn wheel_notches(pending: &mut f32, dy: f32, precise: bool) -> f32 {
    if dy == 0.0 {
        return 0.0;
    }
    if !precise {
        return dy.signum();
    }
    *pending += dy / WHEEL_PITCH;
    let whole = pending.trunc();
    *pending -= whole;
    whole
}

/// Numeric text input with optional `-` / `+` steppers and blur commit.
#[derive(Clone, Debug)]
pub struct NumberFieldState {
    range: Range,
    suffix: String,
    value: f64,
    pub edit: TextEdit,
    invalid: bool,
    seen: bool,
    wheel: f32,
}

impl NumberFieldState {
    #[must_use]
    pub fn new(value: f64, range: Range) -> Self {
        let value = range.clamp(value);
        Self {
            range,
            suffix: String::new(),
            value,
            edit: TextEdit::new(range.format(value)),
            invalid: false,
            seen: false,
            wheel: 0.0,
        }
    }

    #[must_use]
    pub fn suffix(mut self, suffix: impl Into<String>) -> Self {
        self.suffix = suffix.into();
        self
    }

    #[must_use]
    pub const fn value(&self) -> f64 {
        self.value
    }

    #[must_use]
    pub const fn range(&self) -> Range {
        self.range
    }

    #[must_use]
    pub fn unit(&self) -> &str {
        &self.suffix
    }

    #[must_use]
    pub fn value_text(&self) -> String {
        format!("{}{}", self.range.format(self.value), self.suffix)
    }

    pub fn set_value(&mut self, value: f64) {
        self.value = self.range.clamp(value);
        self.show_value();
    }

    pub fn sync(&mut self, value: f64) {
        if !self.edit.focused {
            self.set_value(value);
        }
    }

    pub fn edited(&mut self) {
        self.invalid = self.parse().is_none();
    }

    fn parse(&self) -> Option<f64> {
        let mut t = self.edit.text.trim();
        let unit = self.suffix.trim();
        if !unit.is_empty()
            && let Some(rest) = t.strip_suffix(unit)
        {
            t = rest.trim_end();
        }
        let digits = t.strip_prefix(['-', '+']).unwrap_or(t);
        let negative = t.starts_with('-');
        let points = digits.chars().filter(|&c| c == '.').count();
        let numeric = !digits.is_empty()
            && digits.chars().all(|c| c.is_ascii_digit() || c == '.')
            && digits.chars().any(|c| c.is_ascii_digit())
            && points <= usize::from(self.range.decimal_places() > 0);
        if !numeric || (negative && self.range.min() >= 0.0) {
            return None;
        }
        let v = self.range.round(t.parse::<f64>().ok()?);
        (v >= self.range.min() && v <= self.range.max()).then_some(v)
    }

    pub fn commit_text(&mut self) -> Option<f64> {
        let moved = match self.parse() {
            Some(v) if (v - self.value).abs() > EPSILON => {
                self.value = v;
                true
            }
            _ => false,
        };
        self.show_value();
        moved.then_some(self.value)
    }

    pub fn step(&mut self, steps: i32) -> Option<f64> {
        let before = self.value;
        let _ = self.commit_text();
        self.value = self.range.stepped(self.value, steps);
        self.show_value();
        ((self.value - before).abs() > EPSILON).then_some(self.value)
    }

    pub fn jump_to_end(&mut self, max: bool) -> Option<f64> {
        let before = self.value;
        let _ = self.commit_text();
        self.value = if max {
            self.range.max()
        } else {
            self.range.min()
        };
        self.show_value();
        ((self.value - before).abs() > EPSILON).then_some(self.value)
    }

    pub fn wheel(&mut self, dy: f32, precise: bool) -> Option<f64> {
        let notches = wheel_notches(&mut self.wheel, dy, precise);
        if notches == 0.0 {
            return None;
        }
        self.step(notches as i32)
    }

    pub fn poll_blur(&mut self) -> Option<Option<f64>> {
        if self.edit.focused {
            self.seen = true;
            return None;
        }
        if !self.seen {
            return None;
        }
        self.seen = false;
        let prev = self.edit.text.clone();
        let moved = self.commit_text();
        (moved.is_some() || prev != self.edit.text).then_some(moved)
    }

    fn show_value(&mut self) {
        let formatted = self.range.format(self.value);
        if self.edit.text != formatted {
            self.edit.replace_text(formatted);
        }
        self.invalid = false;
    }
}

/// Interactive slider drag/step state, matching Strata's `SliderState`.
#[derive(Clone, Debug)]
pub struct SliderState {
    range: Range,
    value: f64,
    grab: Option<(f64, f32)>,
    width: f32,
}

impl SliderState {
    #[must_use]
    pub fn new(value: f64, range: Range) -> Self {
        Self {
            range,
            value: range.clamp(value),
            grab: None,
            width: 0.0,
        }
    }

    #[must_use]
    pub const fn value(&self) -> f64 {
        self.value
    }

    #[must_use]
    pub const fn range(&self) -> Range {
        self.range
    }

    #[must_use]
    pub const fn dragging(&self) -> bool {
        self.grab.is_some()
    }

    pub fn set_value(&mut self, value: f64) {
        self.value = self.range.clamp(value);
    }

    fn set_width(&mut self, w: f32) -> bool {
        let changed = (self.width - w).abs() > 0.01;
        self.width = w;
        changed
    }

    fn x_of(&self, value: f64, knob: f32) -> f32 {
        let travel = (self.width - knob).max(0.0);
        knob / 2.0 + self.range.fraction(value) as f32 * travel
    }

    fn value_at(&self, x: f32, knob: f32) -> f64 {
        let travel = (self.width - knob).max(1.0);
        self.range.at(f64::from((x - knob / 2.0) / travel))
    }

    fn drag_value(&self, x: f32, knob: f32, snaps: &[f64]) -> f64 {
        let raw = self.value_at(x, knob);
        let snap_within = 12.0;
        let near = snaps
            .iter()
            .map(|&s| (s, (self.x_of(s, knob) - self.x_of(raw, knob)).abs()))
            .filter(|&(_, d)| d < snap_within)
            .min_by(|a, b| a.1.total_cmp(&b.1));
        match near {
            Some((s, _)) => self.range.clamp(s),
            None => self.range.snap_to_grid(raw),
        }
    }

    fn move_to(&mut self, next: f64) -> bool {
        let next = self.range.clamp(next);
        if (next - self.value).abs() > EPSILON {
            self.value = next;
            true
        } else {
            false
        }
    }

    fn press(&mut self, x: f32, knob: f32, snaps: &[f64]) -> bool {
        let centre = self.x_of(self.value, knob);
        let on_knob = (x - centre).abs() <= knob / 2.0;
        self.grab = Some((self.value, if on_knob { x - centre } else { 0.0 }));
        if on_knob {
            return false;
        }
        let next = self.drag_value(x, knob, snaps);
        self.move_to(next)
    }

    fn drag(&mut self, x: f32, knob: f32, snaps: &[f64]) -> bool {
        let Some((_, offset)) = self.grab else {
            return false;
        };
        let next = self.drag_value(x - offset, knob, snaps);
        self.move_to(next)
    }

    fn release(&mut self, cancelled: bool) -> bool {
        let Some((start, _)) = self.grab.take() else {
            return false;
        };
        if cancelled {
            self.move_to(start)
        } else {
            false
        }
    }

    fn step(&mut self, steps: i32) -> bool {
        let next = self.range.stepped(self.value, steps);
        self.move_to(next)
    }

    fn jump_to_end(&mut self, max: bool) -> bool {
        let next = if max {
            self.range.max()
        } else {
            self.range.min()
        };
        self.move_to(next)
    }
}

/// Paired state for a Strata slider and direct numeric input box.
#[derive(Clone, Debug)]
pub struct SliderFieldState {
    pub slider: SliderState,
    pub field: NumberFieldState,
}

impl SliderFieldState {
    #[must_use]
    pub fn new(value: f64, range: Range, suffix: impl Into<String>) -> Self {
        Self {
            slider: SliderState::new(value, range),
            field: NumberFieldState::new(value, range).suffix(suffix),
        }
    }

    #[must_use]
    pub fn focused(&self) -> bool {
        self.field.edit.focused
    }

    pub fn sync(&mut self, value: f64) {
        if !self.slider.dragging() {
            self.slider.set_value(value);
        }
        self.field.sync(value);
    }

    pub fn set_from_slider(&mut self, value: f64) {
        self.field.set_value(value);
    }

    pub fn set_from_field(&mut self, value: f64) {
        self.slider.set_value(value);
    }
}

/// Mixes two linear Rune colors in sRGB space (matching Strata's `controls::mix_srgb`).
#[must_use]
pub fn mix_srgb(base: Color, other: Color, t: f32) -> Color {
    let ch = |a: f32, b: f32| {
        let sa = rune::color::srgb_encode(a);
        let sb = rune::color::srgb_encode(b);
        rune::color::srgb_decode(sa + (sb - sa) * t)
    };
    Color {
        r: ch(base.r, other.r),
        g: ch(base.g, other.g),
        b: ch(base.b, other.b),
        a: base.a + (other.a - base.a) * t,
    }
}

/// Hinted body text style matching Strata's Settings dialog typography.
#[must_use]
pub fn body_font(look: &Look) -> TextStyle {
    hinted(look.kit.ty.ui)
}

/// Hinted row and navigation title style (`weight: 600.0`, matching Strata's `fonts::title`).
#[must_use]
pub fn row_title_font(look: &Look) -> TextStyle {
    hinted(TextStyle {
        weight: 600.0,
        ..look.kit.ty.ui
    })
}

/// Hinted secondary description style matching Strata's Settings descriptions.
#[must_use]
pub fn row_desc_font(look: &Look) -> TextStyle {
    hinted(look.kit.ty.small)
}

/// Hinted uppercase section heading style (`weight: 700.0`, matching Strata's `fonts::heading`).
#[must_use]
pub fn section_heading_font(look: &Look) -> TextStyle {
    hinted(TextStyle {
        weight: 700.0,
        tracking: 1.5,
        ..look.ty.heading
    })
}

/// Hinted page header title style (`weight: 700.0`, matching Strata's `fonts::page_title`).
#[must_use]
pub fn page_title_font(look: &Look) -> TextStyle {
    hinted(TextStyle {
        weight: 700.0,
        ..look.ty.title
    })
}

/// Elevated card fill matching Strata's translucent surface formula when transparency is enabled,
/// and preserving rich dark-theme contrast (without washing cards toward lighter grey) when opaque.
#[must_use]
pub fn card_surface(look: &Look) -> Color {
    let bg = look.transparency.opaque(look.kit.c.bg_base);
    if look.transparency.enabled {
        let base = mix_srgb(bg, look.fill.muted, 0.25);
        return Color {
            a: (look.transparency.raised_alpha * 0.65).clamp(0.35, 0.88),
            ..base
        };
    }
    if !look.is_light {
        let layer = look.transparency.opaque(look.kit.c.layer_01);
        if bg != layer {
            return mix_srgb(bg, layer, 0.35);
        }
        return mix_srgb(bg, Color::BLACK, 0.14);
    }
    mix_srgb(bg, look.fill.muted, 0.25)
}

/// Subtle panel and divider border matching Strata's `controls::panel_border`.
#[must_use]
pub fn panel_border(look: &Look) -> Color {
    let border = look.kit.c.std_border;
    look.kit.alpha(border, border.a * 0.55)
}

/// Control outline border matching Strata's `controls::control_border`.
#[must_use]
pub fn control_border(look: &Look) -> Color {
    let border = look.kit.c.std_border;
    look.kit.alpha(border, border.a * 0.90)
}

/// Uppercase section heading above a settings card (`THEME`, `SHAPE`, `TRANSPARENCY`, etc.).
#[must_use]
pub fn section_heading(look: &Look, title: &str, first: bool) -> El {
    text(title.to_owned())
        .font(section_heading_font(look))
        .color(look.kit.c.text_muted)
        .px(4.0)
        .pt(if first { 0.0 } else { 24.0 })
        .pb(10.0)
}

/// Rounded settings card grouping related rows with 1px horizontal dividers.
#[must_use]
pub fn group_card(look: &Look, rows: Vec<Option<El>>) -> Option<El> {
    let visible: Vec<El> = rows.into_iter().flatten().collect();
    if visible.is_empty() {
        return None;
    }
    let border = panel_border(look);
    let mut card = col()
        .w_full()
        .min_w(0.0)
        .radius(look.round(10.0))
        .fill(card_surface(look))
        .border(1.0, border);
    for (idx, item) in visible.into_iter().enumerate() {
        let wrapped = if idx > 0 {
            col()
                .w_full()
                .min_w(0.0)
                .border_sides([1.0, 0.0, 0.0, 0.0], border)
                .child(item)
        } else {
            item
        };
        card = card.child(wrapped);
    }
    Some(card)
}

/// Descriptor for a single row inside a settings card.
#[derive(Clone, Copy)]
pub struct RowSpec<'a> {
    pub key: &'a str,
    pub title: &'a str,
    pub description: &'a str,
    pub indented: bool,
    pub disabled: bool,
    pub overridden: bool,
}

impl<'a> RowSpec<'a> {
    #[must_use]
    pub const fn new(key: &'a str, title: &'a str, description: &'a str) -> Self {
        Self {
            key,
            title,
            description,
            indented: false,
            disabled: false,
            overridden: false,
        }
    }

    #[must_use]
    pub const fn indented(mut self) -> Self {
        self.indented = true;
        self
    }

    #[must_use]
    pub const fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    #[must_use]
    pub const fn overridden(mut self, overridden: bool) -> Self {
        self.overridden = overridden;
        self
    }
}

/// Horizontal settings row with title + description on the left and a control on the right.
#[must_use]
pub fn option_row(look: &Look, spec: RowSpec<'_>, control: El) -> El {
    let c = &look.kit.c;
    let mut title_line = row().w_full().min_w(0.0).gap(look.space.xs).items_center();
    if spec.indented {
        title_line = title_line.child(look.icon_el(
            IconName::CornerDownRight,
            12.0,
            look.kit.alpha(c.icon_accent, 0.65),
        ));
    }
    title_line = title_line.child(
        text(spec.title.to_owned())
            .key(format!("settings-row-title-{}", spec.key))
            .font(row_title_font(look))
            .color(c.text_base)
            .shrink()
            .min_w(0.0)
            .truncate(),
    );
    if spec.overridden {
        title_line = title_line.child(
            el().key(format!("settings-override-dot-{}", spec.key))
                .size(6.0, 6.0)
                .radius(3.0)
                .fill(c.bg_accent)
                .a11y_hidden(),
        );
    }

    let mut copy = col()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(3.0)
        .child(title_line);
    if !spec.description.is_empty() {
        copy = copy.child(
            text(spec.description.to_owned())
                .font(row_desc_font(look))
                .color(c.text_muted)
                .wrap(),
        );
    }
    if spec.disabled {
        copy = copy.layer_opacity(DISABLED_OPACITY);
    }

    row()
        .key(format!("settings-row-{}", spec.key))
        .w_full()
        .min_w(0.0)
        .pl(if spec.indented { 28.0 } else { 18.0 })
        .pr(18.0)
        .py(15.0)
        .gap(look.space.xl)
        .items_center()
        .child(copy)
        .child(control)
}

/// Strata toggle switch (`46x24` track, `20x20` sliding thumb).
#[must_use]
pub fn switch_control(
    look: &Look,
    key: String,
    label: &str,
    checked: bool,
    disabled: bool,
    on_toggle: impl Fn(&mut SettingsState, bool, &mut Tx) + 'static,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let track_w = 46.0;
    let track_h = 24.0;
    let knob_size = 20.0;
    let inset = 2.0;
    let track_radius = look.round(24.0).min(track_h / 2.0);
    let knob_radius = look.round(20.0).min(knob_size / 2.0);

    let (track_fill, track_border, track_hover, knob_fill) = if checked {
        (
            kit.alpha(c.bg_accent, 0.25),
            kit.alpha(c.bg_accent, 0.65),
            kit.alpha(c.bg_accent, 0.32),
            c.bg_accent,
        )
    } else {
        (look.fill.muted, c.border_strong, c.hover, c.text_muted)
    };
    let knob_x = if checked {
        track_w - inset - knob_size
    } else {
        inset
    };

    let knob = el()
        .key("thumb")
        .size(knob_size, knob_size)
        .absolute(knob_x, inset)
        .radius(knob_radius)
        .fill(knob_fill)
        .motion(kit.motion.control)
        .a11y_hidden();

    let mut track = el()
        .key(key)
        .role("switch")
        .label(label.to_owned())
        .checked(checked)
        .size(track_w, track_h)
        .radius(track_radius)
        .fill(track_fill)
        .border(1.0, track_border)
        .focus_ring(2.0, 2.0, c.border_focus)
        .focusable(!disabled)
        .disabled(disabled)
        .motion(kit.motion.control)
        .child(knob);

    if disabled {
        track = track.layer_opacity(DISABLED_OPACITY);
    } else {
        track = track
            .cursor(Cursor::Pointer)
            .hover(track_hover)
            .press_on_return()
            .on_press_tx(move |s: &mut SettingsState, tx: &mut Tx| {
                on_toggle(s, !checked, tx);
            });
    }
    track
}

/// Settings row containing a Strata [`switch_control`].
#[must_use]
pub fn switch_row(
    look: &Look,
    spec: RowSpec<'_>,
    checked: bool,
    on_toggle: impl Fn(&mut SettingsState, bool, &mut Tx) + 'static,
) -> El {
    let toggle = switch_control(
        look,
        format!("settings-switch-{}", spec.key),
        spec.title,
        checked,
        spec.disabled,
        on_toggle,
    );
    option_row(look, spec, toggle)
}

/// Renders a Strata numeric input with optional `-` / `+` stepper buttons.
#[must_use]
#[expect(
    clippy::too_many_arguments,
    reason = "explicit field wiring keeps control stateless"
)]
pub fn number_field_el(
    state: &SettingsState,
    look: &Look,
    key: &'static str,
    label: &'static str,
    get: fn(&SettingsState) -> &NumberFieldState,
    get_mut: fn(&mut SettingsState) -> &mut NumberFieldState,
    steppers: bool,
    disabled: bool,
    on_change: fn(&mut SettingsState, f64, &mut Tx),
) -> El {
    let st = get(state);
    let k = &look.kit;
    let c = &k.c;
    let range = st.range();
    let font = k.ty.ui_compact;
    let height = 32.0;
    let focused = st.edit.focused && !disabled;
    let invalid = st.invalid && !disabled;
    let ink = if invalid && k.invalid_text {
        c.danger.fg
    } else {
        c.text_base
    };
    let digits = [range.format(range.min()), range.format(range.max())]
        .iter()
        .map(|t| rune::text::advance(t, font))
        .fold(0.0_f32, f32::max);

    let mut field = text_input(&st.edit, font)
        .single_line()
        .key(format!("{key}-input"))
        .label(label.to_owned())
        .w((digits.ceil() + look.space.xs).max(32.0))
        .align(Align::Center)
        .color(ink)
        .caret(ink, k.selection())
        .spellcheck(false)
        .invalid(invalid);

    if disabled {
        field = field.disabled(true);
    } else {
        field = field
            .on_edit(move |s: &mut SettingsState| &mut get_mut(s).edit)
            .on_input_change(move |s: &mut SettingsState, _: &mut Tx| get_mut(s).edited())
            .on_input_key(move |s: &mut SettingsState, ev: &KeyEvent, tx: &mut Tx| {
                let m = ev.mods;
                if m.shift || m.alt || m.logo || m.cmd {
                    return false;
                }
                let st = get_mut(s);
                let page = st.range().page_steps();
                let moved = if m.ctrl {
                    match ev.key {
                        Key::Home | Key::PageDown => st.jump_to_end(false),
                        Key::End | Key::PageUp => st.jump_to_end(true),
                        _ => return false,
                    }
                } else {
                    match ev.key {
                        Key::Enter => st.commit_text(),
                        Key::Up => st.step(1),
                        Key::Down => st.step(-1),
                        Key::PageUp => st.step(page),
                        Key::PageDown => st.step(-page),
                        _ => return false,
                    }
                };
                if let Some(v) = moved {
                    on_change(s, v, tx);
                }
                true
            });
    }

    let mut value_box = row()
        .min_w(42.0)
        .px(look.space.sm)
        .gap(look.space.xxs)
        .center()
        .child(field);
    if !st.unit().is_empty() {
        value_box = value_box.child(
            text(st.unit().to_owned())
                .font(font)
                .color(c.text_muted)
                .a11y_hidden(),
        );
    }

    let at_min = st.value() <= range.min() + EPSILON;
    let at_max = st.value() >= range.max() - EPSILON;
    let border_color = if disabled {
        c.border_disabled
    } else if invalid {
        c.danger.fg
    } else if focused {
        c.border_focus
    } else {
        c.border_strong
    };

    let stepper_btn = |up: bool, at_end: bool| {
        let glyph = if up { IconName::Plus } else { IconName::Minus };
        let off = disabled || at_end;
        let divider = if disabled {
            c.border_disabled
        } else {
            c.border_strong
        };
        let sides = if up {
            [0.0, 0.0, 0.0, 1.0]
        } else {
            [0.0, 1.0, 0.0, 0.0]
        };
        let mut b = el()
            .key(format!(
                "{key}-{}",
                if up { "increase" } else { "decrease" }
            ))
            .role("button")
            .w(32.0)
            .h(height - 2.0)
            .border_sides(sides, divider)
            .center()
            .child(look.icon_el(glyph, 14.0, if off { c.icon_faint } else { c.icon_accent }))
            .a11y_hidden();
        if !off {
            b = b
                .cursor(Cursor::Pointer)
                .hit()
                .hover(c.hover)
                .press(c.pressed)
                .focusable(false)
                .on_press_tx(move |s: &mut SettingsState, tx: &mut Tx| {
                    if let Some(v) = get_mut(s).step(if up { 1 } else { -1 }) {
                        on_change(s, v, tx);
                    }
                });
        }
        b
    };

    let mut frame = row()
        .role("textbox")
        .h(height)
        .items_center()
        .children(steppers.then(|| stepper_btn(false, at_min)))
        .child(value_box)
        .children(steppers.then(|| stepper_btn(true, at_max)))
        .radius(look.round(8.0))
        .fill(if disabled {
            c.surface_disabled
        } else {
            look.fill.muted
        })
        .border(1.0, border_color);

    if disabled {
        frame = frame.layer_opacity(DISABLED_OPACITY);
    } else if invalid {
        frame = frame.outline(2.0, -2.0, c.danger.fg);
    } else if focused {
        frame = frame.outline(2.0, -2.0, c.border_focus);
    }

    let mut spin = el()
        .key(key)
        .role("spinbutton")
        .label(label.to_owned())
        .range_value(st.value(), range.min(), range.max())
        .range_step(range.step())
        .a11y_value(st.value_text())
        .invalid(invalid)
        .child(frame);

    if disabled {
        return spin.disabled(true);
    }

    spin = spin
        .on_step(move |s: &mut SettingsState, steps: i32, tx: &mut Tx| {
            if let Some(v) = get_mut(s).step(steps) {
                on_change(s, v, tx);
            }
        })
        .focusable(false)
        .on_wheel(move |s: &mut SettingsState, w: WheelEvent, tx: &mut Tx| {
            if !takes_wheel(&w) {
                return false;
            }
            if let Some(v) = get_mut(s).wheel(w.dy, w.precise) {
                on_change(s, v, tx);
            }
            true
        });

    spin
}

/// Renders a paired Strata slider + inline numeric text box (used for Transparency controls).
#[must_use]
#[expect(
    clippy::too_many_arguments,
    reason = "explicit slider-field wiring avoids macro boilerplate"
)]
pub fn slider_field_el(
    state: &SettingsState,
    look: &Look,
    key: &'static str,
    label: &'static str,
    get: fn(&SettingsState) -> &SliderFieldState,
    get_mut: fn(&mut SettingsState) -> &mut SliderFieldState,
    snaps: &'static [f64],
    disabled: bool,
    on_change: fn(&mut SettingsState, f64, &mut Tx),
) -> El {
    let pair = get(state);
    let st = &pair.slider;
    let k = &look.kit;
    let c = &k.c;
    let range = st.range();
    let value = st.value();

    let height = 24.0;
    let knob = 16.0;
    let track = 6.0;
    let tick = 4.0;
    let mid = height / 2.0;
    let w = st.width;
    let x = st.x_of(value, knob);

    let mut slider = el()
        .key(key)
        .role("slider")
        .label(label.to_owned())
        .a11y_value(pair.field.value_text())
        .w_full()
        .h(height)
        .min_w(knob)
        .range_value(value, range.min(), range.max())
        .range_step(range.step())
        .on_layout_tx(move |s: &mut SettingsState, r: [f32; 4], tx: &mut Tx| {
            if !get_mut(s).slider.set_width(r[2]) {
                tx.live_only();
            }
        });

    let track_y = mid - track / 2.0;
    let track_radius = look.round(999.0).min(track / 2.0);
    let knob_radius = look.round(999.0).min(knob / 2.0);
    let track_fill = k.alpha(look.fill.muted, look.fill.muted.a * 0.72);
    let track_border = k.alpha(c.std_border, c.std_border.a * 0.68);

    slider = slider
        .child(
            el().key(format!("{key}-track"))
                .pin(Some(0.0), Some(track_y), None, None)
                .size(w, track)
                .radius(track_radius)
                .fill(track_fill)
                .border(1.0, track_border)
                .a11y_hidden(),
        )
        .child(
            el().key(format!("{key}-fill"))
                .pin(Some(0.0), Some(track_y), None, None)
                .size(x, track)
                .radius(track_radius)
                .fill(c.bg_accent)
                .a11y_hidden(),
        );

    for (i, &snap_val) in snaps.iter().enumerate() {
        let sx = st.x_of(range.clamp(snap_val), knob);
        slider = slider.child(
            el().key(format!("{key}-tick-{i}"))
                .pin(Some(sx - 0.5), Some(height - tick), None, None)
                .size(1.0, tick)
                .fill(c.text_muted)
                .a11y_hidden(),
        );
    }

    let knob_fill = if st.dragging() && !disabled {
        look.fill.highlight
    } else {
        look.transparency.opaque(c.surface_raised)
    };
    let mut knob_el = el()
        .key(format!("{key}-knob"))
        .pin(Some(x - knob / 2.0), Some(mid - knob / 2.0), None, None)
        .size(knob, knob)
        .radius(knob_radius)
        .fill(knob_fill)
        .border(2.0, c.border_active)
        .shadow(2.0, 7.0, k.alpha(c.bg_base, 0.7))
        .a11y_hidden();

    if !disabled {
        knob_el = knob_el.hover(look.fill.highlight);
        if st.dragging() {
            knob_el = knob_el.scale(1.15);
        }
    }
    slider = slider.child(knob_el);

    if disabled {
        slider = slider.disabled(true).layer_opacity(0.5);
    } else {
        slider = slider
            .cursor(Cursor::Pointer)
            .focusable(true)
            .focus_ring(2.0, 2.0, c.border_focus)
            .on_drag(move |s: &mut SettingsState, d: &mut Drag, tx: &mut Tx| {
                let moved = {
                    let sl = &mut get_mut(s).slider;
                    match d.phase {
                        Phase::Down => sl.press(d.x, knob, snaps),
                        Phase::Move => sl.drag(d.x, knob, snaps),
                        Phase::Up => sl.release(d.cancelled()),
                    }
                };
                if moved {
                    let v = get(s).slider.value();
                    get_mut(s).set_from_slider(v);
                    on_change(s, v, tx);
                }
            })
            .on_step(move |s: &mut SettingsState, steps: i32, tx: &mut Tx| {
                if get_mut(s).slider.step(steps) {
                    let v = get(s).slider.value();
                    get_mut(s).set_from_slider(v);
                    on_change(s, v, tx);
                }
            })
            .on_step_limit(move |s: &mut SettingsState, max: bool, tx: &mut Tx| {
                if get_mut(s).slider.jump_to_end(max) {
                    let v = get(s).slider.value();
                    get_mut(s).set_from_slider(v);
                    on_change(s, v, tx);
                }
            });
    }

    let field_el =
        number_field_for_slider(state, look, key, label, get, get_mut, disabled, on_change);

    row()
        .gap(look.space.md)
        .items_center()
        .child(row().w(SLIDER_WIDTH).items_center().child(slider))
        .child(
            row()
                .min_w(FIELD_SLOT_WIDTH)
                .justify_end()
                .items_center()
                .child(field_el),
        )
}

#[expect(
    clippy::too_many_arguments,
    reason = "mirrors slider_field_el accessors"
)]
fn number_field_for_slider(
    state: &SettingsState,
    look: &Look,
    key: &'static str,
    label: &'static str,
    get: fn(&SettingsState) -> &SliderFieldState,
    get_mut: fn(&mut SettingsState) -> &mut SliderFieldState,
    disabled: bool,
    on_change: fn(&mut SettingsState, f64, &mut Tx),
) -> El {
    let st = &get(state).field;
    let k = &look.kit;
    let c = &k.c;
    let range = st.range();
    let font = k.ty.ui_compact;
    let height = 32.0;
    let focused = st.edit.focused && !disabled;
    let invalid = st.invalid && !disabled;
    let ink = if invalid && k.invalid_text {
        c.danger.fg
    } else {
        c.text_base
    };
    let digits = [range.format(range.min()), range.format(range.max())]
        .iter()
        .map(|t| rune::text::advance(t, font))
        .fold(0.0_f32, f32::max);

    let mut field = text_input(&st.edit, font)
        .single_line()
        .key(format!("{key}-field-input"))
        .label(label.to_owned())
        .w((digits.ceil() + look.space.xs).max(30.0))
        .align(Align::Center)
        .color(ink)
        .caret(ink, k.selection())
        .spellcheck(false)
        .invalid(invalid);

    if disabled {
        field = field.disabled(true);
    } else {
        field = field
            .on_edit(move |s: &mut SettingsState| &mut get_mut(s).field.edit)
            .on_input_change(move |s: &mut SettingsState, _: &mut Tx| get_mut(s).field.edited())
            .on_input_key(move |s: &mut SettingsState, ev: &KeyEvent, tx: &mut Tx| {
                let m = ev.mods;
                if m.shift || m.alt || m.logo || m.cmd || m.ctrl {
                    return false;
                }
                let f = &mut get_mut(s).field;
                let page = f.range().page_steps();
                let moved = match ev.key {
                    Key::Enter => f.commit_text(),
                    Key::Up => f.step(1),
                    Key::Down => f.step(-1),
                    Key::PageUp => f.step(page),
                    Key::PageDown => f.step(-page),
                    _ => return false,
                };
                if let Some(v) = moved {
                    get_mut(s).set_from_field(v);
                    on_change(s, v, tx);
                }
                true
            });
    }

    let mut value_box = row()
        .min_w(40.0)
        .px(look.space.sm)
        .gap(look.space.xxs)
        .center()
        .child(field);
    if !st.unit().is_empty() {
        value_box = value_box.child(
            text(st.unit().to_owned())
                .font(font)
                .color(c.text_muted)
                .a11y_hidden(),
        );
    }

    let border_color = if disabled {
        c.border_disabled
    } else if invalid {
        c.danger.fg
    } else if focused {
        c.border_focus
    } else {
        c.border_strong
    };

    let mut frame = row()
        .key(format!("{key}-field"))
        .role("textbox")
        .h(height)
        .items_center()
        .child(value_box)
        .radius(look.round(8.0))
        .fill(if disabled {
            c.surface_disabled
        } else {
            look.fill.muted
        })
        .border(1.0, border_color);

    if disabled {
        frame = frame.layer_opacity(DISABLED_OPACITY);
    } else if invalid {
        frame = frame.outline(2.0, -2.0, c.danger.fg);
    } else if focused {
        frame = frame.outline(2.0, -2.0, c.border_focus);
    }
    frame
}

/// Callback executed when a dropdown choice or segmented toggle is picked.
pub type PickHandler = Rc<dyn Fn(&mut SettingsState, &mut Tx)>;

/// Segment label, active flag, and click handler.
pub type SegmentChoice = (&'static str, bool, PickHandler);

/// Option inside a Strata dropdown choice menu.
pub struct ChoiceOption {
    pub label: String,
    pub selected: bool,
    pub on_pick: PickHandler,
}

impl ChoiceOption {
    pub fn new(
        label: impl Into<String>,
        selected: bool,
        on_pick: impl Fn(&mut SettingsState, &mut Tx) + 'static,
    ) -> Self {
        Self {
            label: label.into(),
            selected,
            on_pick: Rc::new(on_pick),
        }
    }
}

/// Configuration for a Strata-modeled dropdown choice menu.
pub struct ChoiceSpec {
    pub id: Cow<'static, str>,
    pub title: Cow<'static, str>,
    pub current: String,
    pub disabled: bool,
    pub options: Vec<ChoiceOption>,
}

/// Strata-modeled choice menu trigger button + anchored popover list.
#[must_use]
pub fn choice_menu(
    state: &SettingsState,
    look: &Look,
    spec: ChoiceSpec,
    menu_layer: &mut Vec<El>,
) -> El {
    let ChoiceSpec {
        id,
        title,
        current,
        disabled,
        options,
    } = spec;
    let id_str = id.into_owned();
    let title_str = title.into_owned();
    let kit = &look.kit;
    let c = &kit.c;
    let is_open = !disabled && state.open_choice.as_deref() == Some(id_str.as_str());
    let toggle_key = format!("settings-choice-{id_str}-toggle");

    let (fill, border, ink) = if disabled {
        (c.surface_disabled, c.border_disabled, c.text_muted)
    } else if is_open {
        (look.fill.highlight, c.border_active, c.text_accent)
    } else {
        (look.fill.muted, control_border(look), c.text_base)
    };

    let mut toggle = row()
        .key(toggle_key.clone())
        .role("button")
        .label(title_str.clone())
        .description(current.clone())
        .checked(is_open)
        .min_w(160.0)
        .min_h(32.0)
        .px(12.0)
        .py(6.0)
        .gap(8.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(fill)
        .border(1.0, border)
        .focus_ring(2.0, -2.0, c.border_focus)
        .focusable(!disabled)
        .disabled(disabled)
        .child(
            el().grow(1.0)
                .center()
                .child(text(current).font(kit.ty.ui).color(ink).a11y_hidden()),
        )
        .child(look.icon_el(IconName::ChevronDown, 14.0, ink));

    if disabled {
        toggle = toggle.layer_opacity(DISABLED_OPACITY);
    } else {
        let id_toggle = id_str.clone();
        toggle = toggle
            .cursor(Cursor::Pointer)
            .hover(c.hover)
            .press(look.fill.highlight)
            .press_on_return()
            .on_press_tx(move |s: &mut SettingsState, _tx: &mut Tx| {
                s.font_picker.close();
                s.open_choice = if s.open_choice.as_deref() == Some(id_toggle.as_str()) {
                    None
                } else {
                    Some(id_toggle.clone())
                };
            });
    }

    if is_open {
        let rows: Vec<El> = options
            .into_iter()
            .enumerate()
            .map(|(idx, opt)| {
                let on_pick = opt.on_pick;
                let selected = opt.selected;
                let anchor = toggle_key.clone();
                row()
                    .key(format!("settings-choice-{id_str}-opt-{idx}"))
                    .role("menuitemradio")
                    .label(opt.label.clone())
                    .checked(selected)
                    .w_full()
                    .min_h(28.0)
                    .px(look.space.sm)
                    .py(look.space.xs)
                    .gap(10.0)
                    .items_center()
                    .radius(kit.radius.sm)
                    .hover(c.hover)
                    .cursor(Cursor::Pointer)
                    .focusable(true)
                    .focus_ring(2.0, -2.0, c.border_focus)
                    .press_on_return()
                    .on_press_tx(move |s: &mut SettingsState, tx: &mut Tx| {
                        s.open_choice = None;
                        on_pick(s, tx);
                        tx.focus(anchor.clone(), true);
                    })
                    .child(
                        text(opt.label)
                            .font(kit.ty.ui)
                            .color(c.text_base)
                            .grow(1.0)
                            .a11y_hidden(),
                    )
                    .children(selected.then(|| look.icon_el(IconName::Check, 15.0, c.icon_accent)))
            })
            .collect();

        let anchor_dismiss = toggle_key.clone();
        let list = col()
            .w_full()
            .min_w(0.0)
            .padding(look.space.xs)
            .gap(look.space.xxs)
            .children(rows);

        let body = col()
            .key(format!("settings-choice-{id_str}-menu"))
            .role("menu")
            .label(title_str)
            .min_w(176.0)
            .max_h(280.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .modal_tx(true, move |s: &mut SettingsState, tx: &mut Tx| {
                s.open_choice = None;
                tx.focus(anchor_dismiss.clone(), true);
            })
            .child(list);

        let mut surface = popover::raised(kit, body, kit.radius.md);
        if look.transparency.enabled {
            surface = surface
                .fill(look.transparency.overlay_color(c.surface_raised))
                .border(
                    1.0,
                    look.transparency
                        .frosted_border(kit.alpha(c.std_border, 0.5)),
                );
        } else {
            surface = surface.border(1.0, c.border_base);
        }
        if look.transparency.frosted_glass {
            surface = surface.backdrop_blur(look.transparency.backdrop_blur);
        }

        menu_layer.push(popover::anchored(
            kit,
            surface,
            &toggle_key,
            Placement::Bottom,
            look.space.xs,
        ));
    }

    toggle
}

/// Strata-modeled segmented toggle strip (`All` | `Light` | `Dark`).
#[must_use]
pub fn segmented_toggles(look: &Look, key_prefix: &'static str, choices: Vec<SegmentChoice>) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let mut strip = row()
        .padding(2.0)
        .gap(2.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(look.fill.muted)
        .border(1.0, panel_border(look));

    for (idx, (label, active, on_pick)) in choices.into_iter().enumerate() {
        let (fill, ink) = if active {
            (kit.alpha(c.bg_accent, 0.20), c.text_accent)
        } else {
            (Color::TRANSPARENT, c.text_muted)
        };
        let btn = row()
            .key(format!("{key_prefix}-{idx}"))
            .role("button")
            .label(label.to_owned())
            .checked(active)
            .px(10.0)
            .py(4.0)
            .center()
            .radius(look.round(6.0))
            .fill(fill)
            .hover(if active {
                kit.alpha(c.bg_accent, 0.24)
            } else {
                c.hover
            })
            .cursor(Cursor::Pointer)
            .focusable(true)
            .focus_ring(2.0, -2.0, c.border_focus)
            .press_on_return()
            .on_press_tx(move |s: &mut SettingsState, tx: &mut Tx| on_pick(s, tx))
            .child(
                text(label.to_owned())
                    .font(kit.ty.small_medium)
                    .color(ink)
                    .a11y_hidden(),
            );
        strip = strip.child(btn);
    }

    strip
}

/// Compact Strata-styled search field with clear button.
#[must_use]
pub fn search_field(
    state: &SettingsState,
    look: &Look,
    key: &'static str,
    placeholder: &'static str,
    get: fn(&SettingsState) -> &TextEdit,
    get_mut: fn(&mut SettingsState) -> &mut TextEdit,
    width: Option<f32>,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let edit = get(state);
    let has_text = !edit.text.is_empty();

    let field = text_input(edit, kit.ty.ui_compact)
        .single_line()
        .key(key)
        .label(placeholder.to_owned())
        .placeholder(placeholder.to_owned(), c.text_weak)
        .color(c.text_base)
        .caret(c.text_accent, kit.selection())
        .spellcheck(false)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .on_edit(move |s: &mut SettingsState| get_mut(s));

    let mut box_el = row()
        .h(32.0)
        .px(10.0)
        .gap(8.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(look.fill.muted)
        .border(
            1.0,
            if edit.focused {
                c.border_focus
            } else {
                control_border(look)
            },
        )
        .child(look.icon_el(IconName::Search, 14.0, c.icon_muted))
        .child(field);

    if has_text {
        box_el = box_el.child(
            row()
                .key(format!("{key}-clear"))
                .role("button")
                .label("Clear search")
                .size(20.0, 20.0)
                .center()
                .radius(look.round(4.0))
                .hover(c.hover)
                .cursor(Cursor::Pointer)
                .on_press_tx(move |s: &mut SettingsState, _tx: &mut Tx| get_mut(s).clear())
                .child(look.icon_el(IconName::Close, 12.0, c.icon_muted)),
        );
    }

    if let Some(w) = width {
        box_el.w(w)
    } else {
        box_el.w_full()
    }
}

/// Owned segment choice entry for dynamic segmented toggle strips.
pub type OwnedSegmentChoice = (String, bool, PickHandler);

/// Strata-modeled segmented toggle strip supporting dynamic labels and keys.
#[must_use]
pub fn segmented_toggles_owned(
    look: &Look,
    key_prefix: &str,
    choices: Vec<OwnedSegmentChoice>,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let mut strip = row()
        .padding(2.0)
        .gap(2.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(look.fill.muted)
        .border(1.0, panel_border(look));

    for (idx, (label, active, on_pick)) in choices.into_iter().enumerate() {
        let (fill, ink) = if active {
            (kit.alpha(c.bg_accent, 0.20), c.text_accent)
        } else {
            (Color::TRANSPARENT, c.text_muted)
        };
        let btn = row()
            .key(format!("{key_prefix}-{idx}"))
            .role("button")
            .label(label.clone())
            .checked(active)
            .px(10.0)
            .py(4.0)
            .center()
            .radius(look.round(6.0))
            .fill(fill)
            .hover(if active {
                kit.alpha(c.bg_accent, 0.24)
            } else {
                c.hover
            })
            .cursor(Cursor::Pointer)
            .focusable(true)
            .focus_ring(2.0, -2.0, c.border_focus)
            .press_on_return()
            .on_press_tx(move |s: &mut SettingsState, tx: &mut Tx| on_pick(s, tx))
            .child(
                text(label)
                    .font(kit.ty.small_medium)
                    .color(ink)
                    .a11y_hidden(),
            );
        strip = strip.child(btn);
    }

    strip
}

/// Compact Strata action button (optionally accented or destructive).
#[must_use]
pub fn action_button(
    look: &Look,
    key: String,
    label: impl Into<String>,
    icon: Option<IconName>,
    accent: bool,
    disabled: bool,
    on_press: impl Fn(&mut SettingsState, &mut Tx) + 'static,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let label_str = label.into();
    let (fill, border, ink, hover) = if disabled {
        (
            c.surface_disabled,
            c.border_disabled,
            c.text_muted,
            c.surface_disabled,
        )
    } else if accent {
        (
            kit.alpha(c.bg_accent, 0.18),
            kit.alpha(c.bg_accent, 0.55),
            c.text_accent,
            kit.alpha(c.bg_accent, 0.26),
        )
    } else {
        (look.fill.muted, control_border(look), c.text_base, c.hover)
    };

    let mut btn = row()
        .key(key)
        .role("button")
        .label(label_str.clone())
        .min_h(30.0)
        .px(11.0)
        .py(5.0)
        .gap(6.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(fill)
        .border(1.0, border)
        .focusable(!disabled)
        .disabled(disabled)
        .focus_ring(2.0, -2.0, c.border_focus);

    if let Some(icon_name) = icon {
        btn = btn.child(look.icon_el(icon_name, 14.0, ink));
    }
    btn = btn.child(
        text(label_str)
            .font(kit.ty.small_medium)
            .color(ink)
            .a11y_hidden(),
    );

    if disabled {
        btn.layer_opacity(DISABLED_OPACITY)
    } else {
        btn.cursor(Cursor::Pointer)
            .hover(hover)
            .press(c.pressed)
            .press_on_return()
            .on_press_tx(on_press)
    }
}

/// Compact square Strata icon-only button for inline list actions (reorder, remove, settings).
#[must_use]
pub fn icon_button(
    look: &Look,
    key: String,
    label: impl Into<String>,
    icon_name: IconName,
    disabled: bool,
    on_press: impl Fn(&mut SettingsState, &mut Tx) + 'static,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let ink = if disabled { c.text_weak } else { c.text_muted };
    let btn = el()
        .key(key)
        .role("button")
        .label(label.into())
        .size(26.0, 26.0)
        .center()
        .radius(look.round(6.0))
        .fill(Color::TRANSPARENT)
        .border(
            1.0,
            if disabled {
                Color::TRANSPARENT
            } else {
                panel_border(look)
            },
        )
        .focusable(!disabled)
        .disabled(disabled)
        .focus_ring(2.0, -2.0, c.border_focus)
        .child(look.icon_el(icon_name, 13.0, ink));

    if disabled {
        btn.layer_opacity(DISABLED_OPACITY)
    } else {
        btn.cursor(Cursor::Pointer)
            .hover(c.hover)
            .press(c.pressed)
            .press_on_return()
            .on_press_tx(on_press)
    }
}

/// Visual tone for [`badge_pill`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BadgeTone {
    Accent,
    Muted,
    Danger,
}

/// Compact status pill badge (`Active`, `Disabled`, `Error`, match count).
#[must_use]
pub fn badge_pill(look: &Look, label: impl Into<String>, tone: BadgeTone) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let (fill, border, ink) = match tone {
        BadgeTone::Accent => (
            kit.alpha(c.bg_accent, 0.16),
            kit.alpha(c.bg_accent, 0.45),
            c.text_accent,
        ),
        BadgeTone::Muted => (look.fill.muted, panel_border(look), c.text_muted),
        BadgeTone::Danger => (c.danger.bg, c.danger.border, c.danger.fg),
    };
    row()
        .px(8.0)
        .py(2.0)
        .items_center()
        .radius(look.round(999.0).min(10.0))
        .fill(fill)
        .border(1.0, border)
        .child(text(label.into()).font(kit.ty.small_medium).color(ink))
}

/// Dynamic single-line text input backed by `SettingsState::text_edits` for schema-driven string
/// fields and list editors. Always renders authoritative `current_value` whenever not focused so
/// reloads, resets, and row deletions never display stale cached text.
#[must_use]
#[expect(
    clippy::too_many_arguments,
    reason = "stateless text input builder mirrors search_field / slider_field_el"
)]
pub fn keyed_text_field(
    state: &SettingsState,
    look: &Look,
    field_key: String,
    label: String,
    placeholder: String,
    current_value: &str,
    width: f32,
    on_commit: impl Fn(&mut SettingsState, String, &mut Tx) + 'static,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let fallback = TextEdit::new(current_value);
    let edit = match state.text_edits.get(&field_key) {
        Some(cached) if cached.focused => cached,
        _ => &fallback,
    };
    let focused = edit.focused;

    let key_edit = field_key.clone();
    let key_change = field_key.clone();
    let key_submit = field_key.clone();
    let initial_for_edit = current_value.to_owned();
    let initial_for_change = current_value.to_owned();
    let on_commit = Rc::new(on_commit);
    let on_commit_enter = Rc::clone(&on_commit);

    let input = text_input(edit, kit.ty.ui_compact)
        .single_line()
        .key(format!("settings-text-{field_key}"))
        .label(label)
        .placeholder(placeholder, c.text_weak)
        .color(c.text_base)
        .caret(c.text_accent, kit.selection())
        .spellcheck(false)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .on_edit(move |s: &mut SettingsState| {
            let entry = s
                .text_edits
                .entry(key_edit.clone())
                .or_insert_with(|| TextEdit::new(&initial_for_edit));
            if !entry.focused && entry.text != initial_for_edit {
                entry.replace_text(initial_for_edit.clone());
            }
            entry
        })
        .on_input_change(move |s: &mut SettingsState, tx: &mut Tx| {
            let text_val = s
                .text_edits
                .entry(key_change.clone())
                .or_insert_with(|| TextEdit::new(&initial_for_change))
                .text
                .clone();
            on_commit(s, text_val, tx);
        })
        .on_input_key(move |s: &mut SettingsState, ev: &KeyEvent, tx: &mut Tx| {
            if ev.key == Key::Enter {
                if let Some(ed) = s.text_edits.get(&key_submit) {
                    let val = ed.text.clone();
                    on_commit_enter(s, val, tx);
                }
                return true;
            }
            false
        });

    row()
        .w(width)
        .h(32.0)
        .px(10.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(look.fill.muted)
        .border(
            1.0,
            if focused {
                c.border_focus
            } else {
                control_border(look)
            },
        )
        .child(input)
}

/// Transient draft text input backed by `SettingsState::draft_edits` (retains typed text across
/// blur until explicitly committed by an adjacent "Add" button or cleared on reload/reset).
#[must_use]
pub fn keyed_draft_text_field(
    state: &SettingsState,
    look: &Look,
    draft_key: String,
    label: String,
    placeholder: String,
    width: f32,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let fallback = TextEdit::new("");
    let edit = state.draft_edits.get(&draft_key).unwrap_or(&fallback);
    let focused = edit.focused;

    let key_edit = draft_key.clone();
    let input = text_input(edit, kit.ty.ui_compact)
        .single_line()
        .key(format!("settings-text-{draft_key}"))
        .label(label)
        .placeholder(placeholder, c.text_weak)
        .color(c.text_base)
        .caret(c.text_accent, kit.selection())
        .spellcheck(false)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .on_edit(move |s: &mut SettingsState| {
            s.draft_edits
                .entry(key_edit.clone())
                .or_insert_with(|| TextEdit::new(""))
        });

    row()
        .w(width)
        .h(32.0)
        .px(10.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(look.fill.muted)
        .border(
            1.0,
            if focused {
                c.border_focus
            } else {
                control_border(look)
            },
        )
        .child(input)
}

/// Dynamic numeric `- value +` stepper control (used for border widths, margins, timeouts, and
/// schema-driven Int/Float fields without requiring static function pointers).
#[must_use]
#[expect(
    clippy::too_many_arguments,
    reason = "reusable numeric stepper mirroring number_field_el with disabled support"
)]
pub fn keyed_number_stepper(
    look: &Look,
    key: String,
    label: String,
    value: f64,
    range: Range,
    unit: &str,
    disabled: bool,
    on_change: impl Fn(&mut SettingsState, f64, &mut Tx) + 'static,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let clamped = range.clamp(value);
    let can_dec = !disabled && clamped > range.min() + EPSILON;
    let can_inc = !disabled && clamped < range.max() - EPSILON;
    let on_change = Rc::new(on_change);
    let on_dec = Rc::clone(&on_change);
    let on_inc = Rc::clone(&on_change);

    let dec_val = range.stepped(clamped, -1);
    let inc_val = range.stepped(clamped, 1);

    let display = if unit.is_empty() {
        range.format(clamped)
    } else {
        format!("{}{}", range.format(clamped), unit)
    };

    let dec_btn = icon_button(
        look,
        format!("{key}-dec"),
        format!("Decrease {label}"),
        IconName::Minus,
        !can_dec,
        move |s, tx| on_dec(s, dec_val, tx),
    );
    let inc_btn = action_button(
        look,
        format!("{key}-inc"),
        "+",
        None,
        false,
        !can_inc,
        move |s, tx| on_inc(s, inc_val, tx),
    );

    let (readout_fill, readout_border, readout_ink) = if disabled {
        (c.surface_disabled, c.border_disabled, c.text_muted)
    } else {
        (look.fill.muted, control_border(look), c.text_base)
    };

    let control = row()
        .key(format!("{key}-stepper"))
        .disabled(disabled)
        .gap(6.0)
        .items_center()
        .child(dec_btn)
        .child(
            row()
                .min_w(64.0)
                .h(30.0)
                .px(8.0)
                .center()
                .radius(look.round(8.0))
                .fill(readout_fill)
                .border(1.0, readout_border)
                .child(text(display).font(kit.ty.ui_compact).color(readout_ink)),
        )
        .child(inc_btn);

    if disabled {
        control.layer_opacity(DISABLED_OPACITY)
    } else {
        control
    }
}

/// Dynamic slider + value readout backed by `SettingsState::slider_fields` for bounded schema
/// `Int`/`Float` controls. Always renders authoritative `value` unless actively dragging so
/// external updates, reloads, and resets never display stale cached values.
#[must_use]
#[expect(
    clippy::too_many_arguments,
    reason = "mirrors slider_field_el with owned key for dynamic schemas"
)]
pub fn keyed_slider_control(
    state: &SettingsState,
    look: &Look,
    key: String,
    label: String,
    value: f64,
    range: Range,
    unit: &str,
    on_change: impl Fn(&mut SettingsState, f64, &mut Tx) + 'static,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let clamped = range.clamp(value);
    let current = match state.slider_fields.get(&key) {
        Some(sf) if sf.slider.dragging() => sf.slider.value(),
        _ => clamped,
    };
    let frac = range.fraction(current) as f32;
    let knob = 16.0_f32;
    let track_h = 4.0_f32;

    let key_layout = key.clone();
    let key_drag = key.clone();
    let key_step = key.clone();
    let key_limit = key.clone();
    let unit_for_layout = unit.to_owned();
    let unit_for_drag = unit.to_owned();
    let unit_for_step = unit.to_owned();
    let unit_for_limit = unit.to_owned();
    let on_change = Rc::new(on_change);
    let on_drag_cb = Rc::clone(&on_change);
    let on_step_cb = Rc::clone(&on_change);
    let on_limit_cb = Rc::clone(&on_change);

    let track_w = SLIDER_WIDTH;
    let fill_w = (frac * (track_w - knob) + knob / 2.0).clamp(0.0, track_w);
    let knob_x = frac * (track_w - knob);

    let slider =
        el().key(format!("{key}-slider"))
            .role("slider")
            .label(label.clone())
            .size(track_w, 24.0)
            .cursor(Cursor::Pointer)
            .focusable(true)
            .focus_ring(2.0, 2.0, c.border_focus)
            .on_layout(move |s: &mut SettingsState, rect| {
                let entry = s
                    .slider_fields
                    .entry(key_layout.clone())
                    .or_insert_with(|| {
                        SliderFieldState::new(clamped, range, unit_for_layout.clone())
                    });
                entry.slider.set_width(rect[2]);
            })
            .on_drag(move |s: &mut SettingsState, d: &mut Drag, tx: &mut Tx| {
                let entry = s.slider_fields.entry(key_drag.clone()).or_insert_with(|| {
                    SliderFieldState::new(clamped, range, unit_for_drag.clone())
                });
                if !entry.slider.dragging() {
                    entry.sync(clamped);
                }
                if entry.slider.width <= 1.0 {
                    entry.slider.set_width(track_w);
                }
                let moved = match d.phase {
                    Phase::Down => entry.slider.press(d.x, knob, &[]),
                    Phase::Move => entry.slider.drag(d.x, knob, &[]),
                    Phase::Up => entry.slider.release(d.cancelled()),
                };
                if moved {
                    let v = entry.slider.value();
                    entry.set_from_slider(v);
                    on_drag_cb(s, v, tx);
                }
            })
            .on_step(move |s: &mut SettingsState, steps: i32, tx: &mut Tx| {
                let entry = s.slider_fields.entry(key_step.clone()).or_insert_with(|| {
                    SliderFieldState::new(clamped, range, unit_for_step.clone())
                });
                if !entry.slider.dragging() {
                    entry.sync(clamped);
                }
                if entry.slider.step(steps) {
                    let v = entry.slider.value();
                    entry.set_from_slider(v);
                    on_step_cb(s, v, tx);
                }
            })
            .on_step_limit(move |s: &mut SettingsState, max: bool, tx: &mut Tx| {
                let entry = s.slider_fields.entry(key_limit.clone()).or_insert_with(|| {
                    SliderFieldState::new(clamped, range, unit_for_limit.clone())
                });
                if !entry.slider.dragging() {
                    entry.sync(clamped);
                }
                if entry.slider.jump_to_end(max) {
                    let v = entry.slider.value();
                    entry.set_from_slider(v);
                    on_limit_cb(s, v, tx);
                }
            })
            .child(
                el().absolute(0.0, (24.0 - track_h) / 2.0)
                    .size(track_w, track_h)
                    .radius(track_h / 2.0)
                    .fill(look.fill.muted)
                    .border(1.0, panel_border(look))
                    .a11y_hidden(),
            )
            .child(
                el().absolute(0.0, (24.0 - track_h) / 2.0)
                    .size(fill_w, track_h)
                    .radius(track_h / 2.0)
                    .fill(c.bg_accent)
                    .a11y_hidden(),
            )
            .child(
                el().absolute(knob_x, (24.0 - knob) / 2.0)
                    .size(knob, knob)
                    .radius(knob / 2.0)
                    .fill(c.bg_accent)
                    .border(1.5, c.bg_base)
                    .a11y_hidden(),
            );

    let readout = if unit.is_empty() {
        range.format(current)
    } else {
        format!("{}{}", range.format(current), unit)
    };

    row().gap(look.space.md).items_center().child(slider).child(
        row()
            .min_w(58.0)
            .h(30.0)
            .px(8.0)
            .center()
            .radius(look.round(8.0))
            .fill(look.fill.muted)
            .border(1.0, control_border(look))
            .child(text(readout).font(kit.ty.ui_compact).color(c.text_base)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn negative_number_field_parsing_normalizes_negative_zero_and_rejects_out_of_range() {
        let offset_range = Range::new(-24.0, 24.0, 1.0);
        let mut field = NumberFieldState::new(0.0, offset_range).suffix("px");

        // Negative integer parses and commits cleanly.
        field.edit.replace_text("-6".to_owned());
        field.edited();
        assert!(!field.invalid);
        assert_eq!(field.commit_text(), Some(-6.0));
        assert_eq!(field.edit.text, "-6");
        assert_eq!(field.value_text(), "-6px");

        // Negative integer with unit suffix parses cleanly.
        field.edit.replace_text("-12px".to_owned());
        field.edited();
        assert!(!field.invalid);
        assert_eq!(field.commit_text(), Some(-12.0));
        assert_eq!(field.edit.text, "-12");
        assert_eq!(field.value_text(), "-12px");

        // "-0" normalizes to positive 0.0 and never formats as "-0" / "-0px".
        field.edit.replace_text("-0".to_owned());
        field.edited();
        assert!(!field.invalid);
        let committed = field.commit_text().expect("expected move from -12 to 0");
        assert_eq!(committed, 0.0);
        assert!(!committed.is_sign_negative());
        assert_eq!(field.edit.text, "0");
        assert_eq!(field.value_text(), "0px");

        // Out-of-range negative input is marked invalid and reverts on commit.
        field.edit.replace_text("-25".to_owned());
        field.edited();
        assert!(field.invalid);
        assert_eq!(field.commit_text(), None);
        assert!(!field.invalid);
        assert_eq!(field.value(), 0.0);
        assert_eq!(field.edit.text, "0");
    }

    #[test]
    fn range_and_slider_field_guard_nan_infinity_negative_zero_and_zero_span() {
        let range = Range::new(-12.0, 24.0, 1.0);
        assert_eq!(range.round(-0.0), 0.0);
        assert!(!range.round(-0.0).is_sign_negative());
        assert_eq!(range.format(-0.0), "0");

        // Non-finite values stay bounded and finite.
        assert_eq!(range.clamp(f64::NAN), -12.0);
        assert_eq!(range.clamp(f64::INFINITY), -12.0);
        assert_eq!(range.clamp(f64::NEG_INFINITY), -12.0);
        assert_eq!(range.fraction(f64::NAN), 0.0);
        assert_eq!(range.fraction(f64::INFINITY), 0.0);
        assert_eq!(range.at(f64::NAN), -12.0);
        assert_eq!(range.at(f64::INFINITY), -12.0);
        assert_eq!(range.snap_to_grid(f64::NAN), -12.0);

        // Zero-span range never divides by zero or produces NaN.
        let zero_span = Range::new(5.0, 5.0, 1.0);
        assert_eq!(zero_span.fraction(5.0), 0.0);
        assert_eq!(zero_span.fraction(10.0), 0.0);
        assert_eq!(zero_span.at(0.5), 5.0);
        assert_eq!(zero_span.at(f64::NAN), 5.0);

        // SliderFieldState handles NaN/zero-span safely.
        let mut sf = SliderFieldState::new(f64::NAN, range, "px");
        assert_eq!(sf.slider.value(), -12.0);
        assert_eq!(sf.field.value(), -12.0);
        sf.sync(f64::INFINITY);
        assert_eq!(sf.slider.value(), -12.0);
        sf.set_from_slider(-0.0);
        assert_eq!(sf.field.value_text(), "0px");
        sf.set_from_field(f64::NAN);
        assert_eq!(sf.slider.value(), -12.0);
    }
}
