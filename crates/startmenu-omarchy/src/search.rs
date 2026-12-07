use std::cmp::Ordering;

use crate::model::{DisplayRow, GuardResults, MenuItem, MenuKind, MenuTree, RowSection};
use crate::pins::PinStore;

/// Normalizes a dotted/slugged identifier into space-separated search tokens.
#[must_use]
pub fn searchable_token(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut prev_space = false;
    for ch in value.chars() {
        if matches!(ch, '.' | '_' | '-') {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = ch.is_whitespace();
        }
    }
    out
}

/// Returns the final `.`-separated segment of an Omarchy item id.
#[must_use]
pub fn leaf_id_for(id: &str) -> &str {
    id.rsplit('.').next().unwrap_or(id)
}

/// Builds the lowercase search haystack for an entry (label, leaf id, aliases, search terms).
#[must_use]
pub fn name_search_text(entry: &MenuItem) -> String {
    let mut parts = Vec::with_capacity(2 + entry.aliases.len() + entry.search_terms.len());
    parts.push(entry.label.clone());
    parts.push(searchable_token(leaf_id_for(&entry.id)));
    for alias in entry.aliases.iter().chain(entry.search_terms.iter()) {
        parts.push(searchable_token(alias));
    }
    parts.join(" ").to_lowercase()
}

fn term_in_search_words(term: &str, text: &str) -> bool {
    text.split_whitespace().any(|word| word == term)
}

fn description_text_matches(query: &str, text: &str) -> bool {
    query
        .split_whitespace()
        .all(|term| term_in_search_words(term, text))
}

/// Checks whether `entry` matches `query` following Omarchy's `MenuModel.js` rules.
#[must_use]
pub fn matches_query(entry: &MenuItem, query: &str, visible: bool) -> bool {
    if !visible || entry.id == "root" {
        return false;
    }
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return true;
    }
    let name_text = name_search_text(entry);
    let description_text = entry.description.to_lowercase();

    for term in trimmed.to_lowercase().split_whitespace() {
        if name_text.contains(term) {
            continue;
        }
        if term_in_search_words(term, &description_text) {
            continue;
        }
        return false;
    }
    true
}

/// Computes Omarchy's search rank (lower is better), giving pinned items a subtle tie-break edge.
#[must_use]
pub fn search_score(tree: &MenuTree, entry: &MenuItem, query: &str, pinned: bool) -> i64 {
    let needle = query.trim().to_lowercase();
    let label = entry.label.to_lowercase();
    let name_text = name_search_text(entry);
    let description_text = entry.description.to_lowercase();

    let mut score: i64 = if label == needle {
        if entry.parent == "root" { 2 } else { 0 }
    } else if entry.kind == MenuKind::App && label.split_whitespace().any(|w| w == needle) {
        0
    } else if label.starts_with(&needle) {
        10
    } else if label.contains(&needle) {
        30
    } else if name_text.contains(&needle) {
        40
    } else if description_text_matches(&needle, &description_text) {
        60
    } else {
        80
    };

    if entry.is_container() {
        score -= 2;
    }
    if entry.kind == MenuKind::App {
        score -= 5;
    }
    if pinned {
        score -= 1;
    }

    let depth = i64::try_from(tree.depth_for(&entry.id)).unwrap_or(32);
    let order = i64::try_from(entry.order).unwrap_or(i64::MAX / 4);
    score
        .saturating_mul(1000)
        .saturating_add(depth.saturating_mul(25))
        .saturating_add(order)
}

/// Builds the ordered display rows for `active_menu` and `query`, layering pinned items
/// at the top of the root menu while preserving Omarchy's item ordering everywhere else.
#[must_use]
pub fn build_display_rows(
    tree: &MenuTree,
    guards: &GuardResults,
    pins: &PinStore,
    active_menu: &str,
    query: &str,
) -> Vec<DisplayRow> {
    let active = if tree.get(active_menu).is_some() {
        active_menu
    } else {
        "root"
    };
    let trimmed = query.trim();

    if !trimmed.is_empty() {
        let mut current_rows = Vec::new();
        let mut drilldown_rows = Vec::new();

        for id in &tree.order {
            let Some(entry) = tree.get(id) else {
                continue;
            };
            if entry.id == "root" || !tree.is_descendant_of(&entry.id, active) {
                continue;
            }
            let visible = tree.is_visible(guards, entry) && !MenuTree::is_disabled(guards, entry);
            if !matches_query(entry, trimmed, visible) {
                continue;
            }
            let pinned = pins.is_pinned(&entry.id);
            let detail = tree.parent_path_for(&entry.id);
            let score = search_score(tree, entry, trimmed, pinned);
            let section = if entry.parent == active {
                RowSection::Main
            } else {
                RowSection::Drilldown
            };
            let row = make_display_row(tree, guards, entry, detail, score, section, pinned);
            if section == RowSection::Main {
                current_rows.push(row);
            } else {
                drilldown_rows.push(row);
            }
        }

        let cmp = |a: &DisplayRow, b: &DisplayRow| {
            a.score
                .cmp(&b.score)
                .then_with(|| a.path.to_lowercase().cmp(&b.path.to_lowercase()))
        };
        current_rows.sort_by(cmp);
        drilldown_rows.sort_by(cmp);

        current_rows.extend(drilldown_rows);
        return current_rows;
    }

    let mut rows = Vec::new();

    // Pinned items float to the top of the root menu so frequently used deep items are one Enter away.
    if active == "root" {
        for pin_id in pins.ids() {
            let Some(entry) = tree.get(&pin_id) else {
                continue;
            };
            if !tree.is_visible(guards, entry) {
                continue;
            }
            let detail = {
                let parent = tree.parent_path_for(&entry.id);
                if parent.is_empty() {
                    entry.description.clone()
                } else {
                    parent
                }
            };
            rows.push(make_display_row(
                tree,
                guards,
                entry,
                detail,
                0,
                RowSection::Pinned,
                true,
            ));
        }
    }

    let mut main_rows = Vec::new();
    for id in &tree.order {
        let Some(child) = tree.get(id) else {
            continue;
        };
        if child.parent != active || !tree.is_visible(guards, child) {
            continue;
        }
        let pinned = pins.is_pinned(&child.id);
        let order = i64::try_from(child.order).unwrap_or(0);
        main_rows.push(make_display_row(
            tree,
            guards,
            child,
            child.description.clone(),
            order,
            RowSection::Main,
            pinned,
        ));
    }

    if active == "apps" {
        main_rows.sort_by(
            |a, b| match a.label.to_lowercase().cmp(&b.label.to_lowercase()) {
                Ordering::Equal => a.item_id.cmp(&b.item_id),
                other => other,
            },
        );
    }

    rows.extend(main_rows);
    rows
}

fn make_display_row(
    tree: &MenuTree,
    guards: &GuardResults,
    entry: &MenuItem,
    detail: String,
    score: i64,
    section: RowSection,
    pinned: bool,
) -> DisplayRow {
    let target = entry.open_target().to_owned();
    let child_count = if entry.is_container() {
        tree.child_count(&target)
    } else {
        0
    };
    DisplayRow {
        item_id: entry.id.clone(),
        kind: entry.kind,
        badge: entry.badge,
        icon: entry.icon.clone(),
        icon_font: entry.icon_font.clone(),
        app_icon: entry.app_icon.clone(),
        app_id: entry.app_id.clone(),
        label: MenuTree::label_for(guards, entry),
        target,
        detail,
        path: tree.path_for(&entry.id),
        child_count,
        action: entry.action.clone(),
        provider: entry.provider.clone(),
        disabled: MenuTree::is_disabled(guards, entry),
        checked: MenuTree::is_marked(guards, entry),
        pinned,
        score,
        section,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jsonc::{merge_menu_sources, parse_menu_jsonc};

    #[test]
    fn root_surfaces_pins_first_then_omarchy_order() {
        let entries = parse_menu_jsonc(
            r#"{
                "apps": { "icon": "a", "label": "Apps", "provider": "apps" },
                "appearance": { "icon": "p", "label": "Appearance" },
                "appearance.theme": { "icon": "t", "label": "Theme", "action": "omarchy-theme" },
                "system": { "icon": "s", "label": "System" },
                "system.lock": { "icon": "l", "label": "Lock", "action": "omarchy-lock" }
            }"#,
        )
        .expect("parse");
        let tree = merge_menu_sources(&entries, &[], None);
        let pins = PinStore::from_ids(["system.lock".to_owned(), "appearance.theme".to_owned()]);
        let rows = build_display_rows(&tree, &GuardResults::default(), &pins, "root", "");

        let ids: Vec<_> = rows
            .iter()
            .map(|r| (r.section, r.item_id.as_str()))
            .collect();
        assert_eq!(
            ids,
            vec![
                (RowSection::Pinned, "system.lock"),
                (RowSection::Pinned, "appearance.theme"),
                (RowSection::Main, "apps"),
                (RowSection::Main, "appearance"),
                (RowSection::Main, "system"),
            ]
        );
        assert_eq!(rows[0].detail, "System");
        assert_eq!(rows[1].detail, "Appearance");
    }

    #[test]
    fn search_ranks_matches_and_splits_drilldown_section() {
        let entries = parse_menu_jsonc(
            r#"{
                "appearance": { "icon": "p", "label": "Appearance", "aliases": ["style"] },
                "appearance.theme": { "icon": "t", "label": "Theme", "aliases": ["themes"], "action": "theme" },
                "system": { "icon": "s", "label": "System" },
                "system.lock": { "icon": "l", "label": "Lock", "action": "lock" }
            }"#,
        )
        .expect("parse");
        let tree = merge_menu_sources(&entries, &[], None);
        let rows = build_display_rows(
            &tree,
            &GuardResults::default(),
            &PinStore::default(),
            "root",
            "theme",
        );

        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].item_id, "appearance.theme");
        assert_eq!(rows[0].section, RowSection::Drilldown);
        assert_eq!(rows[0].detail, "Appearance");
    }
}
