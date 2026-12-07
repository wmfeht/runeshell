//! About & Diagnostics page: versions, live config paths, extension diagnostics summary,
//! Reload All, and Reset Defaults (`WI-08`).

use rune::{El, col, el, row, spacer, text};
use startmenu_style::IconName;

use super::SettingsState;
use super::bridge::ExtensionHealth;
use super::controls::{
    BadgeTone, RowSpec, action_button, badge_pill, group_card, option_row, panel_border,
    section_heading,
};

/// Searchable keywords for global settings search across the About page.
pub const SEARCH_KEYWORDS: &str = "about diagnostics version runeshell rune strata luau config paths shell.json shell.toml settings.toml pins.toml extensions reload all reset defaults shortcut";

/// Returns `true` if `needle` (already lowercased) matches anything on the About page.
#[must_use]
pub fn matches_search(state: &SettingsState, needle: &str) -> bool {
    if needle.is_empty() || SEARCH_KEYWORDS.contains(needle) {
        return true;
    }
    state
        .diagnostics
        .version_info
        .to_ascii_lowercase()
        .contains(needle)
        || state.diagnostics.config_paths.iter().any(|(k, v)| {
            k.to_ascii_lowercase().contains(needle) || v.to_ascii_lowercase().contains(needle)
        })
}

/// Builds all visible About & Diagnostics sections filtered by `state.search_query`.
#[must_use]
pub fn build(state: &SettingsState) -> Vec<El> {
    let look = &state.look;
    let kit = &look.kit;
    let c = &kit.c;
    let needle = state.search_query.text.trim().to_ascii_lowercase();
    let matches = |keywords: &str| needle.is_empty() || keywords.contains(&needle);

    let mut blocks = Vec::new();
    let mut first = true;

    if matches("about runeshell omarchy startmenu version strata rune luau")
        || (!needle.is_empty()
            && state
                .diagnostics
                .version_info
                .to_ascii_lowercase()
                .contains(&needle))
    {
        let logo = el()
            .size(54.0, 54.0)
            .min_w(54.0)
            .min_h(54.0)
            .radius(look.round(12.0))
            .fill(kit.c.layer_01)
            .border(1.0, panel_border(look))
            .center()
            .child(look.icon_el(IconName::StrataLogo, 30.0, c.text_base));

        let identity_row = row()
            .w_full()
            .px(18.0)
            .py(18.0)
            .gap(look.space.lg)
            .items_center()
            .child(logo)
            .child(
                col()
                    .grow(1.0)
                    .min_w(0.0)
                    .gap(3.0)
                    .child(
                        row()
                            .gap(look.space.sm)
                            .items_center()
                            .child(
                                text("RuneShell · Omarchy Shell Settings")
                                    .font(look.ty.title)
                                    .color(c.text_base),
                            )
                            .child(badge_pill(
                                look,
                                format!("v{}", env!("CARGO_PKG_VERSION")),
                                BadgeTone::Accent,
                            )),
                    )
                    .child(
                        text(state.diagnostics.version_info.clone())
                            .font(kit.ty.small)
                            .color(c.text_muted),
                    ),
            );

        if let Some(card) = group_card(look, vec![Some(identity_row)]) {
            blocks.push(card);
            first = false;
        }
    }

    if matches("extensions diagnostics active disabled error luau health") {
        let active_count = state
            .extensions
            .iter()
            .filter(|e| matches!(e.status, ExtensionHealth::Active))
            .count();
        let disabled_count = state
            .extensions
            .iter()
            .filter(|e| matches!(e.status, ExtensionHealth::Disabled))
            .count();
        let error_count = state
            .extensions
            .iter()
            .filter(|e| matches!(e.status, ExtensionHealth::Error(_)))
            .count();

        let pills = row()
            .gap(8.0)
            .items_center()
            .child(badge_pill(
                look,
                format!("{active_count} active"),
                BadgeTone::Accent,
            ))
            .child(badge_pill(
                look,
                format!("{disabled_count} disabled"),
                BadgeTone::Muted,
            ))
            .child(badge_pill(
                look,
                format!("{error_count} errors"),
                if error_count > 0 {
                    BadgeTone::Danger
                } else {
                    BadgeTone::Muted
                },
            ));

        blocks.push(section_heading(look, "EXTENSION DIAGNOSTICS", first));
        first = false;
        if let Some(card) = group_card(
            look,
            vec![Some(option_row(
                look,
                RowSpec::new(
                    "about-ext-health",
                    "Installed .luau extensions",
                    "Live runtime status across all bundled and user extensions.",
                ),
                pills,
            ))],
        ) {
            blocks.push(card);
        }
    }

    let paths_static_match =
        matches("configuration paths files shell.json shell.toml settings.toml pins.toml shortcut");
    let paths_dynamic_match = !needle.is_empty()
        && state.diagnostics.config_paths.iter().any(|(k, v)| {
            k.to_ascii_lowercase().contains(&needle) || v.to_ascii_lowercase().contains(&needle)
        });
    if paths_static_match || paths_dynamic_match {
        blocks.push(section_heading(look, "CONFIGURATION PATHS", first));
        first = false;

        let mut path_rows: Vec<Option<El>> = Vec::new();
        for (idx, (label, path)) in state.diagnostics.config_paths.iter().enumerate() {
            if !paths_static_match
                && !label.to_ascii_lowercase().contains(&needle)
                && !path.to_ascii_lowercase().contains(&needle)
            {
                continue;
            }
            path_rows.push(Some(option_row(
                look,
                RowSpec::new(
                    &format!("about-path-{idx}"),
                    label,
                    "Watched live and persisted atomically on change.",
                ),
                text(path.clone())
                    .font(kit.ty.small)
                    .color(c.text_muted)
                    .truncate_middle(),
            )));
        }

        if paths_static_match {
            if let Some(settings_path) = &state.settings_path {
                path_rows.push(Some(option_row(
                    look,
                    RowSpec::new(
                        "about-launcher-settings-path",
                        "Launcher settings file",
                        "Saved automatically as you change launcher appearance options.",
                    ),
                    text(settings_path.display().to_string())
                        .font(kit.ty.small)
                        .color(c.text_muted)
                        .truncate_middle(),
                )));
            }

            path_rows.push(Some(option_row(
                look,
                RowSpec::new(
                    "about-shortcut",
                    "Open from Start Menu",
                    "Press Ctrl+, while the launcher is open, or run `runeshell ipc call shell settings`.",
                ),
                row().items_center().child(spacer()).child(
                    text("Ctrl ,")
                        .font(kit.ty.small_medium)
                        .color(c.text_muted)
                        .px(8.0)
                        .py(3.0)
                        .radius(look.round(5.0))
                        .fill(look.fill.muted)
                        .border(1.0, panel_border(look)),
                ),
            )));
        }

        if let Some(card) = group_card(look, path_rows) {
            blocks.push(card);
        }
    }

    if matches("maintenance reload all reset defaults restore") {
        blocks.push(section_heading(look, "MAINTENANCE", first));
        let reload_btn = action_button(
            look,
            "about-reload-all".to_owned(),
            "Reload All",
            Some(IconName::Refresh),
            true,
            false,
            |s, _| {
                s.reload_all();
            },
        );
        let reset_btn = action_button(
            look,
            "about-reset-defaults".to_owned(),
            "Reset Defaults",
            Some(IconName::Trash),
            false,
            false,
            |s, _| {
                s.reset_defaults(None);
            },
        );
        if let Some(card) = group_card(
            look,
            vec![
                Some(option_row(
                    look,
                    RowSpec::new(
                        "about-reload",
                        "Reload all extensions & config",
                        "Re-read shell.json, shell.toml, omarchy-menu.jsonc, and hot-reload all .luau extensions.",
                    ),
                    reload_btn,
                )),
                Some(option_row(
                    look,
                    RowSpec::new(
                        "about-reset",
                        "Reset defaults",
                        "Restore default bar layout, shell.toml visual overrides, and launcher settings.",
                    ),
                    reset_btn,
                )),
            ],
        ) {
            blocks.push(card);
        }
    }

    blocks
}
