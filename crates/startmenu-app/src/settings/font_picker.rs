//! Strata-modeled searchable interface font picker for the launcher Settings window.

use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;

use rune::{
    Color, Cursor, El, GrowthSpec, Key, KeyEvent, ScrollSpec, TextEdit, Tx, col, el, row, text,
    text_input,
};
use rune_kit::{Placement, popover};
use startmenu_style::{IconName, Look, font_choices, font_label_matches, normalized_font_family};

use super::SettingsState;
use super::controls::control_border;

pub const TOGGLE_KEY: &str = "settings-choice-interface-font-toggle";
pub const POPOVER_KEY: &str = "settings-choice-interface-font-menu";
pub const SEARCH_KEY: &str = "settings-choice-interface-font-search";
const CLEAR_KEY: &str = "settings-choice-interface-font-clear";
pub const SCROLL_KEY: &str = "settings-choice-interface-font-scroll";
const ROWS_KEY: &str = "settings-choice-interface-font-rows";
pub const EMPTY_KEY: &str = "settings-choice-interface-font-empty";

const DEFAULT_LABEL: &str = "Default";
const POPOVER_WIDTH: f32 = 260.0;
const LIST_MAX_HEIGHT: f32 = 320.0;

#[cfg(test)]
pub(super) type FontLoader = std::sync::Arc<dyn Fn() -> Vec<String> + Send + Sync>;

/// State for the searchable Interface font dropdown picker.
pub struct FontPickerState {
    open: bool,
    loading: bool,
    loaded: bool,
    installed: Vec<String>,
    query: TextEdit,
    active: Option<usize>,
    loaded_rx: Option<Receiver<Vec<String>>>,
    #[cfg(test)]
    loader: Option<FontLoader>,
}

impl Default for FontPickerState {
    fn default() -> Self {
        Self::new()
    }
}

impl FontPickerState {
    #[must_use]
    pub fn new() -> Self {
        Self {
            open: false,
            loading: false,
            loaded: false,
            installed: Vec::new(),
            query: TextEdit::new(""),
            active: None,
            loaded_rx: None,
            #[cfg(test)]
            loader: None,
        }
    }

    #[must_use]
    pub const fn is_open(&self) -> bool {
        self.open
    }

    pub fn close(&mut self) {
        self.open = false;
        self.query.focused = false;
    }

    pub fn close_open_popover(&mut self, return_focus_ring: bool, tx: &mut Tx) -> bool {
        if !self.open {
            return false;
        }
        self.close();
        tx.focus(TOGGLE_KEY, return_focus_ring);
        true
    }

    #[cfg(test)]
    pub(super) fn set_loader(&mut self, loader: FontLoader) {
        self.loader = Some(loader);
        self.installed.clear();
        self.loaded = false;
        self.loading = false;
        self.loaded_rx = None;
    }

    #[cfg(test)]
    pub(super) const fn is_loaded(&self) -> bool {
        self.loaded
    }
}

#[must_use]
pub fn option_key(idx: usize) -> String {
    format!("settings-choice-interface-font-opt-{idx}")
}

/// Builds the full picker option list: `Default` (`None`) first, then case-insensitively
/// sorted installed families, preserving any uninstalled saved custom family in sorted order.
#[must_use]
pub fn build_options(installed: &[String], current: Option<&str>) -> Vec<Option<String>> {
    let mut families: Vec<String> = installed.to_vec();
    if let Some(custom) = current.map(str::trim).filter(|s| !s.is_empty()) {
        let custom_lower = custom.to_lowercase();
        let already_present = families
            .iter()
            .any(|name| name.to_lowercase() == custom_lower);
        if !already_present {
            let pos = families.partition_point(|name| name.to_lowercase() < custom_lower);
            families.insert(pos, custom.to_owned());
        }
    }
    std::iter::once(None)
        .chain(families.into_iter().map(Some))
        .collect()
}

/// Filters font options by case-insensitive substring match, testing `default_label` for `None`.
#[must_use]
pub fn filter_options(
    options: &[Option<String>],
    query: &str,
    default_label: &str,
) -> Vec<Option<String>> {
    options
        .iter()
        .filter(|entry| {
            let label = entry.as_deref().unwrap_or(default_label);
            font_label_matches(label, query)
        })
        .cloned()
        .collect()
}

fn is_selected_option(current: Option<&str>, option: Option<&str>) -> bool {
    match (current, option) {
        (None, None) => true,
        (Some(cur), Some(opt)) => cur == opt || cur.to_lowercase() == opt.to_lowercase(),
        _ => false,
    }
}

fn selected_index(options: &[Option<String>], current: Option<&str>) -> Option<usize> {
    options
        .iter()
        .position(|opt| is_selected_option(current, opt.as_deref()))
        .or_else(|| (!options.is_empty()).then_some(0))
}

fn current_filtered(state: &SettingsState) -> Vec<Option<String>> {
    let current = state.settings.interface_font.as_deref();
    let options = build_options(&state.font_picker.installed, current);
    filter_options(&options, &state.font_picker.query.text, DEFAULT_LABEL)
}

fn open_popover(state: &mut SettingsState, tx: &mut Tx) {
    state.open_choice = None;
    let current = state.settings.interface_font.clone();
    let picker = &mut state.font_picker;
    picker.query.replace_text("");
    picker.open = true;
    let options = build_options(&picker.installed, current.as_deref());
    let initial = selected_index(&options, current.as_deref());
    picker.active = initial;
    let already_loaded = picker.loaded;
    ensure_loaded(state);
    tx.focus_when_shown(SEARCH_KEY, true);
    if already_loaded && let Some(idx) = initial.filter(|&i| i > 0) {
        tx.scroll_into_view_in(SCROLL_KEY, option_key(idx));
    }
}

fn toggle_popover(state: &mut SettingsState, tx: &mut Tx) {
    if state.font_picker.open {
        state
            .font_picker
            .close_open_popover(tx.focus_visible() || tx.by_keys(), tx);
    } else {
        open_popover(state, tx);
    }
}

fn load_installed_families() -> Vec<String> {
    let raw = rune::text::installed_families()
        .iter()
        .map(|family| family.name().to_owned());
    font_choices(raw)
}

fn ensure_loaded(state: &mut SettingsState) {
    let picker = &mut state.font_picker;
    if picker.loaded || picker.loading {
        return;
    }
    picker.loading = true;
    let (tx_chan, rx_chan) = mpsc::channel();
    picker.loaded_rx = Some(rx_chan);
    let app_handle = state.app_handle.clone();
    #[cfg(test)]
    let loader = picker.loader.clone();

    thread::spawn(move || {
        #[cfg(test)]
        let families = if let Some(loader) = loader {
            font_choices(loader())
        } else {
            load_installed_families()
        };
        #[cfg(not(test))]
        let families = load_installed_families();

        let _ = tx_chan.send(families);
        if let Some(handle) = app_handle {
            handle.update_if(drain_loaded);
        }
    });
}

/// Drains finished background font discovery into `state.font_picker`.
pub(super) fn drain_loaded(state: &mut SettingsState, tx: &mut Tx) -> bool {
    let Some(rx) = state.font_picker.loaded_rx.as_ref() else {
        return false;
    };
    match rx.try_recv() {
        Ok(families) => {
            state.font_picker.loaded_rx = None;
            apply_loaded_families(state, families, tx)
        }
        Err(TryRecvError::Disconnected) => {
            state.font_picker.loaded_rx = None;
            state.font_picker.loading = false;
            state.font_picker.open
        }
        Err(TryRecvError::Empty) => false,
    }
}

fn apply_loaded_families(state: &mut SettingsState, families: Vec<String>, tx: &mut Tx) -> bool {
    let current = state.settings.interface_font.clone();
    let picker = &mut state.font_picker;
    picker.installed = families;
    picker.loaded = true;
    picker.loading = false;
    if !picker.open {
        return false;
    }
    let options = build_options(&picker.installed, current.as_deref());
    let filtered = filter_options(&options, &picker.query.text, DEFAULT_LABEL);
    if picker.query.text.trim().is_empty() {
        let next = selected_index(&filtered, current.as_deref());
        picker.active = next;
        if let Some(idx) = next.filter(|&i| i > 0) {
            tx.scroll_into_view_in(SCROLL_KEY, option_key(idx));
        }
    } else {
        picker.active = (!filtered.is_empty()).then_some(0);
    }
    true
}

fn select_font(
    state: &mut SettingsState,
    family: Option<String>,
    return_focus_ring: bool,
    tx: &mut Tx,
) {
    let next = normalized_font_family(family);
    state.update_settings_tx(tx, |cfg| cfg.interface_font = next);
    state.font_picker.close();
    tx.focus(TOGGLE_KEY, return_focus_ring);
}

fn on_query_changed(state: &mut SettingsState, tx: &mut Tx) {
    let filtered = current_filtered(state);
    let current = state.settings.interface_font.clone();
    let picker = &mut state.font_picker;
    picker.active = if picker.query.text.trim().is_empty() {
        selected_index(&filtered, current.as_deref())
    } else {
        (!filtered.is_empty()).then_some(0)
    };
    tx.scroll_to_instant(SCROLL_KEY, 0.0, 0.0);
}

fn step_active(state: &mut SettingsState, delta: isize, tx: &mut Tx) {
    let filtered = current_filtered(state);
    if filtered.is_empty() {
        state.font_picker.active = None;
        return;
    }
    let len = filtered.len();
    let picker = &mut state.font_picker;
    let next = match picker.active.filter(|&i| i < len) {
        Some(i) => (i.cast_signed() + delta)
            .rem_euclid(len.cast_signed())
            .cast_unsigned(),
        None if delta >= 0 => 0,
        None => len - 1,
    };
    picker.active = Some(next);
    tx.scroll_into_view_in(SCROLL_KEY, option_key(next));
}

fn activate_highlighted(state: &mut SettingsState, tx: &mut Tx) {
    let filtered = current_filtered(state);
    if filtered.is_empty() {
        return;
    }
    let idx = state
        .font_picker
        .active
        .filter(|&i| i < filtered.len())
        .unwrap_or(0);
    let chosen = filtered[idx].clone();
    select_font(state, chosen, true, tx);
}

fn handle_key(state: &mut SettingsState, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if state.font_picker.query.is_composing() {
        return false;
    }
    let m = ev.mods;
    if ev.key == Key::Escape && !tx.key_repeat() {
        state.font_picker.close_open_popover(true, tx);
        return true;
    }
    if m.ctrl || m.alt || m.cmd || m.logo {
        return false;
    }
    match ev.key {
        Key::Down if !m.shift => {
            step_active(state, 1, tx);
            true
        }
        Key::Up if !m.shift => {
            step_active(state, -1, tx);
            true
        }
        Key::Tab => {
            step_active(state, if m.shift { -1 } else { 1 }, tx);
            true
        }
        Key::Enter if !m.shift => {
            if tx.focused() == Some(CLEAR_KEY) {
                return false;
            }
            activate_highlighted(state, tx);
            true
        }
        _ => false,
    }
}

/// Builds the Interface font picker toggle button and pushes its anchored popover into `menu_layer`
/// when open.
#[must_use]
pub fn build(state: &SettingsState, look: &Look, menu_layer: &mut Vec<El>) -> El {
    let is_open = state.font_picker.open;
    let current_font = state.settings.interface_font.as_deref();
    let current_label = current_font.unwrap_or(DEFAULT_LABEL);
    let toggle = toggle_button(look, current_label, is_open);
    if is_open {
        build_popover(state, look, current_font, menu_layer);
    }
    toggle
}

fn toggle_button(look: &Look, current: &str, is_open: bool) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let (fill, border, ink) = if is_open {
        (look.fill.highlight, c.border_active, c.text_accent)
    } else {
        (look.fill.muted, control_border(look), c.text_base)
    };

    row()
        .key(TOGGLE_KEY)
        .role("button")
        .label("Interface font")
        .description(current.to_owned())
        .checked(is_open)
        .min_w(200.0)
        .max_w(240.0)
        .min_h(32.0)
        .px(12.0)
        .py(6.0)
        .gap(8.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(fill)
        .border(1.0, border)
        .focus_ring(2.0, -2.0, c.border_focus)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .hover(c.hover)
        .press(look.fill.highlight)
        .press_on_return()
        .on_press_tx(toggle_popover)
        .on_key(|s: &mut SettingsState, ev: &KeyEvent, tx: &mut Tx| {
            let m = ev.mods;
            if !s.font_picker.open
                && ev.key == Key::Down
                && !(m.shift || m.ctrl || m.alt || m.cmd || m.logo)
            {
                open_popover(s, tx);
                return true;
            }
            false
        })
        .child(
            el().grow(1.0).shrink().min_w(0.0).center().child(
                text(current.to_owned())
                    .font(kit.ty.ui)
                    .color(ink)
                    .truncate()
                    .a11y_hidden(),
            ),
        )
        .child(look.icon_el(IconName::ChevronDown, 14.0, ink))
}

fn build_popover(
    state: &SettingsState,
    look: &Look,
    current_font: Option<&str>,
    menu_layer: &mut Vec<El>,
) {
    let kit = &look.kit;
    let c = &kit.c;
    let picker = &state.font_picker;
    let options = build_options(&picker.installed, current_font);
    let filtered = filter_options(&options, &picker.query.text, DEFAULT_LABEL);
    let active = picker.active.filter(|&i| i < filtered.len());
    let active_key = active.map(option_key);

    let content = if filtered.is_empty() {
        empty_state(look)
    } else {
        font_list(
            state,
            look,
            FontListSpec {
                filtered,
                current_font,
                active,
            },
        )
    };

    let body = col()
        .key(POPOVER_KEY)
        .role("dialog")
        .label("Interface font")
        .w(POPOVER_WIDTH)
        .focus_return(TOGGLE_KEY)
        .on_key(handle_key)
        .modal_tx(true, |s: &mut SettingsState, tx: &mut Tx| {
            s.font_picker.close_open_popover(false, tx);
        })
        .modal_wheel_outside(true)
        .child(search_bar(look, &picker.query, active_key))
        .child(content);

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
        TOGGLE_KEY,
        Placement::Bottom,
        look.space.xs,
    ));
}

fn search_bar(look: &Look, edit: &TextEdit, active_key: Option<String>) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let divider = kit.alpha(c.std_border, c.std_border.a * 0.35);
    let has_text = !edit.text.is_empty();

    let mut field = text_input(edit, kit.ty.ui_compact)
        .single_line()
        .key(SEARCH_KEY)
        .label("Search fonts")
        .placeholder("Search fonts", c.text_weak)
        .color(c.text_base)
        .caret(c.text_accent, kit.selection())
        .spellcheck(false)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .on_edit(|s: &mut SettingsState| &mut s.font_picker.query)
        .on_input_change(on_query_changed)
        .on_input_key(handle_key);
    if let Some(key) = active_key {
        field = field.active_descendant(key);
    }

    let mut input_box = row()
        .h(32.0)
        .w_full()
        .min_w(0.0)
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
        input_box = input_box.child(
            row()
                .key(CLEAR_KEY)
                .role("button")
                .label("Clear search")
                .size(20.0, 20.0)
                .center()
                .radius(look.round(4.0))
                .hover(c.hover)
                .cursor(Cursor::Pointer)
                .focusable(true)
                .focus_ring(2.0, -2.0, c.border_focus)
                .press_on_return()
                .on_press_tx(|s: &mut SettingsState, tx: &mut Tx| {
                    s.font_picker.query.replace_text("");
                    on_query_changed(s, tx);
                    tx.focus(SEARCH_KEY, true);
                })
                .child(look.icon_el(IconName::Close, 12.0, c.icon_muted)),
        );
    }

    row()
        .w_full()
        .padding(look.space.sm)
        .items_center()
        .border_sides([0.0, 0.0, 1.0, 0.0], divider)
        .child(input_box)
}

fn empty_state(look: &Look) -> El {
    text("No fonts match")
        .key(EMPTY_KEY)
        .font(look.kit.ty.small)
        .color(look.kit.c.text_muted)
        .w_full()
        .px(look.space.lg)
        .py(look.space.lg)
        .wrap()
}

struct FontListSpec<'a> {
    filtered: Vec<Option<String>>,
    current_font: Option<&'a str>,
    active: Option<usize>,
}

struct FontListData {
    look: Look,
    items: Vec<Option<String>>,
    current_font: Option<String>,
    active: Option<usize>,
    row_height: f32,
}

fn font_list(state: &SettingsState, look: &Look, spec: FontListSpec<'_>) -> El {
    let picker = &state.font_picker;
    let count = spec.filtered.len();
    let row_height = 32.0;
    let pad_y = look.space.xs;
    #[expect(
        clippy::cast_precision_loss,
        reason = "font family count fits cleanly in f32 viewport height calculation"
    )]
    let viewport_h = (count as f32 * row_height + pad_y * 2.0).min(LIST_MAX_HEIGHT);

    let data = Rc::new(FontListData {
        look: look.clone(),
        items: spec.filtered,
        current_font: spec.current_font.map(str::to_owned),
        active: spec.active,
        row_height,
    });
    let version = (
        picker.loaded,
        picker.installed.len(),
        picker.query.text.as_str(),
        spec.current_font,
        spec.active,
        look.theme_id.as_str(),
    );

    let rows = col()
        .key(ROWS_KEY)
        .w_full()
        .min_w(0.0)
        .px(look.space.xs)
        .py(pad_y)
        .growth(GrowthSpec::default())
        .virtual_rows(
            count,
            row_height,
            |_: &SettingsState, i| option_key(i).into(),
            move |_: &SettingsState, i| build_option_row(&data, i),
        )
        .virtual_rows_version(version);

    col()
        .key(SCROLL_KEY)
        .role("listbox")
        .label("Interface font")
        .w_full()
        .h(viewport_h)
        .shrink()
        .min_h(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .preserve_focus_on_press(true)
        .child(rows)
}

fn build_option_row(data: &FontListData, idx: usize) -> El {
    let look = &data.look;
    let kit = &look.kit;
    let c = &kit.c;
    let family = data.items.get(idx).cloned().flatten();
    let label = family.clone().unwrap_or_else(|| DEFAULT_LABEL.to_owned());
    let selected = is_selected_option(data.current_font.as_deref(), family.as_deref());
    let is_active = data.active == Some(idx);
    let fill = if is_active {
        look.fill.highlight
    } else {
        Color::TRANSPARENT
    };

    let mut item = row()
        .w_full()
        .h(data.row_height)
        .px(look.space.sm)
        .gap(10.0)
        .items_center()
        .radius(kit.radius.sm)
        .fill(fill)
        .hover(c.hover)
        .press(c.pressed)
        .cursor(Cursor::Pointer)
        .preserve_focus_on_press(true)
        .role("option")
        .label(label.clone())
        .checked(selected)
        .focus_selected(is_active)
        .on_press_tx(move |s: &mut SettingsState, tx: &mut Tx| {
            select_font(s, family.clone(), tx.focus_visible() || tx.by_keys(), tx);
        })
        .child(
            text(label)
                .font(kit.ty.ui)
                .color(c.text_base)
                .truncate()
                .grow(1.0)
                .min_w(0.0)
                .a11y_hidden(),
        )
        .children(selected.then(|| look.icon_el(IconName::Check, 15.0, c.icon_accent)));

    if is_active {
        item = item.outline(1.0, -1.0, c.border_focus);
    }
    item
}
