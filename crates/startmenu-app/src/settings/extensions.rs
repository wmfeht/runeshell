//! Widgets & Extensions page with master `.luau` extension manager and generic schema-driven
//! settings renderer (`WI-08`).

use std::borrow::Cow;
use std::rc::Rc;

use rune::{Color, Cursor, El, Tx, col, row, text};
use serde_json::{Map, Value, json};
use startmenu_style::{IconName, Look};

use super::SettingsState;
use super::bridge::{
    ExtensionHealth, ExtensionSettingsDescriptor, SettingFieldDescriptor, SettingFieldType,
};
use super::controls::{
    BadgeTone, ChoiceOption, ChoiceSpec, PickHandler, Range, RowSpec, action_button, badge_pill,
    choice_menu, group_card, icon_button, keyed_draft_text_field, keyed_number_stepper,
    keyed_slider_control, keyed_text_field, option_row, panel_border, section_heading,
    segmented_toggles_owned, switch_control, switch_row,
};

/// Searchable base keywords for the Widgets & Extensions page.
pub const SEARCH_KEYWORDS: &str =
    "widgets extensions luau plugins reload enable disable traceback error schema settings";

/// Classifies which native `controls.rs` widget the generic schema renderer produces for a field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RenderedControlKind {
    Switch,
    Slider,
    NumberStepper,
    Segmented,
    ChoiceMenu,
    TextField,
    StringListEditor,
    ObjectListEditor,
}

/// Maps any [`SettingFieldDescriptor`] to its native Strata control kind.
#[must_use]
pub fn control_kind_for_field(field: &SettingFieldDescriptor) -> RenderedControlKind {
    match &field.kind {
        SettingFieldType::Bool => RenderedControlKind::Switch,
        SettingFieldType::Int { min, max, .. } => match (min, max) {
            (Some(lo), Some(hi)) if hi > lo && (hi - lo) <= 1000 => RenderedControlKind::Slider,
            _ => RenderedControlKind::NumberStepper,
        },
        SettingFieldType::Float { min, max, .. } => match (min, max) {
            (Some(lo), Some(hi)) if hi.is_finite() && lo.is_finite() && hi > lo => {
                RenderedControlKind::Slider
            }
            _ => RenderedControlKind::NumberStepper,
        },
        SettingFieldType::Enum { options } => {
            if options.len() <= 3 {
                RenderedControlKind::Segmented
            } else {
                RenderedControlKind::ChoiceMenu
            }
        }
        SettingFieldType::String { .. } => RenderedControlKind::TextField,
        SettingFieldType::StringList => RenderedControlKind::StringListEditor,
        SettingFieldType::ObjectList { .. } => RenderedControlKind::ObjectListEditor,
    }
}

/// Returns `true` if `needle` (already lowercased) matches any installed extension or its schema.
#[must_use]
pub fn matches_search(state: &SettingsState, needle: &str) -> bool {
    if needle.is_empty() || SEARCH_KEYWORDS.contains(needle) {
        return true;
    }
    state
        .extensions
        .iter()
        .any(|ext| extension_matches_needle(ext, needle))
}

/// Returns `true` if `ext` (id, name, description, or any schema field) matches `needle`.
#[must_use]
pub fn extension_matches_needle(ext: &ExtensionSettingsDescriptor, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    if ext.id.to_ascii_lowercase().contains(needle)
        || ext.name.to_ascii_lowercase().contains(needle)
        || ext.description.to_ascii_lowercase().contains(needle)
    {
        return true;
    }
    ext.schema
        .iter()
        .any(|field| field_matches_needle(field, needle))
}

fn field_matches_needle(field: &SettingFieldDescriptor, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    if field.key.to_ascii_lowercase().contains(needle)
        || field.label.to_ascii_lowercase().contains(needle)
        || field
            .description
            .as_deref()
            .is_some_and(|d| d.to_ascii_lowercase().contains(needle))
        || field
            .section
            .as_deref()
            .is_some_and(|s| s.to_ascii_lowercase().contains(needle))
    {
        return true;
    }
    match &field.kind {
        SettingFieldType::Enum { options } => options.iter().any(|opt| {
            opt.value.to_ascii_lowercase().contains(needle)
                || opt.label.to_ascii_lowercase().contains(needle)
        }),
        SettingFieldType::ObjectList { item_fields } => item_fields
            .iter()
            .any(|sub| field_matches_needle(sub, needle)),
        _ => false,
    }
}

/// Builds the Widgets & Extensions page: master extension list + selected extension schema editor.
#[must_use]
pub fn build(state: &SettingsState, menu_layer: &mut Vec<El>) -> Vec<El> {
    let look = &state.look;
    let needle = state.search_query.text.trim().to_ascii_lowercase();
    let generic_match = needle.is_empty() || SEARCH_KEYWORDS.contains(&needle);

    let matching_exts: Vec<&ExtensionSettingsDescriptor> = state
        .extensions
        .iter()
        .filter(|ext| generic_match || extension_matches_needle(ext, &needle))
        .collect();

    if matching_exts.is_empty() {
        return Vec::new();
    }

    let mut out = Vec::new();
    out.push(section_heading(look, "INSTALLED .LUAU EXTENSIONS", true));

    let ext_rows: Vec<Option<El>> = matching_exts
        .iter()
        .map(|ext| Some(extension_summary_row(state, look, ext)))
        .collect();
    if let Some(card) = group_card(look, ext_rows) {
        out.push(card);
    }

    // Resolve active extension to configure: explicit selection if still matching, else first match.
    let active_ext = state
        .selected_extension_id
        .as_deref()
        .and_then(|sel| matching_exts.iter().copied().find(|e| e.id == sel))
        .or_else(|| matching_exts.first().copied());

    if let Some(ext) = active_ext {
        let heading = format!("{} SETTINGS", ext.name.to_ascii_uppercase());
        out.push(section_heading(look, &heading, false));
        let schema_els = build_extension_schema_sections(state, look, ext, &needle, menu_layer);
        if schema_els.is_empty() {
            if let Some(empty_card) = group_card(
                look,
                vec![Some(
                    row().w_full().px(18.0).py(14.0).child(
                        text("This extension exposes no configurable settings schema.")
                            .font(look.kit.ty.small)
                            .color(look.kit.c.text_muted),
                    ),
                )],
            ) {
                out.push(empty_card);
            }
        } else {
            out.extend(schema_els);
        }
    }

    out
}

fn extension_summary_row(
    state: &SettingsState,
    look: &Look,
    ext: &ExtensionSettingsDescriptor,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let selected = state.selected_extension_id.as_deref() == Some(ext.id.as_str())
        || (state.selected_extension_id.is_none()
            && state
                .extensions
                .first()
                .is_some_and(|first| first.id == ext.id));
    let badge_tone = match &ext.status {
        ExtensionHealth::Active => BadgeTone::Accent,
        ExtensionHealth::Disabled => BadgeTone::Muted,
        ExtensionHealth::Error(_) => BadgeTone::Danger,
    };

    let ext_id_select = ext.id.clone();
    let ext_id_toggle = ext.id.clone();
    let ext_id_reload = ext.id.clone();
    let has_error = matches!(ext.status, ExtensionHealth::Error(_))
        || ext
            .error_traceback
            .as_deref()
            .is_some_and(|tb| !tb.is_empty());
    let expanded = state.expanded_tracebacks.contains(&ext.id);

    let header_fill = if selected {
        kit.alpha(c.bg_accent, 0.08)
    } else {
        Color::TRANSPARENT
    };

    let info_btn = col()
        .key(format!("ext-select-{}", ext.id))
        .role("button")
        .label(format!("Select {} settings", ext.name))
        .grow(1.0)
        .min_w(0.0)
        .gap(3.0)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .press_on_return()
        .on_press_tx(move |s: &mut SettingsState, _| {
            s.selected_extension_id = Some(ext_id_select.clone());
        })
        .child(
            row()
                .gap(8.0)
                .items_center()
                .child(
                    text(ext.name.clone())
                        .font(kit.ty.ui_medium)
                        .color(c.text_base),
                )
                .child(
                    text(format!("v{}", ext.version))
                        .font(kit.ty.small)
                        .color(c.text_muted),
                )
                .child(badge_pill(look, ext.status.badge_label(), badge_tone)),
        )
        .child(
            text(if ext.description.is_empty() {
                ext.id.clone()
            } else {
                format!("{} · {}", ext.id, ext.description)
            })
            .font(kit.ty.small)
            .color(c.text_muted)
            .wrap(),
        );

    let mut actions = row().gap(8.0).items_center();

    if has_error {
        let ext_id_tb = ext.id.clone();
        actions = actions.child(action_button(
            look,
            format!("ext-traceback-toggle-{}", ext.id),
            if expanded {
                "Hide traceback"
            } else {
                "Traceback"
            },
            Some(if expanded {
                IconName::ChevronUp
            } else {
                IconName::ChevronDown
            }),
            false,
            false,
            move |s, _| {
                if !s.expanded_tracebacks.remove(&ext_id_tb) {
                    s.expanded_tracebacks.insert(ext_id_tb.clone());
                }
            },
        ));
    }

    actions = actions
        .child(icon_button(
            look,
            format!("ext-reload-{}", ext.id),
            format!("Reload {}", ext.name),
            IconName::Refresh,
            false,
            move |s, _| {
                s.reload_extension(&ext_id_reload);
            },
        ))
        .child(switch_control(
            look,
            format!("ext-enable-{}", ext.id),
            &format!("Enable {}", ext.name),
            ext.enabled,
            false,
            move |s, on, _| {
                s.set_extension_enabled(&ext_id_toggle, on);
            },
        ));

    let main_row = row()
        .w_full()
        .px(18.0)
        .py(13.0)
        .gap(look.space.lg)
        .items_center()
        .fill(header_fill)
        .child(info_btn)
        .child(actions);

    if has_error && expanded {
        let err_msg = match &ext.status {
            ExtensionHealth::Error(msg) => msg.clone(),
            _ => String::new(),
        };
        let trace = ext
            .error_traceback
            .clone()
            .unwrap_or_else(|| "No Luau stack traceback available.".to_owned());
        let combined = if err_msg.is_empty() {
            trace
        } else {
            format!("{err_msg}\n{trace}")
        };
        col().w_full().child(main_row).child(
            col()
                .key(format!("ext-traceback-body-{}", ext.id))
                .w_full()
                .px(18.0)
                .pb(14.0)
                .child(
                    col()
                        .w_full()
                        .padding(10.0)
                        .radius(look.round(6.0))
                        .fill(c.danger.bg)
                        .border(1.0, c.danger.border)
                        .child(text(combined).font(kit.ty.small).color(c.danger.fg).wrap()),
                ),
        )
    } else {
        main_row
    }
}

/// Renders all schema fields for `ext` grouped into native Strata `group_card` controls.
#[must_use]
pub fn build_extension_schema_sections(
    state: &SettingsState,
    look: &Look,
    ext: &ExtensionSettingsDescriptor,
    needle: &str,
    menu_layer: &mut Vec<El>,
) -> Vec<El> {
    if ext.schema.is_empty() {
        return Vec::new();
    }

    let ext_matches_directly = needle.is_empty()
        || ext.id.to_ascii_lowercase().contains(needle)
        || ext.name.to_ascii_lowercase().contains(needle)
        || ext.description.to_ascii_lowercase().contains(needle)
        || SEARCH_KEYWORDS.contains(needle);

    let mut rows: Vec<Option<El>> = Vec::new();
    for field in &ext.schema {
        if !ext_matches_directly && !field_matches_needle(field, needle) {
            continue;
        }
        let current = ext.values.get(&field.key);
        rows.push(Some(render_schema_field(
            state, look, &ext.id, field, current, menu_layer,
        )));
    }

    group_card(look, rows).into_iter().collect()
}

/// Generic schema-driven control renderer turning a [`SettingFieldDescriptor`] into a native
/// Strata `controls.rs` row wired live to `SettingsState::update_extension_setting`.
#[must_use]
pub fn render_schema_field(
    state: &SettingsState,
    look: &Look,
    ext_id: &str,
    field: &SettingFieldDescriptor,
    current: Option<&Value>,
    menu_layer: &mut Vec<El>,
) -> El {
    let desc = field.description.as_deref().unwrap_or("");
    let row_key = format!("ext-{}-{}", ext_id, field.key);
    let ext_id_owned = ext_id.to_owned();
    let field_key_owned = field.key.clone();

    match &field.kind {
        SettingFieldType::Bool => {
            let checked = current.and_then(Value::as_bool).unwrap_or(false);
            switch_row(
                look,
                RowSpec::new(&row_key, &field.label, desc),
                checked,
                move |s, on, _| {
                    s.update_extension_setting(&ext_id_owned, &field_key_owned, Value::Bool(on));
                },
            )
        }
        SettingFieldType::Int {
            min,
            max,
            step,
            unit,
        } => {
            let lo = min.unwrap_or(-1_000_000) as f64;
            let hi = max.unwrap_or(1_000_000) as f64;
            let st = step.unwrap_or(1).max(1) as f64;
            let range = Range::new(lo, hi, st);
            let val = current
                .and_then(Value::as_i64)
                .map_or(lo.clamp(0.0, hi), |v| v as f64);
            let unit_str = unit.as_deref().unwrap_or("");

            let control = match control_kind_for_field(field) {
                RenderedControlKind::Slider => keyed_slider_control(
                    state,
                    look,
                    row_key.clone(),
                    field.label.clone(),
                    val,
                    range,
                    unit_str,
                    move |s, v, _| {
                        s.update_extension_setting(
                            &ext_id_owned,
                            &field_key_owned,
                            json!(v.round() as i64),
                        );
                    },
                ),
                _ => keyed_number_stepper(
                    look,
                    row_key.clone(),
                    field.label.clone(),
                    val,
                    range,
                    unit_str,
                    false,
                    move |s, v, _| {
                        s.update_extension_setting(
                            &ext_id_owned,
                            &field_key_owned,
                            json!(v.round() as i64),
                        );
                    },
                ),
            };
            option_row(look, RowSpec::new(&row_key, &field.label, desc), control)
        }
        SettingFieldType::Float {
            min,
            max,
            step,
            unit,
        } => {
            let lo = min.unwrap_or(0.0);
            let hi = max.unwrap_or(100.0);
            let st = step.filter(|s| s.is_finite() && *s > 0.0).unwrap_or(0.1);
            let range = Range::new(lo, hi, st);
            let val = current.and_then(Value::as_f64).unwrap_or(lo);
            let unit_str = unit.as_deref().unwrap_or("");

            let control = match control_kind_for_field(field) {
                RenderedControlKind::Slider => keyed_slider_control(
                    state,
                    look,
                    row_key.clone(),
                    field.label.clone(),
                    val,
                    range,
                    unit_str,
                    move |s, v, _| {
                        s.update_extension_setting(&ext_id_owned, &field_key_owned, json!(v));
                    },
                ),
                _ => keyed_number_stepper(
                    look,
                    row_key.clone(),
                    field.label.clone(),
                    val,
                    range,
                    unit_str,
                    false,
                    move |s, v, _| {
                        s.update_extension_setting(&ext_id_owned, &field_key_owned, json!(v));
                    },
                ),
            };
            option_row(look, RowSpec::new(&row_key, &field.label, desc), control)
        }
        SettingFieldType::Enum { options } => {
            let active_val = current
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or_else(|| options.first().map(|o| o.value.clone()))
                .unwrap_or_default();

            let control = if options.len() <= 3 {
                let choices = options
                    .iter()
                    .map(|opt| {
                        let ext_c = ext_id_owned.clone();
                        let key_c = field_key_owned.clone();
                        let val_c = opt.value.clone();
                        (
                            opt.label.clone(),
                            opt.value == active_val,
                            Rc::new(move |s: &mut SettingsState, _: &mut Tx| {
                                s.update_extension_setting(
                                    &ext_c,
                                    &key_c,
                                    Value::String(val_c.clone()),
                                );
                            }) as PickHandler,
                        )
                    })
                    .collect();
                segmented_toggles_owned(look, &row_key, choices)
            } else {
                let current_label = options
                    .iter()
                    .find(|opt| opt.value == active_val)
                    .map_or_else(|| active_val.clone(), |opt| opt.label.clone());
                let menu_opts = options
                    .iter()
                    .map(|opt| {
                        let ext_c = ext_id_owned.clone();
                        let key_c = field_key_owned.clone();
                        let val_c = opt.value.clone();
                        ChoiceOption::new(
                            opt.label.clone(),
                            opt.value == active_val,
                            move |s, _| {
                                s.update_extension_setting(
                                    &ext_c,
                                    &key_c,
                                    Value::String(val_c.clone()),
                                );
                            },
                        )
                    })
                    .collect();
                choice_menu(
                    state,
                    look,
                    ChoiceSpec {
                        id: Cow::Owned(row_key.clone()),
                        title: Cow::Owned(field.label.clone()),
                        current: current_label,
                        disabled: false,
                        options: menu_opts,
                    },
                    menu_layer,
                )
            };
            option_row(look, RowSpec::new(&row_key, &field.label, desc), control)
        }
        SettingFieldType::String {
            placeholder,
            secret,
        } => {
            let current_str = current.and_then(Value::as_str).unwrap_or("");
            let ph = placeholder.clone().unwrap_or_else(|| {
                if *secret {
                    "••••••••".to_owned()
                } else {
                    format!("Enter {}", field.label.to_ascii_lowercase())
                }
            });
            let control = keyed_text_field(
                state,
                look,
                row_key.clone(),
                field.label.clone(),
                ph,
                current_str,
                220.0,
                move |s, next_text, _| {
                    s.update_extension_setting(
                        &ext_id_owned,
                        &field_key_owned,
                        Value::String(next_text),
                    );
                },
            );
            option_row(look, RowSpec::new(&row_key, &field.label, desc), control)
        }
        SettingFieldType::StringList => {
            render_string_list_row(state, look, &ext_id_owned, field, current)
        }
        SettingFieldType::ObjectList { item_fields } => {
            render_object_list_row(state, look, &ext_id_owned, field, item_fields, current)
        }
    }
}

fn render_string_list_row(
    state: &SettingsState,
    look: &Look,
    ext_id: &str,
    field: &SettingFieldDescriptor,
    current: Option<&Value>,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let items: Vec<String> = current
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();

    let draft_key = format!("strlist-draft-{ext_id}-{}", field.key);
    let mut item_chips = col().w_full().gap(6.0);
    for (idx, item) in items.iter().enumerate() {
        let ext_c = ext_id.to_owned();
        let key_c = field.key.clone();
        let mut next_items = items.clone();
        next_items.remove(idx);

        item_chips = item_chips.child(
            row()
                .key(format!("strlist-{ext_id}-{}-{idx}", field.key))
                .w_full()
                .px(10.0)
                .py(6.0)
                .gap(8.0)
                .items_center()
                .radius(look.round(6.0))
                .fill(look.fill.muted)
                .border(1.0, panel_border(look))
                .child(
                    text(item.clone())
                        .font(kit.ty.ui_compact)
                        .color(c.text_base)
                        .grow(1.0),
                )
                .child(icon_button(
                    look,
                    format!("strlist-rm-{ext_id}-{}-{idx}", field.key),
                    format!("Remove {item}"),
                    IconName::Close,
                    false,
                    move |s, _| {
                        let arr: Vec<Value> = next_items
                            .iter()
                            .map(|v| Value::String(v.clone()))
                            .collect();
                        s.update_extension_setting(&ext_c, &key_c, Value::Array(arr));
                    },
                )),
        );
    }

    let ext_add = ext_id.to_owned();
    let key_add = field.key.clone();
    let draft_key_add = draft_key.clone();
    let items_for_add = items;

    let draft_input = keyed_draft_text_field(
        state,
        look,
        draft_key,
        format!("Add to {}", field.label),
        "Add item…".to_owned(),
        190.0,
    );
    let add_btn = action_button(
        look,
        format!("strlist-add-{ext_id}-{}", field.key),
        "Add",
        Some(IconName::PackagePlus),
        true,
        false,
        move |s, _| {
            let trimmed = s
                .draft_edits
                .get(&draft_key_add)
                .map(|ed| ed.text.trim().to_owned())
                .unwrap_or_default();
            if trimmed.is_empty() {
                return;
            }
            if let Some(ed) = s.draft_edits.get_mut(&draft_key_add) {
                ed.clear();
            }
            let mut next = items_for_add.clone();
            next.push(trimmed);
            let arr = next.into_iter().map(Value::String).collect();
            s.update_extension_setting(&ext_add, &key_add, Value::Array(arr));
        },
    );

    let mut body = col()
        .key(format!("settings-row-ext-{ext_id}-{}", field.key))
        .w_full()
        .px(18.0)
        .py(14.0)
        .gap(8.0)
        .child(
            text(field.label.clone())
                .font(kit.ty.ui_medium)
                .color(c.text_base),
        );
    if let Some(desc) = &field.description
        && !desc.is_empty()
    {
        body = body.child(
            text(desc.clone())
                .font(kit.ty.small)
                .color(c.text_muted)
                .wrap(),
        );
    }
    body.child(item_chips).child(
        row()
            .gap(8.0)
            .items_center()
            .child(draft_input)
            .child(add_btn),
    )
}

fn render_object_list_row(
    state: &SettingsState,
    look: &Look,
    ext_id: &str,
    field: &SettingFieldDescriptor,
    item_fields: &[SettingFieldDescriptor],
    current: Option<&Value>,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let objects: Vec<Map<String, Value>> = current
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(|v| v.as_object().cloned()).collect())
        .unwrap_or_default();

    let mut list_col = col().w_full().gap(8.0);
    for (idx, obj) in objects.iter().enumerate() {
        let mut fields_row = row().w_full().gap(8.0).items_center();
        for sub in item_fields {
            let sub_val = obj
                .get(&sub.key)
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or_else(|| obj.get(&sub.key).map(ToString::to_string))
                .unwrap_or_default();
            let input_key = format!("objlist-{ext_id}-{}-{idx}-{}", field.key, sub.key);
            let ext_c = ext_id.to_owned();
            let field_key_c = field.key.clone();
            let sub_key_c = sub.key.clone();
            let objects_c = objects.clone();
            let sub_kind = sub.kind.clone();
            let ph = sub.label.clone();

            fields_row = fields_row.child(keyed_text_field(
                state,
                look,
                input_key,
                sub.label.clone(),
                ph,
                &sub_val,
                160.0,
                move |s, next_str, _| {
                    let mut next_objs = objects_c.clone();
                    if let Some(entry) = next_objs.get_mut(idx) {
                        let parsed = match sub_kind {
                            SettingFieldType::Bool => {
                                Value::Bool(matches!(next_str.trim(), "true" | "1" | "yes"))
                            }
                            SettingFieldType::Int { .. } => next_str
                                .trim()
                                .parse::<i64>()
                                .map_or_else(|_| Value::String(next_str), |n| json!(n)),
                            SettingFieldType::Float { .. } => next_str
                                .trim()
                                .parse::<f64>()
                                .map_or_else(|_| Value::String(next_str), |n| json!(n)),
                            _ => Value::String(next_str),
                        };
                        entry.insert(sub_key_c.clone(), parsed);
                        let arr = next_objs.into_iter().map(Value::Object).collect();
                        s.update_extension_setting(&ext_c, &field_key_c, Value::Array(arr));
                    }
                },
            ));
        }

        let ext_rm = ext_id.to_owned();
        let field_rm = field.key.clone();
        let obj_prefix = format!("objlist-{ext_id}-{}-", field.key);
        let mut after_rm = objects.clone();
        after_rm.remove(idx);

        fields_row = fields_row.child(icon_button(
            look,
            format!("objlist-rm-{ext_id}-{}-{idx}", field.key),
            format!("Remove entry {}", idx + 1),
            IconName::Trash,
            false,
            move |s, _| {
                s.text_edits.retain(|k, _| !k.starts_with(&obj_prefix));
                let arr = after_rm.iter().cloned().map(Value::Object).collect();
                s.update_extension_setting(&ext_rm, &field_rm, Value::Array(arr));
            },
        ));

        list_col = list_col.child(
            row()
                .key(format!("objlist-item-{ext_id}-{}-{idx}", field.key))
                .w_full()
                .px(10.0)
                .py(8.0)
                .radius(look.round(6.0))
                .fill(look.fill.muted)
                .border(1.0, panel_border(look))
                .child(fields_row),
        );
    }

    let ext_add = ext_id.to_owned();
    let field_add = field.key.clone();
    let item_fields_add = item_fields.to_vec();
    let objects_add = objects;
    let add_btn = action_button(
        look,
        format!("objlist-add-{ext_id}-{}", field.key),
        format!("Add {}", field.label),
        Some(IconName::PackagePlus),
        true,
        false,
        move |s, _| {
            let mut next_objs = objects_add.clone();
            let mut blank = Map::new();
            for sub in &item_fields_add {
                let default_v = match &sub.kind {
                    SettingFieldType::Bool => Value::Bool(false),
                    SettingFieldType::Int { min, .. } => json!(min.unwrap_or(0)),
                    SettingFieldType::Float { min, .. } => json!(min.unwrap_or(0.0)),
                    SettingFieldType::Enum { options } => Value::String(
                        options
                            .first()
                            .map_or_else(String::new, |o| o.value.clone()),
                    ),
                    SettingFieldType::String { .. } => Value::String(String::new()),
                    SettingFieldType::StringList | SettingFieldType::ObjectList { .. } => {
                        Value::Array(Vec::new())
                    }
                };
                blank.insert(sub.key.clone(), default_v);
            }
            next_objs.push(blank);
            let arr = next_objs.into_iter().map(Value::Object).collect();
            s.update_extension_setting(&ext_add, &field_add, Value::Array(arr));
        },
    );

    let mut body = col()
        .key(format!("settings-row-ext-{ext_id}-{}", field.key))
        .w_full()
        .px(18.0)
        .py(14.0)
        .gap(8.0)
        .child(
            text(field.label.clone())
                .font(kit.ty.ui_medium)
                .color(c.text_base),
        );
    if let Some(desc) = &field.description
        && !desc.is_empty()
    {
        body = body.child(
            text(desc.clone())
                .font(kit.ty.small)
                .color(c.text_muted)
                .wrap(),
        );
    }
    body.child(list_col).child(row().child(add_btn))
}
