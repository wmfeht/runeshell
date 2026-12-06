use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::OmarchyError;
use crate::model::{MenuKind, MenuTree};
use crate::providers::slugify;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct PinsFile {
    #[serde(default)]
    version: u32,
    /// Legacy v1 flat list of pinned item ids (migrated automatically into `entries`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pinned: Vec<String>,
    /// Structured v2 list of top-level pinned items and collapsible folders.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    entries: Vec<PinEntry>,
}

/// Child application or action filed inside a [`PinEntry::Folder`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinnedChild {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// Top-level entry inside the start menu's PINNED column.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PinEntry {
    Item {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    Folder {
        id: String,
        name: String,
        #[serde(default)]
        expanded: bool,
        #[serde(default)]
        items: Vec<PinnedChild>,
    },
}

/// Address of a specific row inside [`PinStore`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PinTarget {
    TopLevel(usize),
    FolderChild { folder_idx: usize, child_idx: usize },
}

/// Persistent ordered store of pinned Omarchy items and collapsible pin folders.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PinStore {
    entries: Vec<PinEntry>,
    loaded_from_disk: bool,
}

impl PinStore {
    /// Creates a store from a flat list of item ids, preserving order and deduplicating.
    #[must_use]
    pub fn from_ids(ids: impl IntoIterator<Item = String>) -> Self {
        let mut store = Self::default();
        for id in ids {
            store.pin(&id);
        }
        store
    }

    /// Creates a store directly from structured entries, deduplicating item ids.
    #[must_use]
    pub fn from_entries(entries: Vec<PinEntry>) -> Self {
        let mut seen_items = HashSet::new();
        let mut seen_folders = HashSet::new();
        let mut cleaned = Vec::with_capacity(entries.len());

        for entry in entries {
            match entry {
                PinEntry::Item { id, label } => {
                    let trimmed = id.trim();
                    if trimmed.is_empty() || trimmed == "root" {
                        continue;
                    }
                    if seen_items.insert(trimmed.to_owned()) {
                        cleaned.push(PinEntry::Item {
                            id: trimmed.to_owned(),
                            label: normalize_optional_label(label),
                        });
                    }
                }
                PinEntry::Folder {
                    id,
                    name,
                    expanded,
                    items,
                } => {
                    let name = name.trim().to_owned();
                    let name = if name.is_empty() {
                        "Folder".to_owned()
                    } else {
                        name
                    };
                    let mut folder_id = if id.trim().is_empty() {
                        format!("folder.{}", slugify(&name))
                    } else {
                        id.trim().to_owned()
                    };
                    while !seen_folders.insert(folder_id.clone()) {
                        folder_id.push('-');
                    }
                    let mut deduped_children = Vec::with_capacity(items.len());
                    for child in items {
                        let trimmed = child.id.trim();
                        if trimmed.is_empty() || trimmed == "root" {
                            continue;
                        }
                        if seen_items.insert(trimmed.to_owned()) {
                            deduped_children.push(PinnedChild {
                                id: trimmed.to_owned(),
                                label: normalize_optional_label(child.label),
                            });
                        }
                    }
                    cleaned.push(PinEntry::Folder {
                        id: folder_id,
                        name,
                        expanded,
                        items: deduped_children,
                    });
                }
            }
        }

        Self {
            entries: cleaned,
            loaded_from_disk: false,
        }
    }

    /// Loads pinned entries from `path`, supporting both v1 (`pinned = [...]`) and v2 (`entries`).
    /// Returns an empty store with `was_loaded_from_disk() == false` when the file does not exist.
    ///
    /// # Errors
    /// Returns [`OmarchyError::ReadFile`] or [`OmarchyError::InvalidPinsToml`] on unreadable or corrupt files.
    pub fn load(path: &Path) -> Result<Self, OmarchyError> {
        let raw = match fs::read_to_string(path) {
            Ok(raw) => raw,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(source) => {
                return Err(OmarchyError::ReadFile {
                    path: path.to_path_buf(),
                    source,
                });
            }
        };
        let parsed: PinsFile =
            toml::from_str(&raw).map_err(|source| OmarchyError::InvalidPinsToml {
                path: path.to_path_buf(),
                source,
            })?;
        let mut store = if !parsed.entries.is_empty() {
            Self::from_entries(parsed.entries)
        } else {
            Self::from_ids(parsed.pinned)
        };
        store.loaded_from_disk = true;
        Ok(store)
    }

    /// Saves pinned entries atomically to `path` in v2 TOML format.
    ///
    /// # Errors
    /// Returns [`OmarchyError::WriteFile`] or [`OmarchyError::SerializePinsToml`] if saving fails.
    pub fn save(&self, path: &Path) -> Result<(), OmarchyError> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|source| OmarchyError::WriteFile {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        let body = toml::to_string_pretty(&PinsFile {
            version: 2,
            pinned: Vec::new(),
            entries: self.entries.clone(),
        })?;
        let tmp_path = temp_sibling(path);
        fs::write(&tmp_path, body).map_err(|source| OmarchyError::WriteFile {
            path: tmp_path.clone(),
            source,
        })?;
        fs::rename(&tmp_path, path).map_err(|source| {
            let _ = fs::remove_file(&tmp_path);
            OmarchyError::WriteFile {
                path: path.to_path_buf(),
                source,
            }
        })?;
        Ok(())
    }

    /// True if this store was loaded from an existing `pins.toml` on disk.
    #[must_use]
    pub const fn was_loaded_from_disk(&self) -> bool {
        self.loaded_from_disk
    }

    /// Structured top-level pinned items and collapsible folders.
    #[must_use]
    pub fn entries(&self) -> &[PinEntry] {
        &self.entries
    }

    /// Flattened ordered list of all pinned item ids (including items inside folders).
    #[must_use]
    pub fn ids(&self) -> Vec<String> {
        let mut out = Vec::new();
        for entry in &self.entries {
            match entry {
                PinEntry::Item { id, .. } => out.push(id.clone()),
                PinEntry::Folder { items, .. } => {
                    for child in items {
                        out.push(child.id.clone());
                    }
                }
            }
        }
        out
    }

    /// Returns true if `id` is currently pinned (at top level or inside any folder).
    #[must_use]
    pub fn is_pinned(&self, id: &str) -> bool {
        self.find_item(id).is_some()
    }

    /// Finds the [`PinTarget`] of an item id anywhere in the store.
    #[must_use]
    pub fn find_item(&self, id: &str) -> Option<PinTarget> {
        for (idx, entry) in self.entries.iter().enumerate() {
            match entry {
                PinEntry::Item { id: existing, .. } if existing == id => {
                    return Some(PinTarget::TopLevel(idx));
                }
                PinEntry::Folder { items, .. } => {
                    if let Some(child_idx) = items.iter().position(|c| c.id == id) {
                        return Some(PinTarget::FolderChild {
                            folder_idx: idx,
                            child_idx,
                        });
                    }
                }
                PinEntry::Item { .. } => {}
            }
        }
        None
    }

    /// Finds the top-level index of a folder by its `folder_id`.
    #[must_use]
    pub fn find_folder(&self, folder_id: &str) -> Option<usize> {
        self.entries
            .iter()
            .position(|entry| matches!(entry, PinEntry::Folder { id, .. } if id == folder_id))
    }

    /// Pins `id` at the end of the top-level pinned list. Returns `true` if the store changed.
    pub fn pin(&mut self, id: &str) -> bool {
        let trimmed = id.trim();
        if trimmed.is_empty() || trimmed == "root" || self.is_pinned(trimmed) {
            return false;
        }
        self.entries.push(PinEntry::Item {
            id: trimmed.to_owned(),
            label: None,
        });
        true
    }

    /// Unpins `id` from top-level or any folder. Returns `true` if it was present.
    pub fn unpin(&mut self, id: &str) -> bool {
        let Some(target) = self.find_item(id) else {
            return false;
        };
        self.remove_target(target)
    }

    /// Toggles pin state for `id`. Returns `true` when `id` is now pinned, `false` when unpinned.
    pub fn toggle(&mut self, id: &str) -> bool {
        if self.is_pinned(id) {
            self.unpin(id);
            false
        } else {
            self.pin(id)
        }
    }

    /// Toggles the expanded/collapsed state of a folder by `folder_id`.
    pub fn toggle_folder(&mut self, folder_id: &str) -> bool {
        let Some(idx) = self.find_folder(folder_id) else {
            return false;
        };
        if let PinEntry::Folder { expanded, .. } = &mut self.entries[idx] {
            *expanded = !*expanded;
            return true;
        }
        false
    }

    /// Creates a new expanded folder and returns its stable `folder_id`.
    pub fn create_folder(&mut self, name: &str) -> String {
        let trimmed = name.trim();
        let display_name = if trimmed.is_empty() {
            "New folder".to_owned()
        } else {
            trimmed.to_owned()
        };
        let base_id = format!("folder.{}", slugify(&display_name));
        let mut id = base_id.clone();
        let mut suffix = 2usize;
        while self.find_folder(&id).is_some() {
            id = format!("{base_id}-{suffix}");
            suffix += 1;
        }
        self.entries.push(PinEntry::Folder {
            id: id.clone(),
            name: display_name,
            expanded: true,
            items: Vec::new(),
        });
        id
    }

    /// Renames a folder or assigns a custom display alias to a pinned item (F2 rename).
    pub fn rename_target(&mut self, target: PinTarget, new_name: &str) -> bool {
        let trimmed = new_name.trim();
        match target {
            PinTarget::TopLevel(idx) => match self.entries.get_mut(idx) {
                Some(PinEntry::Folder { name, .. }) => {
                    if trimmed.is_empty() || name == trimmed {
                        return false;
                    }
                    *name = trimmed.to_owned();
                    true
                }
                Some(PinEntry::Item { label, .. }) => {
                    let next = (!trimmed.is_empty()).then(|| trimmed.to_owned());
                    if *label == next {
                        return false;
                    }
                    *label = next;
                    true
                }
                None => false,
            },
            PinTarget::FolderChild {
                folder_idx,
                child_idx,
            } => {
                let Some(PinEntry::Folder { items, .. }) = self.entries.get_mut(folder_idx) else {
                    return false;
                };
                let Some(child) = items.get_mut(child_idx) else {
                    return false;
                };
                let next = (!trimmed.is_empty()).then(|| trimmed.to_owned());
                if child.label == next {
                    return false;
                }
                child.label = next;
                true
            }
        }
    }

    /// Removes the item at `target` (or unwraps a folder's children back to top-level when deleting a folder).
    pub fn remove_target(&mut self, target: PinTarget) -> bool {
        match target {
            PinTarget::TopLevel(idx) => {
                if idx >= self.entries.len() {
                    return false;
                }
                match self.entries.remove(idx) {
                    PinEntry::Item { .. } => true,
                    PinEntry::Folder { items, .. } => {
                        for (offset, child) in items.into_iter().enumerate() {
                            self.entries.insert(
                                idx + offset,
                                PinEntry::Item {
                                    id: child.id,
                                    label: child.label,
                                },
                            );
                        }
                        true
                    }
                }
            }
            PinTarget::FolderChild {
                folder_idx,
                child_idx,
            } => {
                let Some(PinEntry::Folder { items, .. }) = self.entries.get_mut(folder_idx) else {
                    return false;
                };
                if child_idx >= items.len() {
                    return false;
                }
                items.remove(child_idx);
                true
            }
        }
    }

    /// Moves a pinned item by id one slot earlier (top-level or within its folder).
    pub fn move_up(&mut self, id: &str) -> bool {
        let Some(target) = self.find_item(id) else {
            return false;
        };
        self.move_target_up(target).is_some()
    }

    /// Moves a pinned item by id one slot later (top-level or within its folder).
    pub fn move_down(&mut self, id: &str) -> bool {
        let Some(target) = self.find_item(id) else {
            return false;
        };
        self.move_target_down(target).is_some()
    }

    /// Moves `target` one slot earlier (`Shift+K`). Returns its new [`PinTarget`] if moved.
    pub fn move_target_up(&mut self, target: PinTarget) -> Option<PinTarget> {
        match target {
            PinTarget::TopLevel(idx) => {
                if idx == 0 || idx >= self.entries.len() {
                    return None;
                }
                self.entries.swap(idx - 1, idx);
                Some(PinTarget::TopLevel(idx - 1))
            }
            PinTarget::FolderChild {
                folder_idx,
                child_idx,
            } => {
                let Some(PinEntry::Folder { items, .. }) = self.entries.get_mut(folder_idx) else {
                    return None;
                };
                if child_idx >= items.len() {
                    return None;
                }
                if child_idx > 0 {
                    items.swap(child_idx - 1, child_idx);
                    Some(PinTarget::FolderChild {
                        folder_idx,
                        child_idx: child_idx - 1,
                    })
                } else {
                    // Lift the first child out just above its parent folder.
                    let child = items.remove(0);
                    self.entries.insert(
                        folder_idx,
                        PinEntry::Item {
                            id: child.id,
                            label: child.label,
                        },
                    );
                    Some(PinTarget::TopLevel(folder_idx))
                }
            }
        }
    }

    /// Moves `target` one slot later (`Shift+J`). Returns its new [`PinTarget`] if moved.
    pub fn move_target_down(&mut self, target: PinTarget) -> Option<PinTarget> {
        match target {
            PinTarget::TopLevel(idx) => {
                if idx + 1 >= self.entries.len() {
                    return None;
                }
                self.entries.swap(idx, idx + 1);
                Some(PinTarget::TopLevel(idx + 1))
            }
            PinTarget::FolderChild {
                folder_idx,
                child_idx,
            } => {
                let Some(PinEntry::Folder { items, .. }) = self.entries.get_mut(folder_idx) else {
                    return None;
                };
                if child_idx >= items.len() {
                    return None;
                }
                if child_idx + 1 < items.len() {
                    items.swap(child_idx, child_idx + 1);
                    Some(PinTarget::FolderChild {
                        folder_idx,
                        child_idx: child_idx + 1,
                    })
                } else {
                    // Drop the last child out right below its parent folder.
                    let child = items.remove(child_idx);
                    let insert_idx = folder_idx + 1;
                    self.entries.insert(
                        insert_idx,
                        PinEntry::Item {
                            id: child.id,
                            label: child.label,
                        },
                    );
                    Some(PinTarget::TopLevel(insert_idx))
                }
            }
        }
    }

    /// Files a dragged/selected app (`source`) into the folder `folder_id` (opening the folder).
    /// Folders cannot be nested inside folders.
    pub fn file_into_folder(&mut self, source: PinTarget, folder_id: &str) -> bool {
        let Some(mut dest_folder_idx) = self.find_folder(folder_id) else {
            return false;
        };
        let child = match source {
            PinTarget::TopLevel(idx) => {
                if idx >= self.entries.len() || idx == dest_folder_idx {
                    return false;
                }
                if matches!(self.entries[idx], PinEntry::Folder { .. }) {
                    return false;
                }
                let PinEntry::Item { id, label } = self.entries.remove(idx) else {
                    return false;
                };
                if idx < dest_folder_idx {
                    dest_folder_idx -= 1;
                }
                PinnedChild { id, label }
            }
            PinTarget::FolderChild {
                folder_idx,
                child_idx,
            } => {
                if folder_idx == dest_folder_idx {
                    return false;
                }
                let Some(PinEntry::Folder { items, .. }) = self.entries.get_mut(folder_idx) else {
                    return false;
                };
                if child_idx >= items.len() {
                    return false;
                }
                items.remove(child_idx)
            }
        };

        let Some(PinEntry::Folder {
            expanded, items, ..
        }) = self.entries.get_mut(dest_folder_idx)
        else {
            return false;
        };
        items.push(child);
        *expanded = true;
        true
    }

    /// Moves `source` to sit at `dest` (reordering top-level entries, moving inside a folder,
    /// or pulling a child out of a folder to top-level).
    pub fn move_target_to(&mut self, source: PinTarget, dest: PinTarget) -> bool {
        if source == dest {
            return false;
        }
        match (source, dest) {
            (PinTarget::TopLevel(from), PinTarget::TopLevel(to)) => {
                if from >= self.entries.len() || to >= self.entries.len() || from == to {
                    return false;
                }
                let entry = self.entries.remove(from);
                let insert_at = to.min(self.entries.len());
                self.entries.insert(insert_at, entry);
                true
            }
            (
                PinTarget::FolderChild {
                    folder_idx: f1,
                    child_idx: c1,
                },
                PinTarget::FolderChild {
                    folder_idx: f2,
                    child_idx: c2,
                },
            ) => {
                if f1 == f2 {
                    let Some(PinEntry::Folder { items, .. }) = self.entries.get_mut(f1) else {
                        return false;
                    };
                    if c1 >= items.len() || c2 >= items.len() || c1 == c2 {
                        return false;
                    }
                    let child = items.remove(c1);
                    let insert_at = c2.min(items.len());
                    items.insert(insert_at, child);
                    true
                } else {
                    let child = {
                        let Some(PinEntry::Folder { items, .. }) = self.entries.get_mut(f1) else {
                            return false;
                        };
                        if c1 >= items.len() {
                            return false;
                        }
                        items.remove(c1)
                    };
                    let Some(PinEntry::Folder { items, .. }) = self.entries.get_mut(f2) else {
                        return false;
                    };
                    let insert_at = c2.min(items.len());
                    items.insert(insert_at, child);
                    true
                }
            }
            (
                PinTarget::FolderChild {
                    folder_idx,
                    child_idx,
                },
                PinTarget::TopLevel(to),
            ) => {
                let child = {
                    let Some(PinEntry::Folder { items, .. }) = self.entries.get_mut(folder_idx)
                    else {
                        return false;
                    };
                    if child_idx >= items.len() {
                        return false;
                    }
                    items.remove(child_idx)
                };
                let insert_at = to.min(self.entries.len());
                self.entries.insert(
                    insert_at,
                    PinEntry::Item {
                        id: child.id,
                        label: child.label,
                    },
                );
                true
            }
            (
                PinTarget::TopLevel(from),
                PinTarget::FolderChild {
                    folder_idx,
                    child_idx,
                },
            ) => {
                if from >= self.entries.len() || from == folder_idx {
                    return false;
                }
                if matches!(self.entries[from], PinEntry::Folder { .. }) {
                    return false;
                }
                let PinEntry::Item { id, label } = self.entries.remove(from) else {
                    return false;
                };
                let adj_folder = if from < folder_idx {
                    folder_idx - 1
                } else {
                    folder_idx
                };
                let Some(PinEntry::Folder { items, .. }) = self.entries.get_mut(adj_folder) else {
                    return false;
                };
                let insert_at = child_idx.min(items.len());
                items.insert(insert_at, PinnedChild { id, label });
                true
            }
        }
    }

    /// Seeds sensible starter pins + folders from installed desktop apps when no `pins.toml`
    /// exists yet on disk so the PINNED column is immediately populated and useful.
    pub fn seed_defaults_from_tree(&mut self, tree: &MenuTree) -> bool {
        if self.loaded_from_disk || !self.entries.is_empty() {
            return false;
        }
        let apps: Vec<(&str, String)> = tree
            .order
            .iter()
            .filter_map(|id| tree.get(id))
            .filter(|item| item.kind == MenuKind::App)
            .map(|item| {
                (
                    item.id.as_str(),
                    format!("{} {} {}", item.id, item.app_id, item.label).to_ascii_lowercase(),
                )
            })
            .collect();

        if apps.is_empty() {
            return false;
        }

        let mut used = HashSet::new();
        let mut pick_first = |patterns: &[&str]| -> Option<String> {
            for pat in patterns {
                if let Some((id, _)) = apps
                    .iter()
                    .find(|(id, hay)| !used.contains(*id) && hay.contains(pat))
                {
                    used.insert((*id).to_owned());
                    return Some((*id).to_owned());
                }
            }
            None
        };

        // Top 4 quick-launch slots (Alt 1 .. Alt 4): Terminal, Strata, Browser, Code Editor.
        let top_groups: &[&[&str]] = &[
            &["ghostty", "alacritty", "kitty", "foot", "terminal"],
            &["strata"],
            &["firefox", "chromium", "brave", "omarchy-browser", "zen"],
            &["neovim", "nvim", "zed", "cursor", "opencode", "code"],
        ];
        for patterns in top_groups {
            if let Some(id) = pick_first(patterns) {
                self.entries.push(PinEntry::Item { id, label: None });
            }
        }

        // Grouped starter folders (Infra, Comms, Media) when matching apps are installed.
        let folder_specs: &[(&str, bool, &[&str])] = &[
            (
                "Infra",
                true,
                &[
                    "k9s",
                    "docker",
                    "btop",
                    "htop",
                    "grafana",
                    "pagerduty",
                    "disktree",
                    "wireshark",
                ],
            ),
            (
                "Comms",
                false,
                &[
                    "discord",
                    "slack",
                    "whatsapp",
                    "signal",
                    "messages",
                    "hey",
                    "zoom",
                    "basecamp",
                    "x.desktop",
                ],
            ),
            (
                "Media",
                false,
                &[
                    "youtube", "spotify", "cider", "cliamp", "mpv", "imv", "obs", "photos", "pinta",
                ],
            ),
        ];

        for &(folder_name, expanded, patterns) in folder_specs {
            let mut folder_items = Vec::new();
            for pat in patterns {
                if let Some(id) = pick_first(&[pat]) {
                    folder_items.push(PinnedChild { id, label: None });
                }
            }
            if !folder_items.is_empty() {
                self.entries.push(PinEntry::Folder {
                    id: format!("folder.{}", slugify(folder_name)),
                    name: folder_name.to_owned(),
                    expanded,
                    items: folder_items,
                });
            }
        }

        // Additional handy pinned apps below folders.
        let extra_groups: &[&[&str]] = &[
            &["obsidian"],
            &["1password", "bitwarden"],
            &["calendar"],
            &["calculator", "calc"],
        ];
        for patterns in extra_groups {
            if let Some(id) = pick_first(patterns) {
                self.entries.push(PinEntry::Item { id, label: None });
            }
        }

        // Fallback if none of the curated apps matched: pin the first 6 installed apps.
        if self.entries.is_empty() {
            for (id, _) in apps.into_iter().take(6) {
                self.entries.push(PinEntry::Item {
                    id: id.to_owned(),
                    label: None,
                });
            }
        }

        !self.entries.is_empty()
    }
}

fn normalize_optional_label(label: Option<String>) -> Option<String> {
    label.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

fn temp_sibling(path: &Path) -> PathBuf {
    let mut name = path.file_name().map_or_else(
        || "pins.toml".to_owned(),
        |n| n.to_string_lossy().into_owned(),
    );
    name.push_str(&format!(".tmp.{}", std::process::id()));
    path.with_file_name(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pin_toggle_reorder_and_roundtrip() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("pins.toml");

        let mut store = PinStore::default();
        assert!(store.pin("appearance.theme"));
        assert!(!store.pin("appearance.theme"));
        assert!(store.pin("trigger.capture.screenshot"));
        assert!(store.pin("system.lock"));
        assert!(store.move_up("system.lock"));
        assert_eq!(
            store.ids(),
            vec![
                "appearance.theme",
                "system.lock",
                "trigger.capture.screenshot"
            ]
        );

        store.save(&file).expect("save pins");
        let loaded = PinStore::load(&file).expect("load pins");
        assert_eq!(loaded.entries(), store.entries());

        let mut loaded = loaded;
        assert!(!loaded.toggle("system.lock"));
        assert!(!loaded.is_pinned("system.lock"));
    }

    #[test]
    fn folders_file_rename_shift_reorder_and_v1_migration() {
        let dir = tempfile::tempdir().expect("tempdir");
        let v1_file = dir.path().join("v1.toml");
        fs::write(
            &v1_file,
            "version = 1\npinned = [\"apps.ghostty\", \"apps.btop\"]\n",
        )
        .expect("write v1");

        let mut store = PinStore::load(&v1_file).expect("load v1");
        assert!(store.was_loaded_from_disk());
        assert_eq!(store.ids(), vec!["apps.ghostty", "apps.btop"]);

        let infra_id = store.create_folder("Infra");
        assert!(store.file_into_folder(PinTarget::TopLevel(1), &infra_id));
        assert_eq!(store.entries().len(), 2);
        assert!(store.is_pinned("apps.btop"));

        // F2 rename folder
        assert!(store.rename_target(PinTarget::TopLevel(1), "Infrastructure"));
        if let PinEntry::Folder { name, items, .. } = &store.entries()[1] {
            assert_eq!(name, "Infrastructure");
            assert_eq!(items.len(), 1);
            assert_eq!(items[0].id, "apps.btop");
        } else {
            panic!("expected folder at index 1");
        }

        // Shift+K lifts the sole child out above the folder
        let moved = store.move_target_up(PinTarget::FolderChild {
            folder_idx: 1,
            child_idx: 0,
        });
        assert_eq!(moved, Some(PinTarget::TopLevel(1)));
        assert_eq!(store.entries().len(), 3);

        // Save v2 and reload
        let v2_file = dir.path().join("v2.toml");
        store.save(&v2_file).expect("save v2");
        let reloaded = PinStore::load(&v2_file).expect("reload v2");
        assert_eq!(reloaded.entries(), store.entries());
    }
}
