use std::collections::HashMap;

use serde_json::{Map, Value};

use crate::error::OmarchyError;
use crate::model::{MenuItem, MenuKind, MenuTree};

/// Translation entry loaded from `$OMARCHY_PATH/default/i18n/<code>/menu.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MenuTranslation {
    pub label: Option<String>,
    pub title: Option<String>,
    pub description: Option<String>,
}

/// Strips JSONC comments (`//` and `/* ... */`) and trailing commas outside quoted strings.
#[must_use]
pub fn strip_jsonc(raw: &str) -> String {
    let without_comments = strip_comments(raw);
    strip_trailing_commas(&without_comments)
}

fn strip_comments(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0;
    let mut in_string = false;
    let mut escaped = false;

    while i < bytes.len() {
        let ch = bytes[i];
        if in_string {
            if let Some(c) = raw[i..].chars().next() {
                out.push(c);
                i += c.len_utf8();
                if escaped {
                    escaped = false;
                } else if c == '\\' {
                    escaped = true;
                } else if c == '"' {
                    in_string = false;
                }
            }
            continue;
        }

        if ch == b'"' {
            in_string = true;
            out.push('"');
            i += 1;
            continue;
        }

        if ch == b'/' && i + 1 < bytes.len() {
            if bytes[i + 1] == b'/' {
                i += 2;
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            if bytes[i + 1] == b'*' {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    if bytes[i] == b'\n' {
                        out.push('\n');
                    }
                    i += 1;
                }
                i = (i + 2).min(bytes.len());
                continue;
            }
        }

        if let Some(c) = raw[i..].chars().next() {
            out.push(c);
            i += c.len_utf8();
        }
    }

    out
}

fn strip_trailing_commas(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0;
    let mut in_string = false;
    let mut escaped = false;

    while i < bytes.len() {
        let ch = bytes[i];
        if in_string {
            if let Some(c) = raw[i..].chars().next() {
                out.push(c);
                i += c.len_utf8();
                if escaped {
                    escaped = false;
                } else if c == '\\' {
                    escaped = true;
                } else if c == '"' {
                    in_string = false;
                }
            }
            continue;
        }

        if ch == b'"' {
            in_string = true;
            out.push('"');
            i += 1;
            continue;
        }

        if ch == b',' {
            let mut look = i + 1;
            while look < bytes.len() && bytes[look].is_ascii_whitespace() {
                look += 1;
            }
            if look < bytes.len() && matches!(bytes[look], b'}' | b']') {
                i += 1;
                continue;
            }
        }

        if let Some(c) = raw[i..].chars().next() {
            out.push(c);
            i += c.len_utf8();
        }
    }

    out
}

/// Raw JSON entry preserving which keys were explicitly specified so user extensions
/// override default entries on a per-field basis.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RawMenuEntry {
    pub id: String,
    pub parent: Option<String>,
    pub icon: Option<String>,
    pub icon_font: Option<String>,
    pub label: Option<String>,
    pub title: Option<String>,
    pub target: Option<String>,
    pub description: Option<String>,
    pub action: Option<String>,
    pub provider: Option<String>,
    pub aliases: Option<Vec<String>>,
    pub search_terms: Option<Vec<String>>,
    pub when: Option<String>,
    pub checked: Option<String>,
    pub disabled: Option<String>,
}

/// Parses an Omarchy `omarchy-menu.jsonc` file in declaration order.
///
/// # Errors
/// Returns [`OmarchyError::InvalidMenuJsonc`] if the stripped document is not valid JSON.
pub fn parse_menu_jsonc(raw: &str) -> Result<Vec<RawMenuEntry>, OmarchyError> {
    let stripped = strip_jsonc(raw);
    if stripped.trim().is_empty() {
        return Ok(Vec::new());
    }
    let parsed: Value = serde_json::from_str(&stripped)?;
    let Some(root_obj) = parsed.as_object() else {
        return Ok(Vec::new());
    };
    let source = root_obj
        .get("items")
        .and_then(Value::as_object)
        .unwrap_or(root_obj);

    let mut entries = Vec::with_capacity(source.len());
    for (id, value) in source {
        let Some(obj) = value.as_object() else {
            continue;
        };
        entries.push(parse_raw_entry(id, obj));
    }
    Ok(entries)
}

fn parse_raw_entry(id: &str, obj: &Map<String, Value>) -> RawMenuEntry {
    let get_str = |key: &str| obj.get(key).and_then(Value::as_str).map(str::to_owned);
    RawMenuEntry {
        id: id.to_owned(),
        parent: get_str("parent"),
        icon: get_str("icon"),
        icon_font: get_str("iconFont"),
        label: get_str("label"),
        title: get_str("title"),
        target: get_str("target"),
        description: get_str("description"),
        action: get_str("action"),
        provider: get_str("provider"),
        aliases: obj.get("aliases").map(normalize_string_list),
        search_terms: obj.get("searchTerms").map(normalize_string_list),
        when: get_str("when"),
        checked: get_str("checked"),
        disabled: get_str("disabled"),
    }
}

fn normalize_string_list(value: &Value) -> Vec<String> {
    match value {
        Value::Array(items) => items
            .iter()
            .filter_map(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect(),
        Value::String(s) if !s.is_empty() => vec![s.clone()],
        _ => Vec::new(),
    }
}

fn inferred_parent(id: &str) -> String {
    if id == "root" {
        return String::new();
    }
    match id.rsplit_once('.') {
        Some((parent, _)) => parent.to_owned(),
        None => "root".to_owned(),
    }
}

fn normalize_entry(raw: &RawMenuEntry) -> MenuItem {
    let parent = raw
        .parent
        .clone()
        .unwrap_or_else(|| inferred_parent(&raw.id));
    let action = raw.action.clone().unwrap_or_default();
    let target = raw.target.clone().unwrap_or_default();
    let kind = if !action.is_empty() {
        MenuKind::Action
    } else if !target.is_empty() {
        MenuKind::Link
    } else {
        MenuKind::Menu
    };
    let badge = classify_action_badge(&action);
    MenuItem {
        id: raw.id.clone(),
        parent,
        kind,
        badge,
        icon: raw.icon.clone().unwrap_or_default(),
        icon_font: raw.icon_font.clone().unwrap_or_default(),
        app_icon: String::new(),
        app_id: String::new(),
        label: raw.label.clone().unwrap_or_else(|| raw.id.clone()),
        title: raw.title.clone().unwrap_or_default(),
        target,
        description: raw.description.clone().unwrap_or_default(),
        action,
        provider: raw.provider.clone().unwrap_or_default(),
        provider_menu: None,
        aliases: raw.aliases.clone().unwrap_or_default(),
        search_terms: raw.search_terms.clone().unwrap_or_default(),
        when: raw.when.clone().unwrap_or_default(),
        checked: raw.checked.clone().unwrap_or_default(),
        disabled: raw.disabled.clone().unwrap_or_default(),
        order: 0,
    }
}

fn overlay_entry(base: &mut MenuItem, patch: &RawMenuEntry) {
    if let Some(parent) = &patch.parent {
        base.parent.clone_from(parent);
    }
    if let Some(icon) = &patch.icon {
        base.icon.clone_from(icon);
    }
    if let Some(icon_font) = &patch.icon_font {
        base.icon_font.clone_from(icon_font);
    }
    if let Some(label) = &patch.label {
        base.label.clone_from(label);
    }
    if let Some(title) = &patch.title {
        base.title.clone_from(title);
    }
    if let Some(target) = &patch.target {
        base.target.clone_from(target);
    }
    if let Some(description) = &patch.description {
        base.description.clone_from(description);
    }
    if let Some(action) = &patch.action {
        base.action.clone_from(action);
    }
    if let Some(provider) = &patch.provider {
        base.provider.clone_from(provider);
    }
    if let Some(aliases) = &patch.aliases {
        base.aliases.clone_from(aliases);
    }
    if let Some(search_terms) = &patch.search_terms {
        base.search_terms.clone_from(search_terms);
    }
    if let Some(when) = &patch.when {
        base.when.clone_from(when);
    }
    if let Some(checked) = &patch.checked {
        base.checked.clone_from(checked);
    }
    if let Some(disabled) = &patch.disabled {
        base.disabled.clone_from(disabled);
    }
    base.kind = if !base.action.is_empty() {
        MenuKind::Action
    } else if !base.target.is_empty() {
        MenuKind::Link
    } else {
        MenuKind::Menu
    };
    base.badge = classify_action_badge(&base.action);
}

fn classify_action_badge(action: &str) -> crate::model::AppBadge {
    let lower = action.to_ascii_lowercase();
    if lower.contains("omarchy-launch-webapp") || lower.contains("omarchy-launch-or-focus-webapp") {
        crate::model::AppBadge::WebApp
    } else if lower.contains("omarchy-launch-tui")
        || lower.contains("omarchy-launch-or-focus-tui")
        || lower.contains("xdg-terminal-exec")
    {
        crate::model::AppBadge::Tui
    } else {
        crate::model::AppBadge::None
    }
}

/// Parses an Omarchy menu i18n catalog JSON (`{ "<id>": { "label", "title", "description" } }`).
#[must_use]
pub fn parse_translation_catalog(raw: &str) -> HashMap<String, MenuTranslation> {
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(raw) else {
        return HashMap::new();
    };
    let mut catalog = HashMap::with_capacity(map.len());
    for (id, value) in map {
        let Some(obj) = value.as_object() else {
            continue;
        };
        let get_non_empty = |k: &str| {
            obj.get(k)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        catalog.insert(
            id,
            MenuTranslation {
                label: get_non_empty("label"),
                title: get_non_empty("title"),
                description: get_non_empty("description"),
            },
        );
    }
    catalog
}

/// Applies Omarchy's translation catalog onto default entries before merging user overrides,
/// moving replaced English labels into `search_terms` so English search continues working.
#[must_use]
pub fn apply_translations(
    defaults: &[RawMenuEntry],
    catalog: &HashMap<String, MenuTranslation>,
) -> Vec<RawMenuEntry> {
    defaults
        .iter()
        .map(|entry| {
            let Some(tr) = catalog.get(&entry.id) else {
                return entry.clone();
            };
            let mut next = entry.clone();
            if let Some(label) = &tr.label {
                if let Some(english) = &entry.label
                    && english != label
                    && !english.is_empty()
                {
                    let terms = next.search_terms.get_or_insert_with(Vec::new);
                    if !terms.iter().any(|t| t == english) {
                        terms.push(english.clone());
                    }
                }
                next.label = Some(label.clone());
            }
            if let Some(title) = &tr.title {
                next.title = Some(title.clone());
            }
            if let Some(description) = &tr.description {
                next.description = Some(description.clone());
            }
            next
        })
        .collect()
}

/// Merges Omarchy's default menu entries with user extension entries on a per-key basis
/// and injects the synthetic `root` item when absent.
#[must_use]
pub fn merge_menu_sources(
    default_entries: &[RawMenuEntry],
    user_entries: &[RawMenuEntry],
    root_label: Option<&str>,
) -> MenuTree {
    let mut items: HashMap<String, MenuItem> =
        HashMap::with_capacity(default_entries.len() + user_entries.len() + 1);
    let mut order: Vec<String> = Vec::with_capacity(default_entries.len() + user_entries.len() + 1);

    for raw in default_entries.iter().chain(user_entries.iter()) {
        if raw.id.is_empty() {
            continue;
        }
        if let Some(existing) = items.get_mut(&raw.id) {
            overlay_entry(existing, raw);
        } else {
            order.push(raw.id.clone());
            items.insert(raw.id.clone(), normalize_entry(raw));
        }
    }

    if !items.contains_key("root") {
        let label = root_label
            .filter(|s| !s.is_empty())
            .unwrap_or("Go")
            .to_owned();
        items.insert(
            "root".to_owned(),
            MenuItem {
                id: "root".to_owned(),
                parent: String::new(),
                kind: MenuKind::Menu,
                label,
                ..MenuItem::default()
            },
        );
        order.insert(0, "root".to_owned());
    }

    for (idx, id) in order.iter().enumerate() {
        if let Some(entry) = items.get_mut(id) {
            entry.order = idx;
        }
    }

    MenuTree { items, order }
}

/// Replaces all `MenuKind::App` rows with a fresh desktop entry list without duplicating ids.
pub fn merge_app_rows(tree: &mut MenuTree, app_rows: Vec<MenuItem>) {
    let mut next_items = HashMap::with_capacity(tree.items.len() + app_rows.len());
    let mut next_order = Vec::with_capacity(tree.order.len() + app_rows.len());

    for id in &tree.order {
        let Some(existing) = tree.items.get(id) else {
            continue;
        };
        if existing.kind == MenuKind::App {
            continue;
        }
        next_order.push(id.clone());
        next_items.insert(id.clone(), existing.clone());
    }

    for mut row in app_rows {
        if row.id.is_empty() || next_items.contains_key(&row.id) {
            continue;
        }
        row.order = next_order.len();
        next_order.push(row.id.clone());
        next_items.insert(row.id.clone(), row);
    }

    tree.items = next_items;
    tree.order = next_order;
}

/// Replaces all rows previously contributed by `menu_id`'s dynamic provider.
pub fn swap_provider_rows(tree: &mut MenuTree, menu_id: &str, rows: Vec<MenuItem>) {
    let mut next_items = HashMap::with_capacity(tree.items.len() + rows.len());
    let mut next_order = Vec::with_capacity(tree.order.len() + rows.len());

    for id in &tree.order {
        let Some(existing) = tree.items.get(id) else {
            continue;
        };
        if existing.provider_menu.as_deref() == Some(menu_id) {
            continue;
        }
        next_order.push(id.clone());
        next_items.insert(id.clone(), existing.clone());
    }

    for mut row in rows {
        if row.id.is_empty() || next_items.contains_key(&row.id) {
            continue;
        }
        row.provider_menu = Some(menu_id.to_owned());
        row.order = next_order.len();
        next_order.push(row.id.clone());
        next_items.insert(row.id.clone(), row);
    }

    tree.items = next_items;
    tree.order = next_order;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_jsonc_preserves_urls_inside_strings() {
        let input = r#"{
            // Root Menu
            "learn.omarchy": {
                "icon": "x",
                "label": "Omarchy",
                "action": "omarchy-launch-webapp 'https://omarchy.org/manual/'",
            },
        }"#;
        let entries = parse_menu_jsonc(input).expect("valid jsonc");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].id, "learn.omarchy");
        assert_eq!(
            entries[0].action.as_deref(),
            Some("omarchy-launch-webapp 'https://omarchy.org/manual/'")
        );
    }

    #[test]
    fn merge_preserves_order_and_user_overrides_per_field() {
        let defaults = parse_menu_jsonc(
            r#"{
                "apps": { "icon": "a", "label": "Apps", "provider": "apps" },
                "about": { "icon": "i", "label": "About", "action": "omarchy-launch-about" }
            }"#,
        )
        .expect("defaults");
        let user = parse_menu_jsonc(
            r#"{
                "about": { "label": "About Me" },
                "custom": { "icon": "*", "label": "Custom", "action": "true" }
            }"#,
        )
        .expect("user");

        let tree = merge_menu_sources(&defaults, &user, None);
        assert_eq!(tree.order, vec!["root", "apps", "about", "custom"]);
        let about = tree.get("about").expect("about entry");
        assert_eq!(about.label, "About Me");
        assert_eq!(about.icon, "i");
        assert_eq!(about.action, "omarchy-launch-about");
        assert_eq!(about.kind, MenuKind::Action);
    }

    #[test]
    fn shipped_omarchy_menu_parses_in_declared_root_order() {
        let path = std::path::Path::new("/usr/share/omarchy/default/omarchy/omarchy-menu.jsonc");
        if !path.is_file() {
            return;
        }
        let raw = std::fs::read_to_string(path).expect("read shipped omarchy menu");
        let entries = parse_menu_jsonc(&raw).expect("parse shipped omarchy menu");
        let tree = merge_menu_sources(&entries, &[], None);
        let root_children: Vec<&str> = tree
            .order
            .iter()
            .filter_map(|id| tree.get(id))
            .filter(|item| item.parent == "root")
            .map(|item| item.id.as_str())
            .collect();
        assert_eq!(
            root_children.first().copied(),
            Some("apps"),
            "root menu should start with apps"
        );
        assert_eq!(
            root_children.last().copied(),
            Some("system"),
            "root menu should end with system"
        );
        assert!(root_children.len() >= 8);
    }
}
