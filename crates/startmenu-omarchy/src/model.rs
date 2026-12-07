use std::collections::HashMap;

/// Category of an item inside the Omarchy menu tree.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum MenuKind {
    #[default]
    Menu,
    Action,
    Link,
    App,
}

/// Optional runtime classification badge displayed on application rows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AppBadge {
    #[default]
    None,
    Tui,
    WebApp,
}

impl AppBadge {
    /// Human-readable right-aligned badge label (`TUI` or `web app`).
    #[must_use]
    pub const fn label(self) -> Option<&'static str> {
        match self {
            Self::None => None,
            Self::Tui => Some("TUI"),
            Self::WebApp => Some("web app"),
        }
    }
}

/// Normalized Omarchy menu entry parsed from `omarchy-menu.jsonc` or a dynamic provider.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MenuItem {
    pub id: String,
    pub parent: String,
    pub kind: MenuKind,
    pub badge: AppBadge,
    pub icon: String,
    pub icon_font: String,
    pub app_icon: String,
    pub app_id: String,
    pub label: String,
    pub title: String,
    pub target: String,
    pub description: String,
    pub action: String,
    pub provider: String,
    pub provider_menu: Option<String>,
    pub aliases: Vec<String>,
    pub search_terms: Vec<String>,
    pub when: String,
    pub checked: String,
    pub disabled: String,
    pub order: usize,
}

impl MenuItem {
    /// Returns the submenu target id when opening this row as a container.
    #[must_use]
    pub fn open_target(&self) -> &str {
        if self.kind == MenuKind::Link && !self.target.is_empty() {
            &self.target
        } else {
            &self.id
        }
    }

    /// Returns true if selecting this item drills into a submenu.
    #[must_use]
    pub fn is_container(&self) -> bool {
        matches!(self.kind, MenuKind::Menu | MenuKind::Link)
    }

    /// Header title when this item is the active submenu.
    #[must_use]
    pub fn header_title(&self) -> &str {
        if self.title.is_empty() {
            &self.label
        } else {
            &self.title
        }
    }
}

/// Evaluated results of Omarchy's `when:`, `checked:`, and `disabled:` shell guards.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GuardResults {
    pub when: HashMap<String, bool>,
    pub checked: HashMap<String, bool>,
    pub disabled: HashMap<String, bool>,
}

/// Logical section a rendered row belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RowSection {
    Pinned,
    Main,
    Drilldown,
}

/// View-ready row produced from the menu tree, guard state, pin store, and query.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisplayRow {
    pub item_id: String,
    pub kind: MenuKind,
    pub badge: AppBadge,
    pub icon: String,
    pub icon_font: String,
    pub app_icon: String,
    pub app_id: String,
    pub label: String,
    pub target: String,
    pub detail: String,
    pub path: String,
    pub child_count: usize,
    pub action: String,
    pub provider: String,
    pub disabled: bool,
    pub checked: bool,
    pub pinned: bool,
    pub score: i64,
    pub section: RowSection,
}

/// Ordered Omarchy menu tree preserving the exact declaration order of merged sources.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MenuTree {
    pub items: HashMap<String, MenuItem>,
    pub order: Vec<String>,
}

impl MenuTree {
    /// Looks up an item by id.
    #[must_use]
    pub fn get(&self, id: &str) -> Option<&MenuItem> {
        self.items.get(id)
    }

    /// Resolves a route name (exact id or non-app alias) matching Omarchy's `resolveRoute`.
    #[must_use]
    pub fn resolve_route(&self, input: &str) -> String {
        let raw = input.trim().to_ascii_lowercase().replace('_', "-");
        if raw.is_empty() || raw == "go" || raw == "menu" {
            return "root".to_owned();
        }
        if self.items.contains_key(&raw) {
            return raw;
        }
        for id in &self.order {
            let Some(entry) = self.items.get(id) else {
                continue;
            };
            if entry.kind == MenuKind::App {
                continue;
            }
            for alias in &entry.aliases {
                if alias.to_ascii_lowercase().replace('_', "-") == raw {
                    return entry.id.clone();
                }
            }
        }
        raw
    }

    /// Returns the ancestor chain from the top-level submenu below `root` down to `id` (inclusive).
    /// Returns an empty vector for `"root"` or unknown ids.
    #[must_use]
    pub fn ancestor_path(&self, id: &str) -> Vec<String> {
        if id.is_empty() || id == "root" || !self.items.contains_key(id) {
            return Vec::new();
        }
        let mut chain = Vec::new();
        let mut current = self.get(id);
        let mut guard = 0;
        while let Some(entry) = current {
            if entry.id == "root" || guard >= 32 || chain.iter().any(|seen| seen == &entry.id) {
                break;
            }
            chain.push(entry.id.clone());
            if entry.parent.is_empty() || entry.parent == "root" {
                break;
            }
            current = self.get(&entry.parent);
            guard += 1;
        }
        chain.reverse();
        chain
    }

    /// Resolves an Omarchy menu route string or JSON payload into a typed [`crate::ResolvedMenuRoute`].
    #[must_use]
    pub fn resolve_omarchy_route(&self, route: &str) -> crate::ResolvedMenuRoute {
        crate::routes::resolve_omarchy_menu_route(self, route)
    }

    /// Returns nesting depth below `root`.
    #[must_use]
    pub fn depth_for(&self, id: &str) -> usize {
        let mut depth = 0;
        let mut current = self.get(id);
        let mut guard = 0;
        while let Some(entry) = current {
            if entry.parent.is_empty() || entry.parent == "root" || guard >= 32 {
                break;
            }
            depth += 1;
            current = self.get(&entry.parent);
            guard += 1;
        }
        depth
    }

    /// Returns the `A › B › C` breadcrumb path for an item.
    #[must_use]
    pub fn path_for(&self, id: &str) -> String {
        let mut labels = Vec::new();
        let mut current = self.get(id);
        let mut guard = 0;
        while let Some(entry) = current {
            if entry.id == "root" || guard >= 32 {
                break;
            }
            labels.push(entry.label.as_str());
            current = self.get(&entry.parent);
            guard += 1;
        }
        labels.reverse();
        labels.join(" › ")
    }

    /// Returns the parent's breadcrumb path, or empty for top-level items.
    #[must_use]
    pub fn parent_path_for(&self, id: &str) -> String {
        let Some(entry) = self.get(id) else {
            return String::new();
        };
        if entry.parent.is_empty() || entry.parent == "root" {
            return String::new();
        }
        self.path_for(&entry.parent)
    }

    /// Returns true if `id` is a strict descendant of `ancestor_id`.
    #[must_use]
    pub fn is_descendant_of(&self, id: &str, ancestor_id: &str) -> bool {
        if ancestor_id == "root" {
            return id != "root";
        }
        let mut current = self.get(id);
        let mut guard = 0;
        while let Some(entry) = current {
            if entry.parent.is_empty() || guard >= 32 {
                break;
            }
            if entry.parent == ancestor_id {
                return true;
            }
            current = self.get(&entry.parent);
            guard += 1;
        }
        false
    }

    /// Counts direct children of `parent_id`.
    #[must_use]
    pub fn child_count(&self, parent_id: &str) -> usize {
        self.order
            .iter()
            .filter_map(|id| self.items.get(id))
            .filter(|entry| entry.parent == parent_id)
            .count()
    }

    /// Checks whether an item is visible under `guards`, hiding static submenus with no visible children.
    #[must_use]
    pub fn is_visible(&self, guards: &GuardResults, entry: &MenuItem) -> bool {
        self.is_visible_inner(guards, entry, 0)
    }

    fn is_visible_inner(&self, guards: &GuardResults, entry: &MenuItem, depth: usize) -> bool {
        if !entry.when.is_empty() && guards.when.get(&entry.id) == Some(&false) {
            return false;
        }
        if !entry.is_container() {
            return true;
        }
        if !entry.provider.is_empty() {
            return true;
        }
        if depth >= 32 {
            return false;
        }
        let target = entry.open_target();
        self.order.iter().any(|id| {
            self.items.get(id).is_some_and(|child| {
                child.parent == target && self.is_visible_inner(guards, child, depth + 1)
            })
        })
    }

    /// Returns true when an item's `disabled:` guard evaluated truthy.
    #[must_use]
    pub fn is_disabled(guards: &GuardResults, entry: &MenuItem) -> bool {
        !entry.disabled.is_empty() && guards.disabled.get(&entry.id) == Some(&true)
    }

    /// Returns true when an item's `checked:` or `disabled:` guard marks it with `✓`.
    #[must_use]
    pub fn is_marked(guards: &GuardResults, entry: &MenuItem) -> bool {
        (!entry.checked.is_empty() && guards.checked.get(&entry.id) == Some(&true))
            || Self::is_disabled(guards, entry)
    }

    /// Builds the display label with Omarchy's `✓` suffix when checked or already installed.
    #[must_use]
    pub fn label_for(guards: &GuardResults, entry: &MenuItem) -> String {
        if Self::is_marked(guards, entry) {
            format!("{} ✓", entry.label)
        } else {
            entry.label.clone()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ancestor_path_terminates_cleanly_on_self_loop_and_two_node_cycle() {
        let mut tree = MenuTree::default();
        tree.items.insert(
            "self-loop".to_owned(),
            MenuItem {
                id: "self-loop".to_owned(),
                parent: "self-loop".to_owned(),
                kind: MenuKind::Menu,
                label: "Self Loop".to_owned(),
                ..MenuItem::default()
            },
        );
        tree.items.insert(
            "cycle-a".to_owned(),
            MenuItem {
                id: "cycle-a".to_owned(),
                parent: "cycle-b".to_owned(),
                kind: MenuKind::Menu,
                label: "Cycle A".to_owned(),
                ..MenuItem::default()
            },
        );
        tree.items.insert(
            "cycle-b".to_owned(),
            MenuItem {
                id: "cycle-b".to_owned(),
                parent: "cycle-a".to_owned(),
                kind: MenuKind::Menu,
                label: "Cycle B".to_owned(),
                ..MenuItem::default()
            },
        );
        tree.order = vec![
            "self-loop".to_owned(),
            "cycle-a".to_owned(),
            "cycle-b".to_owned(),
        ];

        assert_eq!(tree.ancestor_path("self-loop"), vec!["self-loop"]);
        assert_eq!(tree.ancestor_path("cycle-a"), vec!["cycle-b", "cycle-a"]);
        assert_eq!(tree.ancestor_path("cycle-b"), vec!["cycle-a", "cycle-b"]);
    }
}
