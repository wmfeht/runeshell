//! Omarchy menu route parsing and resolution (`share`, `reminder-set`,
//! `trigger.capture.screenrecord`, `apps`, JSON `{"menu":"..."}` payloads, etc.).

use serde_json::{Value, json};

use crate::model::{MenuItem, MenuKind, MenuTree};
use crate::search::leaf_id_for;

/// Built-in top-level Start Menu routes handled natively without requiring a static submenu node.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BuiltInMenuRoute {
    Root,
    Apps,
    Windows,
    Recent,
    Settings,
    Keybindings,
}

impl BuiltInMenuRoute {
    /// Canonical lowercase identifier for this built-in route.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Root => "root",
            Self::Apps => "apps",
            Self::Windows => "windows",
            Self::Recent => "recent",
            Self::Settings => "settings",
            Self::Keybindings => "keybindings",
        }
    }
}

/// Outcome of resolving an Omarchy menu route string or JSON payload against a [`MenuTree`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolvedMenuRoute {
    /// Built-in top-level Start Menu route (`root`, `apps`, `windows`, `recent`, `settings`, `keybindings`).
    BuiltInRoute(BuiltInMenuRoute),
    /// Resolved submenu container plus its ancestor breadcrumb chain below `root`
    /// (e.g. `["trigger", "trigger.capture", "trigger.capture.screenrecord"]`).
    Submenu(Vec<String>),
    /// Resolved leaf menu action item together with its parent submenu breadcrumb chain and command.
    Action {
        item_id: String,
        parent_path: Vec<String>,
        command: String,
    },
    /// Native in-process RuneShell modal redirect (e.g. `runeshell.reminders`,
    /// `omarchy.theme-picker`, `omarchy.background-picker`, `runeshell.clipboard`,
    /// `runeshell.emojis`).
    ModalRedirect { modal_id: &'static str, args: Value },
}

impl ResolvedMenuRoute {
    /// Canonical route identity key used to compare whether two route requests (such as `"share"`,
    /// `{"menu":"share"}`, and `"trigger.share"`) target the exact same destination.
    #[must_use]
    pub fn canonical_route_key(&self) -> String {
        match self {
            Self::BuiltInRoute(route) => format!("builtin:{}", route.as_str()),
            Self::Submenu(path) => path
                .last()
                .map_or_else(|| "builtin:root".to_owned(), |id| format!("submenu:{id}")),
            Self::Action { item_id, .. } => format!("action:{item_id}"),
            Self::ModalRedirect { modal_id, .. } => format!("modal:{modal_id}"),
        }
    }

    /// Target submenu ID if this resolved route is a [`Self::Submenu`].
    #[must_use]
    pub fn submenu_id(&self) -> Option<&str> {
        match self {
            Self::Submenu(path) => path.last().map(String::as_str),
            _ => None,
        }
    }
}

/// Extracts an Omarchy menu route from either a plain route string (`"share"`,
/// `"trigger.capture.screenrecord"`, `"apps"`) or a JSON payload (`{"menu":"share"}`,
/// `{"route":"apps"}`, `{"mode":"keybindings"}`).
///
/// Returns `None` for empty inputs, empty JSON objects, or malformed JSON objects so callers can
/// safely fall back to `"root"`.
#[must_use]
pub fn parse_omarchy_menu_route(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    if trimmed.starts_with('{') {
        let parsed: Value = serde_json::from_str(trimmed).ok()?;
        let obj = parsed.as_object()?;
        for key in ["menu", "route", "mode"] {
            if let Some(value) = obj.get(key).and_then(Value::as_str) {
                let candidate = value.trim();
                if !candidate.is_empty() {
                    return Some(candidate.to_owned());
                }
            }
        }
        return None;
    }

    if trimmed.starts_with('"')
        && trimmed.ends_with('"')
        && let Ok(unwrapped) = serde_json::from_str::<String>(trimmed)
    {
        let candidate = unwrapped.trim();
        return (!candidate.is_empty()).then(|| candidate.to_owned());
    }

    Some(trimmed.to_owned())
}

/// Resolves any Omarchy menu route string or JSON payload against `tree`.
///
/// Resolution order:
/// 1. Parse raw payload via [`parse_omarchy_menu_route`] (empty/invalid -> `BuiltInRoute(Root)`).
/// 2. Known modal redirect tokens (`reminder-set`, `theme`, `background`, `clipboard`, `emojis`, ...).
/// 3. Top-level built-in routes (`root`, `apps`, `windows`, `recent`, `settings`, `keybindings`).
/// 4. Exact menu item ID match in `tree`.
/// 5. Explicit Omarchy `aliases` match in `tree` (non-app entries).
/// 6. Dotted path traversal (`style.theme`, `trigger.capture.screenrecord`, ...) matching `id`,
///    leaf segment, `aliases`, or case-insensitive `label`.
/// 7. Leaf-ID or case-insensitive label match across `tree` (preferring containers and shallower
///    depth).
/// 8. Safe fallback to `BuiltInRoute(Root)` for unknown routes.
#[must_use]
pub fn resolve_omarchy_menu_route(tree: &MenuTree, route: &str) -> ResolvedMenuRoute {
    let Some(extracted) = parse_omarchy_menu_route(route) else {
        return ResolvedMenuRoute::BuiltInRoute(BuiltInMenuRoute::Root);
    };
    let normalized = normalize_token(&extracted);
    if normalized.is_empty() {
        return ResolvedMenuRoute::BuiltInRoute(BuiltInMenuRoute::Root);
    }

    if let Some((modal_id, args)) = modal_redirect_for_token(&normalized) {
        return ResolvedMenuRoute::ModalRedirect { modal_id, args };
    }

    if let Some(builtin) = builtin_route_for_token(&normalized) {
        return ResolvedMenuRoute::BuiltInRoute(builtin);
    }

    let matched = resolve_exact_id(tree, &normalized)
        .or_else(|| resolve_explicit_alias(tree, &normalized))
        .or_else(|| resolve_dotted_path(tree, &normalized))
        .or_else(|| resolve_short_name(tree, &normalized));

    match matched {
        Some(entry) => classify_matched_item(tree, entry),
        None => ResolvedMenuRoute::BuiltInRoute(BuiltInMenuRoute::Root),
    }
}

fn normalize_token(input: &str) -> String {
    input.trim().to_ascii_lowercase().replace('_', "-")
}

fn normalize_label(label: &str) -> String {
    let mut out = String::with_capacity(label.len());
    let mut prev_dash = false;
    for ch in label.trim().chars() {
        if ch.is_whitespace() || ch == '_' || ch == '-' {
            if !prev_dash {
                out.push('-');
                prev_dash = true;
            }
        } else {
            for lower in ch.to_lowercase() {
                out.push(lower);
            }
            prev_dash = false;
        }
    }
    out
}

fn modal_redirect_for_token(token: &str) -> Option<(&'static str, Value)> {
    match token {
        "reminder-set"
        | "remind"
        | "reminders"
        | "trigger.reminder.set"
        | "omarchy.reminders"
        | "runeshell.reminders" => Some(("runeshell.reminders", json!({}))),
        "theme" | "themes" | "appearance.theme" | "style.theme" | "omarchy.theme-picker" => {
            Some(("omarchy.theme-picker", json!({})))
        }
        "background"
        | "backgrounds"
        | "wallpaper"
        | "wallpapers"
        | "appearance.background"
        | "style.background"
        | "omarchy.background-picker" => Some(("omarchy.background-picker", json!({}))),
        "clipboard"
        | "clipboard-history"
        | "trigger.clipboard-history"
        | "omarchy.clipboard"
        | "runeshell.clipboard" => Some(("runeshell.clipboard", json!({}))),
        "emoji" | "emojis" | "trigger.emoji" | "omarchy.emojis" | "runeshell.emojis" => {
            Some(("runeshell.emojis", json!({})))
        }
        _ => None,
    }
}

fn builtin_route_for_token(token: &str) -> Option<BuiltInMenuRoute> {
    match token {
        "" | "root" | "go" | "menu" | "home" => Some(BuiltInMenuRoute::Root),
        "apps" | "app" | "applications" => Some(BuiltInMenuRoute::Apps),
        "windows" | "window" | "open-windows" => Some(BuiltInMenuRoute::Windows),
        "recent" | "recents" | "recent-files" => Some(BuiltInMenuRoute::Recent),
        "settings" => Some(BuiltInMenuRoute::Settings),
        "keybindings" | "keybinds" | "shortcuts" | "learn.keybindings" => {
            Some(BuiltInMenuRoute::Keybindings)
        }
        _ => None,
    }
}

fn resolve_exact_id<'a>(tree: &'a MenuTree, normalized: &str) -> Option<&'a MenuItem> {
    if let Some(entry) = tree.get(normalized)
        && entry.kind != MenuKind::App
    {
        return Some(entry);
    }
    tree.order.iter().find_map(|id| {
        let entry = tree.get(id)?;
        if entry.kind == MenuKind::App {
            return None;
        }
        (normalize_token(&entry.id) == normalized).then_some(entry)
    })
}

fn resolve_explicit_alias<'a>(tree: &'a MenuTree, normalized: &str) -> Option<&'a MenuItem> {
    tree.order.iter().find_map(|id| {
        let entry = tree.get(id)?;
        if entry.kind == MenuKind::App {
            return None;
        }
        entry
            .aliases
            .iter()
            .any(|alias| normalize_token(alias) == normalized)
            .then_some(entry)
    })
}

fn resolve_dotted_path<'a>(tree: &'a MenuTree, normalized: &str) -> Option<&'a MenuItem> {
    if !normalized.contains('.') {
        return None;
    }
    let segments: Vec<&str> = normalized.split('.').filter(|s| !s.is_empty()).collect();
    if segments.is_empty() {
        return None;
    }

    let mut current_parent = "root";
    let mut matched: Option<&MenuItem> = None;

    for segment in segments {
        let child = find_direct_child_matching(tree, current_parent, segment)?;
        current_parent = child.open_target();
        matched = Some(child);
    }

    matched
}

fn find_direct_child_matching<'a>(
    tree: &'a MenuTree,
    parent_id: &str,
    segment: &str,
) -> Option<&'a MenuItem> {
    let expected_id = if parent_id == "root" {
        segment.to_owned()
    } else {
        format!("{parent_id}.{segment}")
    };

    // Pass 1: exact ID or leaf-ID match.
    for id in &tree.order {
        let Some(child) = tree.get(id) else {
            continue;
        };
        if child.parent != parent_id || child.kind == MenuKind::App {
            continue;
        }
        if normalize_token(&child.id) == expected_id
            || normalize_token(leaf_id_for(&child.id)) == segment
        {
            return Some(child);
        }
    }

    // Pass 2: explicit alias match.
    for id in &tree.order {
        let Some(child) = tree.get(id) else {
            continue;
        };
        if child.parent != parent_id || child.kind == MenuKind::App {
            continue;
        }
        if child
            .aliases
            .iter()
            .any(|alias| normalize_token(alias) == segment)
        {
            return Some(child);
        }
    }

    // Pass 3: case-insensitive label match.
    let normalized_segment = normalize_label(segment);
    for id in &tree.order {
        let Some(child) = tree.get(id) else {
            continue;
        };
        if child.parent != parent_id || child.kind == MenuKind::App {
            continue;
        }
        if normalize_label(&child.label) == normalized_segment {
            return Some(child);
        }
    }

    None
}

fn resolve_short_name<'a>(tree: &'a MenuTree, normalized: &str) -> Option<&'a MenuItem> {
    if normalized.contains('.') {
        return None;
    }
    let normalized_label = normalize_label(normalized);
    let mut best: Option<(u8, usize, usize, &'a MenuItem)> = None;
    for (order_idx, id) in tree.order.iter().enumerate() {
        let Some(entry) = tree.get(id) else {
            continue;
        };
        if entry.id == "root" || entry.kind == MenuKind::App {
            continue;
        }
        let match_tier = if normalize_token(leaf_id_for(&entry.id)) == normalized {
            0_u8
        } else if normalize_label(&entry.label) == normalized_label {
            1_u8
        } else {
            continue;
        };
        let container_rank: u8 = if entry.is_container() || !entry.provider.is_empty() {
            0
        } else {
            1
        };
        let rank = (
            match_tier * 2 + container_rank,
            tree.depth_for(&entry.id),
            order_idx,
        );
        if best.is_none_or(|(b_tier, b_depth, b_ord, _)| rank < (b_tier, b_depth, b_ord)) {
            best = Some((rank.0, rank.1, rank.2, entry));
        }
    }
    best.map(|(_, _, _, entry)| entry)
}

fn classify_matched_item(tree: &MenuTree, entry: &MenuItem) -> ResolvedMenuRoute {
    let norm_id = normalize_token(&entry.id);
    if let Some((modal_id, args)) = modal_redirect_for_token(&norm_id) {
        return ResolvedMenuRoute::ModalRedirect { modal_id, args };
    }
    if let Some(builtin) = builtin_route_for_token(&norm_id) {
        return ResolvedMenuRoute::BuiltInRoute(builtin);
    }

    if entry.is_container() || !entry.provider.is_empty() {
        let target = entry.open_target();
        let path = if tree.get(target).is_some() {
            tree.ancestor_path(target)
        } else {
            tree.ancestor_path(&entry.id)
        };
        if path.is_empty() {
            return ResolvedMenuRoute::BuiltInRoute(BuiltInMenuRoute::Root);
        }
        return ResolvedMenuRoute::Submenu(path);
    }

    let parent_path = if entry.parent.is_empty() || entry.parent == "root" {
        Vec::new()
    } else {
        tree.ancestor_path(&entry.parent)
    };
    ResolvedMenuRoute::Action {
        item_id: entry.id.clone(),
        parent_path,
        command: entry.action.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jsonc::{merge_menu_sources, parse_menu_jsonc};

    fn fixture_tree() -> MenuTree {
        let raw = r#"{
            "apps": { "label": "Apps", "aliases": ["app", "applications"], "provider": "apps", "action": "omarchy-shell omarchy.dock apps" },
            "appearance": { "label": "Appearance", "aliases": ["style"] },
            "appearance.theme": { "label": "Theme", "aliases": ["theme", "themes"], "action": "omarchy-shell shell summon omarchy.image-picker '{\"source\":\"themes\"}'" },
            "appearance.background": { "label": "Background", "aliases": ["background", "wallpaper"], "action": "omarchy-shell shell summon omarchy.image-picker '{\"source\":\"backgrounds\"}'" },
            "appearance.windows": { "label": "Windows" },
            "appearance.windows.corners": { "label": "Window Corners" },
            "appearance.windows.corners.rounded": { "label": "Rounded Corners", "action": "omarchy-hyprland-corners rounded" },
            "trigger": { "label": "Trigger" },
            "trigger.toggle": { "label": "Toggle", "aliases": ["toggle", "toggles"] },
            "trigger.capture": { "label": "Capture", "aliases": ["capture", "screenshot"] },
            "trigger.capture.screenshot": { "label": "Screenshot", "action": "omarchy-capture-screenshot" },
            "trigger.capture.screenrecord": { "label": "Screenrecord" },
            "trigger.capture.screenrecord.no-audio": { "label": "With no audio", "action": "omarchy-capture-screenrecording" },
            "trigger.share": { "label": "Share", "aliases": ["share"] },
            "trigger.share.clipboard": { "label": "Clipboard", "action": "omarchy-menu-share clipboard" },
            "trigger.reminder": { "label": "Reminder", "aliases": ["reminder"] },
            "trigger.reminder.set": { "label": "Set one", "aliases": ["reminder-set", "remind"], "action": "omarchy-reminder -i" },
            "trigger.emoji": { "label": "Emoji", "aliases": ["emoji", "emojis"], "action": "omarchy-menu-emoji" },
            "trigger.clipboard-history": { "label": "Clipboard History", "action": "omarchy-shell shell summon omarchy.clipboard" },
            "setup": { "label": "Setup", "aliases": ["settings"] },
            "setup.security": { "label": "Security" },
            "setup.security.sshd": { "label": "SSHD", "action": "omarchy-setup-security-sshd" },
            "learn": { "label": "Learn" },
            "learn.keybindings": { "label": "Keybindings", "action": "omarchy-shell shell summon omarchy.menu '{\"mode\":\"keybindings\"}'" },
            "system": { "label": "System", "aliases": ["power-menu"] },
            "system.about": { "label": "About", "aliases": ["about"], "action": "omarchy-launch-about" },
            "system.lock": { "label": "Lock", "action": "omarchy-system-lock" }
        }"#;
        let entries = parse_menu_jsonc(raw).expect("parse fixture jsonc");
        merge_menu_sources(&entries, &[], None)
    }

    #[test]
    fn parse_omarchy_menu_route_handles_json_payloads_and_plain_strings() {
        assert_eq!(
            parse_omarchy_menu_route(r#"{"menu":"share"}"#),
            Some("share".to_owned())
        );
        assert_eq!(
            parse_omarchy_menu_route(r#"{"route":"apps"}"#),
            Some("apps".to_owned())
        );
        assert_eq!(
            parse_omarchy_menu_route(r#"{"mode":"keybindings"}"#),
            Some("keybindings".to_owned())
        );
        assert_eq!(parse_omarchy_menu_route("apps"), Some("apps".to_owned()));
        assert_eq!(
            parse_omarchy_menu_route("  trigger.capture.screenrecord  "),
            Some("trigger.capture.screenrecord".to_owned())
        );
        assert_eq!(
            parse_omarchy_menu_route(r#""share""#),
            Some("share".to_owned())
        );
        assert_eq!(parse_omarchy_menu_route(""), None);
        assert_eq!(parse_omarchy_menu_route("   "), None);
        assert_eq!(parse_omarchy_menu_route("{}"), None);
        assert_eq!(parse_omarchy_menu_route(r#"{"menu":"  "}"#), None);
        assert_eq!(parse_omarchy_menu_route("{not-valid-json"), None);
    }

    #[test]
    fn resolves_dotted_paths_and_submenu_ancestor_chains() {
        let tree = fixture_tree();

        assert_eq!(
            resolve_omarchy_menu_route(&tree, "trigger.capture"),
            ResolvedMenuRoute::Submenu(vec!["trigger".to_owned(), "trigger.capture".to_owned()])
        );
        assert_eq!(
            resolve_omarchy_menu_route(&tree, "trigger.capture.screenrecord"),
            ResolvedMenuRoute::Submenu(vec![
                "trigger".to_owned(),
                "trigger.capture".to_owned(),
                "trigger.capture.screenrecord".to_owned(),
            ])
        );
        assert_eq!(
            resolve_omarchy_menu_route(&tree, "Trigger.Capture.Screenrecord"),
            ResolvedMenuRoute::Submenu(vec![
                "trigger".to_owned(),
                "trigger.capture".to_owned(),
                "trigger.capture.screenrecord".to_owned(),
            ])
        );
        assert_eq!(
            resolve_omarchy_menu_route(&tree, "style"),
            ResolvedMenuRoute::Submenu(vec!["appearance".to_owned()])
        );
        assert_eq!(
            resolve_omarchy_menu_route(&tree, "style.windows.corners"),
            ResolvedMenuRoute::Submenu(vec![
                "appearance".to_owned(),
                "appearance.windows".to_owned(),
                "appearance.windows.corners".to_owned(),
            ])
        );
        // Symmetric label normalization matches spaced labels in both dotted paths and short names.
        assert_eq!(
            resolve_omarchy_menu_route(&tree, "style.windows.Window Corners"),
            ResolvedMenuRoute::Submenu(vec![
                "appearance".to_owned(),
                "appearance.windows".to_owned(),
                "appearance.windows.corners".to_owned(),
            ])
        );
        assert_eq!(
            resolve_omarchy_menu_route(&tree, "Window Corners"),
            ResolvedMenuRoute::Submenu(vec![
                "appearance".to_owned(),
                "appearance.windows".to_owned(),
                "appearance.windows.corners".to_owned(),
            ])
        );
        assert_eq!(
            resolve_omarchy_menu_route(&tree, "system"),
            ResolvedMenuRoute::Submenu(vec!["system".to_owned()])
        );
        assert_eq!(
            resolve_omarchy_menu_route(&tree, "setup"),
            ResolvedMenuRoute::Submenu(vec!["setup".to_owned()])
        );
    }

    #[test]
    fn resolves_short_aliases_leaf_ids_and_builtin_routes() {
        let tree = fixture_tree();

        assert_eq!(
            resolve_omarchy_menu_route(&tree, "share"),
            ResolvedMenuRoute::Submenu(vec!["trigger".to_owned(), "trigger.share".to_owned()])
        );
        assert_eq!(
            resolve_omarchy_menu_route(&tree, r#"{"menu":"share"}"#),
            ResolvedMenuRoute::Submenu(vec!["trigger".to_owned(), "trigger.share".to_owned()])
        );
        assert_eq!(
            resolve_omarchy_menu_route(&tree, "capture"),
            ResolvedMenuRoute::Submenu(vec!["trigger".to_owned(), "trigger.capture".to_owned()])
        );
        // Leaf-ID fallback when no explicit alias is declared on `setup.security`.
        assert_eq!(
            resolve_omarchy_menu_route(&tree, "security"),
            ResolvedMenuRoute::Submenu(vec!["setup".to_owned(), "setup.security".to_owned()])
        );
        assert_eq!(
            resolve_omarchy_menu_route(&tree, "apps"),
            ResolvedMenuRoute::BuiltInRoute(BuiltInMenuRoute::Apps)
        );
        assert_eq!(
            resolve_omarchy_menu_route(&tree, r#"{"route":"apps"}"#),
            ResolvedMenuRoute::BuiltInRoute(BuiltInMenuRoute::Apps)
        );
        assert_eq!(
            resolve_omarchy_menu_route(&tree, "root"),
            ResolvedMenuRoute::BuiltInRoute(BuiltInMenuRoute::Root)
        );
        assert_eq!(
            resolve_omarchy_menu_route(&tree, "windows"),
            ResolvedMenuRoute::BuiltInRoute(BuiltInMenuRoute::Windows)
        );
        assert_eq!(
            resolve_omarchy_menu_route(&tree, "recent"),
            ResolvedMenuRoute::BuiltInRoute(BuiltInMenuRoute::Recent)
        );
        assert_eq!(
            resolve_omarchy_menu_route(&tree, "settings"),
            ResolvedMenuRoute::BuiltInRoute(BuiltInMenuRoute::Settings)
        );
        assert_eq!(
            resolve_omarchy_menu_route(&tree, r#"{"mode":"keybindings"}"#),
            ResolvedMenuRoute::BuiltInRoute(BuiltInMenuRoute::Keybindings)
        );
    }

    #[test]
    fn resolves_modal_redirects_and_leaf_actions() {
        let tree = fixture_tree();

        assert_eq!(
            resolve_omarchy_menu_route(&tree, "reminder-set"),
            ResolvedMenuRoute::ModalRedirect {
                modal_id: "runeshell.reminders",
                args: json!({}),
            }
        );
        assert_eq!(
            resolve_omarchy_menu_route(&tree, "trigger.reminder.set"),
            ResolvedMenuRoute::ModalRedirect {
                modal_id: "runeshell.reminders",
                args: json!({}),
            }
        );
        assert_eq!(
            resolve_omarchy_menu_route(&tree, "style.theme"),
            ResolvedMenuRoute::ModalRedirect {
                modal_id: "omarchy.theme-picker",
                args: json!({}),
            }
        );
        assert_eq!(
            resolve_omarchy_menu_route(&tree, "theme"),
            ResolvedMenuRoute::ModalRedirect {
                modal_id: "omarchy.theme-picker",
                args: json!({}),
            }
        );
        assert_eq!(
            resolve_omarchy_menu_route(&tree, "background"),
            ResolvedMenuRoute::ModalRedirect {
                modal_id: "omarchy.background-picker",
                args: json!({}),
            }
        );
        assert_eq!(
            resolve_omarchy_menu_route(&tree, "clipboard"),
            ResolvedMenuRoute::ModalRedirect {
                modal_id: "runeshell.clipboard",
                args: json!({}),
            }
        );
        assert_eq!(
            resolve_omarchy_menu_route(&tree, "emojis"),
            ResolvedMenuRoute::ModalRedirect {
                modal_id: "runeshell.emojis",
                args: json!({}),
            }
        );

        assert_eq!(
            resolve_omarchy_menu_route(&tree, "about"),
            ResolvedMenuRoute::Action {
                item_id: "system.about".to_owned(),
                parent_path: vec!["system".to_owned()],
                command: "omarchy-launch-about".to_owned(),
            }
        );
        assert_eq!(
            resolve_omarchy_menu_route(&tree, "trigger.capture.screenrecord.with-no-audio"),
            ResolvedMenuRoute::Action {
                item_id: "trigger.capture.screenrecord.no-audio".to_owned(),
                parent_path: vec![
                    "trigger".to_owned(),
                    "trigger.capture".to_owned(),
                    "trigger.capture.screenrecord".to_owned(),
                ],
                command: "omarchy-capture-screenrecording".to_owned(),
            }
        );
    }

    #[test]
    fn unknown_and_malformed_routes_fall_back_safely_to_root() {
        let tree = fixture_tree();

        for raw in [
            "nonexistent",
            "trigger.does.not.exist",
            "{broken-json",
            "{}",
            "",
            "   ",
        ] {
            assert_eq!(
                resolve_omarchy_menu_route(&tree, raw),
                ResolvedMenuRoute::BuiltInRoute(BuiltInMenuRoute::Root),
                "expected safe root fallback for `{raw}`"
            );
        }
    }

    #[test]
    fn canonical_route_key_unifies_aliases_and_json_payloads() {
        let tree = fixture_tree();
        let a = resolve_omarchy_menu_route(&tree, "share").canonical_route_key();
        let b = resolve_omarchy_menu_route(&tree, r#"{"menu":"share"}"#).canonical_route_key();
        let c = resolve_omarchy_menu_route(&tree, "trigger.share").canonical_route_key();
        assert_eq!(a, b);
        assert_eq!(b, c);
        assert_eq!(a, "submenu:trigger.share");
    }
}
