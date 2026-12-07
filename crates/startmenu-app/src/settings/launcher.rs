//! Launcher page: StartMenu vs Omacast layout, PinnedLayout, auto/custom top-inset, pinned items
//! manager, and `omarchy-menu.jsonc` live reload (`WI-08`).

use std::rc::Rc;

use rune::{El, Tx, col, row, text};
use startmenu_style::{IconName, LauncherLayout, Look, PinnedLayout};

use super::SettingsState;
use super::controls::{
    BadgeTone, PickHandler, Range, RowSpec, action_button, badge_pill, group_card, icon_button,
    keyed_number_stepper, option_row, section_heading, segmented_toggles, switch_row,
};

/// Searchable keywords for global settings search across the Launcher page.
pub const SEARCH_KEYWORDS: &str = "launcher startmenu omacast dialog layout pinned tiles list top inset auto custom pixels pins.toml unpin omarchy-menu.jsonc reload providers apps recent windows";

/// Returns `true` if `needle` (already lowercased) matches any setting or pinned item on this page.
#[must_use]
pub fn matches_search(state: &SettingsState, needle: &str) -> bool {
    if needle.is_empty() || SEARCH_KEYWORDS.contains(needle) {
        return true;
    }
    state.pinned_items.iter().any(|item| {
        item.id.to_ascii_lowercase().contains(needle)
            || item.label.to_ascii_lowercase().contains(needle)
    })
}

/// Builds all visible Launcher page sections filtered by `state.search_query`.
#[must_use]
pub fn build(state: &SettingsState) -> Vec<El> {
    let look = &state.look;
    let needle = state.search_query.text.trim().to_ascii_lowercase();
    let matches = |keywords: &str| needle.is_empty() || keywords.contains(&needle);

    let mut out = Vec::new();
    let mut first = true;

    if let Some(card) = layout_section(state, look, &matches) {
        out.push(section_heading(
            look,
            "LAUNCHER LAYOUT & POSITIONING",
            first,
        ));
        first = false;
        out.push(card);
    }

    if let Some(card) = pinned_items_section(state, look, &needle) {
        out.push(section_heading(look, "PINNED ITEMS (pins.toml)", first));
        first = false;
        out.push(card);
    }

    if let Some(card) = sources_section(look, &matches) {
        out.push(section_heading(look, "MENU SOURCES", first));
        out.push(card);
    }

    out
}

fn layout_section(
    state: &SettingsState,
    look: &Look,
    matches: &impl Fn(&str) -> bool,
) -> Option<El> {
    let mut rows = Vec::new();

    if matches("launcher layout startmenu omacast dialog centered top-left") {
        let current = state.settings.launcher_layout;
        let control = segmented_toggles(
            look,
            "settings-launcher-mode",
            vec![
                (
                    "StartMenu",
                    current == LauncherLayout::StartMenu,
                    Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                        s.update_settings(|cfg| cfg.launcher_layout = LauncherLayout::StartMenu);
                    }) as PickHandler,
                ),
                (
                    "Omacast",
                    current == LauncherLayout::Omacast,
                    Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                        s.update_settings(|cfg| cfg.launcher_layout = LauncherLayout::Omacast);
                    }),
                ),
            ],
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "launcher-layout",
                "Launcher style",
                "Anchor StartMenu below the top-left bar icon or center the wider Omacast command palette.",
            ),
            control,
        )));
    }

    if matches("launcher pinned layout tiles grid list view") {
        let current = state.settings.pinned_layout;
        let control = segmented_toggles(
            look,
            "settings-launcher-pinned-layout",
            vec![
                (
                    "Tiles",
                    current == PinnedLayout::Tiles,
                    Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                        s.update_settings(|cfg| cfg.pinned_layout = PinnedLayout::Tiles);
                    }) as PickHandler,
                ),
                (
                    "List",
                    current == PinnedLayout::List,
                    Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                        s.update_settings(|cfg| cfg.pinned_layout = PinnedLayout::List);
                    }),
                ),
            ],
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "launcher-pinned-layout",
                "Pinned items display",
                "Render pinned apps and shortcuts as a tile grid or compact vertical list.",
            ),
            control,
        )));
    }

    if matches("launcher top inset auto bar height gaps_out offset") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "launcher-top-inset-auto",
                "Automatic top inset from bar",
                "Track StatusBar thickness + Hyprland gaps_out automatically for StartMenu placement.",
            ),
            state.diagnostics.top_inset_auto,
            |s, auto, _| {
                let px = s.diagnostics.top_inset_px;
                s.set_launcher_top_inset(auto, px);
            },
        )));
    }

    if matches("launcher top inset custom pixels offset margin") {
        let disabled = state.diagnostics.top_inset_auto;
        let control = keyed_number_stepper(
            look,
            "launcher-top-inset-px".to_owned(),
            "Custom top inset".to_owned(),
            f64::from(state.diagnostics.top_inset_px),
            Range::new(0.0, 120.0, 1.0),
            "px",
            disabled,
            |s, v, _| {
                s.set_launcher_top_inset(false, v as f32);
            },
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "launcher-top-inset-custom",
                "Custom top inset",
                "Manual vertical clearance below the top monitor edge when Auto inset is turned off.",
            )
            .indented()
            .disabled(disabled),
            control,
        )));
    }

    group_card(look, rows)
}

fn pinned_items_section(state: &SettingsState, look: &Look, needle: &str) -> Option<El> {
    let generic_match =
        needle.is_empty() || "pinned items pins.toml unpin shortcuts apps".contains(needle);
    let matching: Vec<_> = state
        .pinned_items
        .iter()
        .filter(|item| {
            generic_match
                || item.id.to_ascii_lowercase().contains(needle)
                || item.label.to_ascii_lowercase().contains(needle)
        })
        .collect();

    if !generic_match && matching.is_empty() {
        return None;
    }

    let kit = &look.kit;
    let c = &kit.c;
    let mut rows: Vec<Option<El>> = Vec::new();

    if matching.is_empty() {
        rows.push(Some(
            row()
                .w_full()
                .px(18.0)
                .py(14.0)
                .child(
                    text("No pinned items yet. Right-click any app or Omarchy item in Start Menu to pin it.")
                        .font(kit.ty.small)
                        .color(c.text_muted),
                ),
        ));
    } else {
        for (idx, item) in matching.iter().enumerate() {
            let id = item.id.clone();
            let label = item.label.clone();
            let id_unpin = id.clone();
            let shortcut_badge = (idx < 10).then(|| {
                let digit = if idx == 9 {
                    "Alt+0".to_owned()
                } else {
                    format!("Alt+{}", idx + 1)
                };
                badge_pill(look, digit, BadgeTone::Muted)
            });

            let mut item_row = row()
                .key(format!("launcher-pin-{idx}-{id}"))
                .w_full()
                .px(18.0)
                .py(11.0)
                .gap(10.0)
                .items_center()
                .child(look.icon_el(IconName::Pin, 14.0, c.icon_accent))
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(2.0)
                        .child(text(label.clone()).font(kit.ty.ui).color(c.text_base))
                        .child(text(id).font(kit.ty.small).color(c.text_muted)),
                );
            if let Some(badge) = shortcut_badge {
                item_row = item_row.child(badge);
            }
            item_row = item_row.child(icon_button(
                look,
                format!("launcher-unpin-{idx}"),
                format!("Unpin {label}"),
                IconName::Close,
                false,
                move |s, _| {
                    s.unpin_launcher_item(&id_unpin);
                },
            ));
            rows.push(Some(item_row));
        }
    }

    group_card(look, rows)
}

fn sources_section(look: &Look, matches: &impl Fn(&str) -> bool) -> Option<El> {
    if !matches("omarchy-menu.jsonc reload sources menu providers refresh") {
        return None;
    }
    let btn = action_button(
        look,
        "launcher-reload-jsonc".to_owned(),
        "Reload omarchy-menu.jsonc",
        Some(IconName::Refresh),
        true,
        false,
        |s, _| {
            s.reload_launcher_menu();
        },
    );
    group_card(
        look,
        vec![Some(option_row(
            look,
            RowSpec::new(
                "launcher-reload",
                "Reload menu tree & providers",
                "Re-parse omarchy-menu.jsonc, pins.toml, desktop apps, and dynamic providers live.",
            ),
            btn,
        ))],
    )
}
