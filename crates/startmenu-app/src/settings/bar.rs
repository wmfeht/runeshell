//! Bar page: edge position, docked/floating margins, background mode, visibility/passthrough/cutout
//! toggles, and interactive 5-zone + Tray Drawer widget layout builder (`WI-08`).

use std::borrow::Cow;
use std::rc::Rc;

use rune::{El, Tx, col, row, text};
use runeshell_services::{BarBackground, BarPosition, BarZone};
use startmenu_style::{IconName, Look};

use super::SettingsState;
use super::bridge::{bar_zone_key, bar_zone_label};
use super::controls::{
    BadgeTone, ChoiceOption, ChoiceSpec, PickHandler, Range, RowSpec, action_button, badge_pill,
    choice_menu, group_card, icon_button, keyed_number_stepper, option_row, panel_border,
    section_heading, segmented_toggles, switch_row,
};

/// Searchable keywords for global settings search across the Bar page.
pub const SEARCH_KEYWORDS: &str = "bar position edge top bottom left right docked floating margin bar border background opaque glassy transparent none visibility hide bar-off fullscreen passthrough notch display cutout layout zones center begin end tray drawer widgets reorder add remove";

/// Returns `true` if `needle` (already lowercased) matches any bar setting or placed widget ID.
#[must_use]
pub fn matches_search(state: &SettingsState, needle: &str) -> bool {
    if needle.is_empty() || SEARCH_KEYWORDS.contains(needle) {
        return true;
    }
    BarZone::ALL.into_iter().any(|zone| {
        state
            .shell_config
            .bar
            .layout
            .zone(zone)
            .iter()
            .any(|entry| entry.id.to_ascii_lowercase().contains(needle))
    })
}

/// Builds all visible Bar page sections filtered by `state.search_query`.
#[must_use]
pub fn build(state: &SettingsState, menu_layer: &mut Vec<El>) -> Vec<El> {
    let look = &state.look;
    let needle = state.search_query.text.trim().to_ascii_lowercase();
    let matches = |keywords: &str| needle.is_empty() || keywords.contains(&needle);

    let mut out = Vec::new();
    let mut first = true;

    // ── PLACEMENT & CHROME ────────────────────────────────────────────────────
    if let Some(card) = placement_section(state, look, &matches) {
        out.push(section_heading(look, "PLACEMENT & CHROME", first));
        first = false;
        out.push(card);
    }

    // ── BEHAVIOR & DISPLAYS ───────────────────────────────────────────────────
    if let Some(card) = behavior_section(state, look, &matches) {
        out.push(section_heading(look, "BEHAVIOR & DISPLAYS", first));
        first = false;
        out.push(card);
    }

    // ── 5-ZONE + TRAY LAYOUT BUILDER ──────────────────────────────────────────
    let layout_cards = zone_builder_sections(state, look, &needle, menu_layer);
    if !layout_cards.is_empty() {
        out.push(section_heading(
            look,
            "BAR LAYOUT (5 ZONES + TRAY DRAWER)",
            first,
        ));
        out.extend(layout_cards);
    }

    out
}

fn placement_section(
    state: &SettingsState,
    look: &Look,
    matches: &impl Fn(&str) -> bool,
) -> Option<El> {
    let mut rows = Vec::new();
    let pos = state.shell_config.bar.position;

    if matches("bar position edge top bottom left right dock") {
        let pos_control = segmented_toggles(
            look,
            "settings-bar-position",
            vec![
                (
                    "Top",
                    pos == BarPosition::Top,
                    Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                        s.set_bar_position(BarPosition::Top);
                    }) as PickHandler,
                ),
                (
                    "Bottom",
                    pos == BarPosition::Bottom,
                    Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                        s.set_bar_position(BarPosition::Bottom);
                    }),
                ),
                (
                    "Left",
                    pos == BarPosition::Left,
                    Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                        s.set_bar_position(BarPosition::Left);
                    }),
                ),
                (
                    "Right",
                    pos == BarPosition::Right,
                    Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                        s.set_bar_position(BarPosition::Right);
                    }),
                ),
            ],
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "bar-position",
                "Edge position",
                "Screen edge where the status bar attaches and reserves exclusive space.",
            ),
            pos_control,
        )));
    }

    if matches("bar background style opaque glassy transparent none chrome") {
        let bg = state.shell_config.bar.background;
        let bg_control = segmented_toggles(
            look,
            "settings-bar-background",
            vec![
                (
                    "Opaque",
                    bg == BarBackground::Opaque,
                    Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                        s.set_bar_background(BarBackground::Opaque);
                    }) as PickHandler,
                ),
                (
                    "Glassy",
                    bg == BarBackground::Glassy,
                    Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                        s.set_bar_background(BarBackground::Glassy);
                    }),
                ),
                (
                    "Transparent",
                    bg == BarBackground::None,
                    Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                        s.set_bar_background(BarBackground::None);
                    }),
                ),
            ],
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "bar-background",
                "Background style",
                "Choose solid opaque fill, frosted glassy bar, or fully transparent chrome.",
            ),
            bg_control,
        )));
    }

    if matches("bar docked floating island mode margin inset") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "bar-floating",
                "Floating bar",
                "Detach the bar from the screen edge as a floating island with outer margins.",
            ),
            state.diagnostics.floating_bar,
            |s, on, _| {
                let mx = s.diagnostics.floating_margin_x;
                let my = s.diagnostics.floating_margin_y;
                s.set_floating_bar(on, mx, my);
            },
        )));
    }

    if matches("bar floating margin horizontal x spacing") {
        let disabled = !state.diagnostics.floating_bar;
        let mx_ctrl = keyed_number_stepper(
            look,
            "bar-floating-margin-x".to_owned(),
            "Floating X margin".to_owned(),
            f64::from(state.diagnostics.floating_margin_x),
            Range::new(0.0, 48.0, 2.0),
            "px",
            disabled,
            |s, v, _| {
                let floating = s.diagnostics.floating_bar;
                let my = s.diagnostics.floating_margin_y;
                s.set_floating_bar(floating, v as f32, my);
            },
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "bar-floating-mx",
                "Floating horizontal margin",
                "Horizontal inset applied on both ends when floating mode is active.",
            )
            .indented()
            .disabled(disabled),
            mx_ctrl,
        )));
    }

    if matches("bar floating margin vertical y spacing") {
        let disabled = !state.diagnostics.floating_bar;
        let my_ctrl = keyed_number_stepper(
            look,
            "bar-floating-margin-y".to_owned(),
            "Floating Y margin".to_owned(),
            f64::from(state.diagnostics.floating_margin_y),
            Range::new(0.0, 32.0, 2.0),
            "px",
            disabled,
            |s, v, _| {
                let floating = s.diagnostics.floating_bar;
                let mx = s.diagnostics.floating_margin_x;
                s.set_floating_bar(floating, mx, v as f32);
            },
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "bar-floating-my",
                "Floating vertical margin",
                "Outer edge offset applied when floating mode is active.",
            )
            .indented()
            .disabled(disabled),
            my_ctrl,
        )));
    }

    if matches("bar border chrome edge outline docked floating") {
        let overridden = state.settings.theme_effect_presets
            && state.settings.atmosphere_overrides.bar_border.is_some();
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "bar-border",
                "Bar border",
                "Draw a 1px border along the bar's inner edge when docked, or all sides when floating.",
            )
            .overridden(overridden),
            look.effects.bar_border,
            |s, on, _| {
                s.update_atmosphere_setting(
                    |ov, preset| ov.set_bar_border(on, preset),
                    |cfg| cfg.bar_border = on,
                );
            },
        )));
    }

    group_card(look, rows)
}

fn behavior_section(
    state: &SettingsState,
    look: &Look,
    matches: &impl Fn(&str) -> bool,
) -> Option<El> {
    let mut rows = Vec::new();

    if matches("bar visibility hide show bar-off toggle") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "bar-visible",
                "Show status bar",
                "Toggle bar visibility and exclusive-zone strut reservation (synced with bar-off).",
            ),
            !state.diagnostics.bar_hidden,
            |s, visible, _| {
                s.set_bar_hidden(!visible);
            },
        )));
    }

    if matches("fullscreen passthrough click pointer input bar") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "fullscreen-passthrough",
                "Fullscreen click passthrough",
                "Forward pointer input through the bar whenever a fullscreen window covers a monitor.",
            ),
            state.diagnostics.fullscreen_passthrough,
            |s, on, _| {
                s.set_fullscreen_passthrough(on);
            },
        )));
    }

    if matches("display cutout notch macbook height adaptation") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "display-cutouts",
                "Adapt for display cutouts",
                "Raise bar height to match hardware camera notches and shift center widgets beside right.",
            ),
            state.diagnostics.display_cutouts_enabled,
            |s, on, _| {
                s.set_display_cutouts_enabled(on);
            },
        )));
    }

    group_card(look, rows)
}

fn zone_builder_sections(
    state: &SettingsState,
    look: &Look,
    needle: &str,
    menu_layer: &mut Vec<El>,
) -> Vec<El> {
    let kit = &look.kit;
    let c = &kit.c;
    let installed_ids: Vec<(String, String)> = state
        .extensions
        .iter()
        .filter(|ext| ext.is_bar_widget)
        .map(|ext| (ext.id.clone(), ext.name.clone()))
        .collect();

    let mut cards = Vec::new();
    let generic_match = needle.is_empty()
        || "bar layout zone zones widget widgets add remove reorder move tray drawer"
            .contains(needle);

    for zone in BarZone::ALL {
        let entries = state.shell_config.bar.layout.zone(zone);
        let zone_label = bar_zone_label(zone);
        let zone_key = bar_zone_key(zone);

        let zone_matches = generic_match
            || zone_label.to_ascii_lowercase().contains(needle)
            || entries
                .iter()
                .any(|e| e.id.to_ascii_lowercase().contains(needle));
        if !zone_matches {
            continue;
        }

        let mut zone_rows: Vec<Option<El>> = Vec::new();

        // Zone header row with count pill and "+ Add widget" picker (filtered to unplaced widgets).
        let add_options: Vec<ChoiceOption> = installed_ids
            .iter()
            .filter(|(ext_id, _)| state.shell_config.bar.layout.find_entry(ext_id).is_none())
            .map(|(ext_id, ext_name)| {
                let target_id = ext_id.clone();
                ChoiceOption::new(format!("{ext_name} ({ext_id})"), false, move |s, _| {
                    let _ = s.add_widget_to_zone(zone, &target_id);
                })
            })
            .collect();

        let add_control = if installed_ids.is_empty() {
            badge_pill(look, "No extensions", BadgeTone::Muted)
        } else if add_options.is_empty() {
            badge_pill(look, "All placed", BadgeTone::Muted)
        } else {
            choice_menu(
                state,
                look,
                ChoiceSpec {
                    id: Cow::Owned(format!("bar-zone-add-{zone_key}")),
                    title: Cow::Owned(format!("Add widget to {zone_label}")),
                    current: "+ Add widget".to_owned(),
                    disabled: false,
                    options: add_options,
                },
                menu_layer,
            )
        };

        let header = row()
            .key(format!("bar-zone-header-{zone_key}"))
            .w_full()
            .px(18.0)
            .py(12.0)
            .gap(look.space.md)
            .items_center()
            .child(
                row()
                    .grow(1.0)
                    .gap(look.space.sm)
                    .items_center()
                    .child(
                        text(zone_label.to_owned())
                            .font(kit.ty.ui_medium)
                            .color(c.text_base),
                    )
                    .child(badge_pill(
                        look,
                        format!("{} widgets", entries.len()),
                        BadgeTone::Muted,
                    )),
            )
            .child(add_control);
        zone_rows.push(Some(header));

        if entries.is_empty() {
            zone_rows.push(Some(
                row().w_full().px(18.0).py(10.0).child(
                    text("No widgets placed in this zone.")
                        .font(kit.ty.small)
                        .color(c.text_muted),
                ),
            ));
        } else {
            let total = entries.len();
            for (idx, entry) in entries.iter().enumerate() {
                let widget_id = entry.id.clone();
                let ext_label = state
                    .extensions
                    .iter()
                    .find(|e| e.id == entry.id)
                    .map_or_else(|| entry.id.clone(), |e| e.name.clone());
                let has_ext = state.extensions.iter().any(|e| e.id == entry.id);

                let move_zone_options: Vec<ChoiceOption> = BarZone::ALL
                    .into_iter()
                    .filter(|&dest| dest != zone)
                    .map(|dest| {
                        ChoiceOption::new(bar_zone_label(dest), false, move |s, _| {
                            s.move_widget_to_zone(zone, idx, dest);
                        })
                    })
                    .collect();

                let move_picker = choice_menu(
                    state,
                    look,
                    ChoiceSpec {
                        id: Cow::Owned(format!("bar-zone-move-{zone_key}-{idx}")),
                        title: Cow::Owned(format!("Move {ext_label} to zone")),
                        current: "Move…".to_owned(),
                        disabled: false,
                        options: move_zone_options,
                    },
                    menu_layer,
                );

                let up_btn = icon_button(
                    look,
                    format!("bar-zone-{zone_key}-{idx}-up"),
                    format!("Move {ext_label} up"),
                    IconName::ChevronUp,
                    idx == 0,
                    move |s, _| {
                        s.move_widget_in_zone(zone, idx, -1);
                    },
                );
                let down_btn = icon_button(
                    look,
                    format!("bar-zone-{zone_key}-{idx}-down"),
                    format!("Move {ext_label} down"),
                    IconName::ChevronDown,
                    idx + 1 >= total,
                    move |s, _| {
                        s.move_widget_in_zone(zone, idx, 1);
                    },
                );
                let id_for_settings = widget_id.clone();
                let settings_btn = icon_button(
                    look,
                    format!("bar-zone-{zone_key}-{idx}-settings"),
                    format!("Configure {ext_label}"),
                    IconName::Settings,
                    !has_ext,
                    move |s, _| {
                        s.open_extension_settings(&id_for_settings);
                    },
                );
                let remove_btn = icon_button(
                    look,
                    format!("bar-zone-{zone_key}-{idx}-remove"),
                    format!("Remove {ext_label}"),
                    IconName::Trash,
                    false,
                    move |s, _| {
                        s.remove_widget_from_zone(zone, idx);
                    },
                );

                let item_row = row()
                    .key(format!("bar-zone-{zone_key}-item-{idx}-{}", entry.id))
                    .w_full()
                    .pl(28.0)
                    .pr(18.0)
                    .py(10.0)
                    .gap(8.0)
                    .items_center()
                    .border_sides([0.0, 0.0, 0.0, 0.0], panel_border(look))
                    .child(
                        col()
                            .grow(1.0)
                            .min_w(0.0)
                            .gap(2.0)
                            .child(
                                text(ext_label)
                                    .font(kit.ty.ui)
                                    .color(c.text_base)
                                    .truncate(),
                            )
                            .child(
                                text(widget_id)
                                    .font(kit.ty.small)
                                    .color(c.text_muted)
                                    .truncate(),
                            ),
                    )
                    .child(move_picker)
                    .child(up_btn)
                    .child(down_btn)
                    .child(settings_btn)
                    .child(remove_btn);
                zone_rows.push(Some(item_row));
            }
        }

        if let Some(card) = group_card(look, zone_rows) {
            cards.push(col().w_full().pb(12.0).child(card));
        }
    }

    if !cards.is_empty() {
        let reset_row = row().w_full().pt(4.0).child(action_button(
            look,
            "bar-layout-reset".to_owned(),
            "Reset bar layout to defaults",
            Some(IconName::Refresh),
            false,
            false,
            |s, _| {
                s.reset_defaults(Some("bar"));
            },
        ));
        cards.push(reset_row);
    }

    cards
}
