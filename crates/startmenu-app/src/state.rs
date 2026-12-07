use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use rune::{
    AppHandle, Key, KeyEvent, Modifier, Mods, OverlayHandle, PhysicalInput, PhysicalKeyCode,
    PointerPress, TextEdit, Tx,
};
use startmenu_omarchy::{
    AppBadge, BuiltInMenuRoute, DisplayRow, GuardResults, MenuItem, MenuKind, MenuTree,
    OmarchyPaths, OpenWindow, PinEntry, PinStore, PowerAction, RecentFile, ResolvedMenuRoute,
    RowSection, SessionInfo, actions, guards, jsonc, load_menu_tree, providers, recent,
    resolve_omarchy_menu_route, search, system, windows,
};
use startmenu_style::{
    LauncherLayout, LauncherSettings, LiveHyprlandBorder, LiveThemeSnapshot, Look, OmarchyVariant,
    PinnedLayout, ScrollBar,
};

use crate::settings::{self, SettingsChangedHook, SettingsWindowHandle};

pub const QUERY_FIELD_KEY: &str = "startmenu-query";
pub const MENU_VIEWPORT_KEY: &str = "startmenu-menu-list";
pub const PINNED_VIEWPORT_KEY: &str = "startmenu-pinned-grid";
pub const LIST_VIEWPORT_KEY: &str = "startmenu-list";

/// Synthetic collapsible folder id for recent files inside the left-column menu tree.
pub const RECENT_FOLDER_ID: &str = "__recent__";
/// Synthetic leaf id for the `Open in Files ›` action inside the collapsible Recent menu.
pub const RECENT_OPEN_FILES_ID: &str = "__recent__.open_in_files";

/// Columns in the right-column pinned applications and shortcuts grid in Start Menu layout.
pub const PIN_GRID_COLS: usize = 3;
/// Columns in the right-column pinned applications and shortcuts grid in wider Omacast layout.
pub const OMACAST_PIN_GRID_COLS: usize = 4;
/// Visible rows in the right-column pinned grid before vertical scrolling.
pub const PIN_GRID_VISIBLE_ROWS: usize = 4;
/// Default top inset (in logical points) below the shell status bar for `LauncherLayout::StartMenu`.
pub const DEFAULT_TOP_INSET: f32 = 31.0;

const MAX_RECENT_MENU: usize = 10;
const MAX_RECENT_LOADED: usize = 40;
const THEME_WATCH_INTERVAL: Duration = Duration::from_millis(250);
const LAUNCH_FLASH_DURATION: Duration = Duration::from_millis(280);
const ALT_SLOT_LABELS: [&str; 10] = ["1", "2", "3", "4", "5", "6", "7", "8", "9", "0"];

/// Asynchronous background work delivered into the Rune UI loop via `poll`.
pub enum BgEvent {
    GuardsReady(GuardResults),
    AppsReady(Vec<MenuItem>),
    RecentReady(Vec<RecentFile>),
    WindowsReady(Vec<OpenWindow>),
    ThemeReady {
        look: Box<Look>,
        snapshot: LiveThemeSnapshot,
    },
    ProviderReady {
        menu_id: String,
        rows: Vec<MenuItem>,
    },
}

/// Callback notified whenever the embedded launcher transitions between visible and hidden.
pub type VisibilityChangedCallback = Arc<dyn Fn(bool) + Send + Sync>;
/// Zero-fork compositor window-focus callback (`address -> focused`).
pub type FocusWindowCallback = Arc<dyn Fn(&str) -> bool + Send + Sync>;
/// Callback routing `Ctrl+,` / Settings button directly to the Unified Shell Settings window.
pub type OpenSettingsCallback = Arc<dyn Fn(Option<&str>) + Send + Sync>;
/// Intercepts Omarchy picker / modal actions (such as `appearance.theme` or
/// `appearance.background`) in-process without forking a shell script.
/// Returns `true` if handled (suppressing external command spawn).
pub type OpenModalCallback = Arc<dyn Fn(&str, serde_json::Value) -> bool + Send + Sync>;

/// Host-provided callbacks invoked by an embedded Start Menu overlay running inside `runeshell`.
#[derive(Clone)]
pub struct EmbeddedCallbacks {
    /// Notified whenever the launcher overlay transitions between visible and hidden.
    pub on_visibility_changed: VisibilityChangedCallback,
    /// Optional zero-fork compositor window-focus callback (`address -> focused`).
    pub on_focus_window: Option<FocusWindowCallback>,
    /// Optional callback routing `Ctrl+,` / Settings button directly to the Unified Shell Settings window.
    pub on_open_settings: Option<OpenSettingsCallback>,
    /// Intercepts Omarchy picker / modal actions (such as `appearance.theme` or
    /// `appearance.background`) in-process without forking a shell script.
    /// Returns `true` if handled (suppressing external command spawn).
    pub on_open_modal: Option<OpenModalCallback>,
}

impl Default for EmbeddedCallbacks {
    fn default() -> Self {
        Self {
            on_visibility_changed: Arc::new(|_| {}),
            on_focus_window: None,
            on_open_settings: None,
            on_open_modal: None,
        }
    }
}

impl std::fmt::Debug for EmbeddedCallbacks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EmbeddedCallbacks")
            .field("has_focus_window", &self.on_focus_window.is_some())
            .field("has_open_settings", &self.on_open_settings.is_some())
            .field("has_open_modal", &self.on_open_modal.is_some())
            .finish()
    }
}

/// How the menu closes itself when dismissed or after launching an action.
#[derive(Clone)]
pub enum HostKind {
    Daemon {
        overlay: OverlayHandle<MenuState>,
        visible: Arc<AtomicBool>,
    },
    Embedded {
        overlay: OverlayHandle<MenuState>,
        visible: Arc<AtomicBool>,
        callbacks: EmbeddedCallbacks,
        external_theme_sync: bool,
        manage_global_fonts: bool,
    },
    Preview {
        app: AppHandle<MenuState>,
    },
}

/// Primary screen shown inside the Start Menu body when the search query is empty.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ViewMode {
    /// Two-column Start Menu: Omarchy menu tree (+ collapsible Recent) on the left,
    /// 9×12 pinned applications & shortcuts grid on the right.
    Home,
    /// Full route browser (e.g. `All apps ›` or explicit `omarchy-startmenu toggle <route>`).
    Browse { route: String },
}

/// Which column holds keyboard focus in [`ViewMode::Home`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HomeFocus {
    Menu,
    Pinned,
}

/// Distinguishes native Omarchy menu items from the synthetic collapsible Recent files menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TreeRowKind {
    Menu,
    RecentFolder,
    RecentFile(RecentFile),
    RecentOpenFiles,
}

/// A visible row inside the active left-column folder derived from Omarchy's JSONC menu tree
/// or the `Recent` files folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreeRow {
    pub item_id: String,
    pub parent_id: String,
    pub target: String,
    pub row_kind: TreeRowKind,
    pub kind: MenuKind,
    pub badge: AppBadge,
    pub app_id: String,
    pub label: String,
    pub action: String,
    pub provider: String,
    pub is_folder: bool,
    pub child_count: usize,
    pub disabled: bool,
    pub checked: bool,
    pub pinned: bool,
}

/// View-ready tile inside the right-column 9×12 pinned applications & shortcuts grid.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinnedTile {
    pub item_id: String,
    pub label: String,
    pub kind: MenuKind,
    pub badge: AppBadge,
    pub app_id: String,
    pub target: String,
    pub action: String,
    pub detail: String,
    pub disabled: bool,
    /// Single-digit shortcut key (`"1"`..`"9"`, `"0"`) mapped to `Alt+(1-0)` for the top 10 tiles.
    pub shortcut: Option<&'static str>,
}

/// Where a right-click context menu was triggered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContextMenuOrigin {
    /// Right-clicked an item in the left Omarchy tree, Browse list, or Search results.
    MenuItem,
    /// Right-clicked a pinned tile inside the right-column 9×12 grid.
    PinnedTile { index: usize },
}

/// Active right-click context menu state.
#[derive(Clone, Debug)]
pub struct ContextMenuState {
    pub item_id: String,
    pub label: String,
    pub is_container: bool,
    pub disabled: bool,
    pub origin: ContextMenuOrigin,
    pub point: PointerPress,
}

/// Unified search result entry across Apps, Open Windows, Recent Files, and Omarchy Menu items.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SearchEntry {
    Menu(DisplayRow),
    Window(OpenWindow),
    RecentFile(RecentFile),
}

impl SearchEntry {
    #[must_use]
    pub const fn section_title(&self) -> &'static str {
        match self {
            Self::Menu(row) if matches!(row.kind, MenuKind::App) => "APPS",
            Self::Menu(_) => "MENU",
            Self::Window(_) => "WINDOWS",
            Self::RecentFile(_) => "RECENT FILES",
        }
    }

    #[must_use]
    pub fn disabled(&self) -> bool {
        matches!(self, Self::Menu(row) if row.disabled)
    }
}

/// Whether launching an item dismisses the menu immediately or keeps it open until Shift is released.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaunchMode {
    Dismiss,
    KeepOpenUntilShiftRelease,
}

impl LaunchMode {
    #[must_use]
    pub const fn from_shift(shift_held: bool) -> Self {
        if shift_held {
            Self::KeepOpenUntilShiftRelease
        } else {
            Self::Dismiss
        }
    }
}

/// Transient accent flash on the most recently launched item while Shift is held.
#[derive(Clone, Debug, PartialEq)]
pub struct LaunchFlash {
    pub key: String,
    pub until_clock: f64,
}

/// Complete UI and Omarchy menu state owned by the Rune runtime.
pub struct MenuState {
    pub paths: OmarchyPaths,
    pub look: Look,
    pub tree: MenuTree,
    pub guards: GuardResults,
    pub pins: PinStore,
    pub session: SessionInfo,
    pub power_actions: [PowerAction; 5],

    pub mode: ViewMode,
    pub home_focus: HomeFocus,
    pub active_menu: String,
    pub nav_stack: Vec<String>,
    pub query: TextEdit,

    /// Current folder displayed in the left Home menu column (`"root"`, a submenu target, or [`RECENT_FOLDER_ID`]).
    pub menu_folder: String,
    /// Navigation stack of `(parent_folder, entered_item_id)` pairs for stepping back out with `Left`.
    pub menu_stack: Vec<(String, String)>,
    pub tree_rows: Vec<TreeRow>,
    pub tree_selected: usize,

    pub pinned_tiles: Vec<PinnedTile>,
    pub pinned_selected: usize,

    pub recent_files: Vec<RecentFile>,
    pub open_windows: Vec<OpenWindow>,

    pub browse_rows: Vec<DisplayRow>,
    pub browse_selected: usize,
    pub search_entries: Vec<SearchEntry>,
    pub search_selected: usize,

    pub context_menu: Option<ContextMenuState>,
    last_pointer_pos: Option<(f32, f32)>,
    pub close_on_shift_release: bool,
    pub launched_counts: HashMap<String, u32>,
    pub launched_total: u32,
    pub last_launched_label: Option<String>,
    pub launch_flash: Option<LaunchFlash>,
    pub host: Option<HostKind>,
    /// Dynamic top inset in logical points below the status bar (`StartMenu` layout only).
    pub top_inset: f32,
    pub status_hint: Option<String>,
    pub menu_bar: ScrollBar,
    pub pinned_bar: ScrollBar,
    pub list_bar: ScrollBar,

    settings_window: Arc<Mutex<Option<SettingsWindowHandle>>>,
    active_route_key: Option<String>,
    active_route_slot: Option<Arc<Mutex<Option<String>>>>,
    route_tree_slot: Option<Arc<Mutex<MenuTree>>>,
    theme_snapshot: Option<LiveThemeSnapshot>,
    theme_watcher_started: bool,
    external_windows_sync: bool,
    watcher_stop: Arc<AtomicBool>,
    providers_loaded: HashSet<String>,
    bg_tx: Sender<BgEvent>,
    bg_rx: Receiver<BgEvent>,
}

impl Drop for MenuState {
    fn drop(&mut self) {
        self.watcher_stop.store(true, Ordering::Relaxed);
    }
}

impl MenuState {
    /// Creates an initialized menu state from disk (Omarchy JSONC + live Quattro theme + Strata icons).
    #[must_use]
    pub fn load(paths: OmarchyPaths, initial_route: &str) -> Self {
        Self::load_embedded(paths, initial_route, false)
    }

    /// Creates an initialized menu state for embedded hosting, optionally disabling background
    /// `hyprctl clients -j` subprocess forks when the embedding shell pushes open windows via
    /// [`Self::apply_open_windows`].
    #[must_use]
    pub fn load_embedded(
        paths: OmarchyPaths,
        initial_route: &str,
        external_windows_sync: bool,
    ) -> Self {
        let theme_snapshot = LiveThemeSnapshot::read_live();
        let look = theme_snapshot
            .as_ref()
            .and_then(|snap| Look::from_live_snapshot(snap, OmarchyVariant::Darker))
            .unwrap_or_else(|| Look::from_live_omarchy(OmarchyVariant::Darker));
        let tree = match load_menu_tree(&paths) {
            Ok(tree) => tree,
            Err(err) => {
                tracing::warn!(error = %err, "failed to load Omarchy menu; starting with fallback root");
                jsonc::merge_menu_sources(&[], &[], None)
            }
        };
        let pins = match PinStore::load(&paths.pins_file) {
            Ok(pins) => pins,
            Err(err) => {
                tracing::warn!(error = %err, "failed to load pins; starting empty");
                PinStore::default()
            }
        };
        let session = SessionInfo::discover();
        let power_actions = system::footer_power_actions(&tree);
        let (bg_tx, bg_rx) = mpsc::channel();
        let resolved = resolve_omarchy_menu_route(&tree, initial_route);
        let initial_key = resolved.canonical_route_key();
        let (mode, active_menu, nav_stack, menu_folder, menu_stack) = match resolved {
            ResolvedMenuRoute::BuiltInRoute(BuiltInMenuRoute::Apps) => (
                ViewMode::Browse {
                    route: "apps".to_owned(),
                },
                "apps".to_owned(),
                vec!["root".to_owned()],
                "root".to_owned(),
                Vec::new(),
            ),
            ResolvedMenuRoute::BuiltInRoute(BuiltInMenuRoute::Windows) => (
                ViewMode::Browse {
                    route: "windows".to_owned(),
                },
                "windows".to_owned(),
                vec!["root".to_owned()],
                "root".to_owned(),
                Vec::new(),
            ),
            ResolvedMenuRoute::BuiltInRoute(BuiltInMenuRoute::Recent) => (
                ViewMode::Home,
                "root".to_owned(),
                Vec::new(),
                RECENT_FOLDER_ID.to_owned(),
                vec![("root".to_owned(), RECENT_FOLDER_ID.to_owned())],
            ),
            ResolvedMenuRoute::Submenu(path) if !path.is_empty() => {
                let target = path.last().cloned().unwrap_or_else(|| "root".to_owned());
                let mut stack = vec!["root".to_owned()];
                stack.extend(path[..path.len().saturating_sub(1)].iter().cloned());
                (
                    ViewMode::Browse {
                        route: target.clone(),
                    },
                    target,
                    stack,
                    "root".to_owned(),
                    Vec::new(),
                )
            }
            ResolvedMenuRoute::Action { parent_path, .. } if !parent_path.is_empty() => {
                let target = parent_path
                    .last()
                    .cloned()
                    .unwrap_or_else(|| "root".to_owned());
                let mut stack = vec!["root".to_owned()];
                stack.extend(
                    parent_path[..parent_path.len().saturating_sub(1)]
                        .iter()
                        .cloned(),
                );
                (
                    ViewMode::Browse {
                        route: target.clone(),
                    },
                    target,
                    stack,
                    "root".to_owned(),
                    Vec::new(),
                )
            }
            _ => (
                ViewMode::Home,
                "root".to_owned(),
                Vec::new(),
                "root".to_owned(),
                Vec::new(),
            ),
        };

        let mut state = Self {
            paths,
            look,
            tree,
            guards: GuardResults::default(),
            pins,
            session,
            power_actions,
            mode,
            home_focus: HomeFocus::Menu,
            active_menu,
            nav_stack,
            query: TextEdit::new(""),
            menu_folder,
            menu_stack,
            tree_rows: Vec::new(),
            tree_selected: 0,
            pinned_tiles: Vec::new(),
            pinned_selected: 0,
            recent_files: Vec::new(),
            open_windows: Vec::new(),
            browse_rows: Vec::new(),
            browse_selected: 0,
            search_entries: Vec::new(),
            search_selected: 0,
            context_menu: None,
            last_pointer_pos: None,
            close_on_shift_release: false,
            launched_counts: HashMap::new(),
            launched_total: 0,
            last_launched_label: None,
            launch_flash: None,
            host: None,
            top_inset: DEFAULT_TOP_INSET,
            status_hint: None,
            menu_bar: ScrollBar::always(),
            pinned_bar: ScrollBar::always(),
            list_bar: ScrollBar::always(),
            settings_window: Arc::new(Mutex::new(None)),
            active_route_key: Some(initial_key),
            active_route_slot: None,
            route_tree_slot: None,
            theme_snapshot,
            theme_watcher_started: false,
            external_windows_sync,
            watcher_stop: Arc::new(AtomicBool::new(false)),
            providers_loaded: HashSet::new(),
            bg_tx,
            bg_rx,
        };
        state.rebuild_all();
        state.spawn_background_guards();
        state.spawn_background_apps();
        state.spawn_background_recent();
        if !external_windows_sync {
            state.spawn_background_windows();
        }
        state
    }

    /// Returns `true` when open windows are synced externally (suppressing `hyprctl` forks).
    #[must_use]
    pub const fn is_external_windows_sync(&self) -> bool {
        self.external_windows_sync
    }

    /// Attaches the daemon, embedded, or preview host control handle and starts live Omarchy theme
    /// watching unless `external_theme_sync` is enabled by the embedding shell host.
    pub fn set_host(&mut self, host: HostKind) {
        let external_theme_sync = matches!(
            host,
            HostKind::Embedded {
                external_theme_sync: true,
                ..
            }
        );
        self.host = Some(host);
        if !external_theme_sync && !self.theme_watcher_started {
            self.theme_watcher_started = true;
            self.spawn_theme_watcher();
        }
    }

    /// Attaches shared route-tracking slots used by [`crate::LauncherOverlayHandle`] so
    /// `toggle_route` knows the currently active canonical route and latest reloaded [`MenuTree`].
    pub fn set_route_sync(
        &mut self,
        active_route: Arc<Mutex<Option<String>>>,
        route_tree: Arc<Mutex<MenuTree>>,
    ) {
        *route_tree
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = self.tree.clone();
        self.active_route_slot = Some(active_route);
        self.route_tree_slot = Some(route_tree);
    }

    /// Returns the canonical route key of the currently active route, if any.
    #[must_use]
    pub fn active_route_key(&self) -> Option<&str> {
        self.active_route_key.as_deref()
    }

    /// Computes the canonical route key for the currently visible view/folder.
    #[must_use]
    pub fn current_route_key(&self) -> String {
        match &self.mode {
            ViewMode::Home => {
                if self.menu_folder == RECENT_FOLDER_ID {
                    ResolvedMenuRoute::BuiltInRoute(BuiltInMenuRoute::Recent).canonical_route_key()
                } else if self.menu_folder != "root" {
                    format!("submenu:{}", self.menu_folder)
                } else {
                    ResolvedMenuRoute::BuiltInRoute(BuiltInMenuRoute::Root).canonical_route_key()
                }
            }
            ViewMode::Browse { route } => {
                if route == "apps" {
                    ResolvedMenuRoute::BuiltInRoute(BuiltInMenuRoute::Apps).canonical_route_key()
                } else if route == "windows" {
                    ResolvedMenuRoute::BuiltInRoute(BuiltInMenuRoute::Windows).canonical_route_key()
                } else if route == "root" {
                    ResolvedMenuRoute::BuiltInRoute(BuiltInMenuRoute::Root).canonical_route_key()
                } else {
                    format!("submenu:{route}")
                }
            }
        }
    }

    fn sync_active_route_key(&mut self, key: Option<String>) {
        self.active_route_key.clone_from(&key);
        if let Some(slot) = &self.active_route_slot {
            let slot_value = if key.is_some() && !self.is_host_visible() {
                None
            } else {
                key
            };
            *slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = slot_value;
        }
    }

    fn sync_current_view_route_key(&mut self) {
        let key = self.current_route_key();
        self.sync_active_route_key(Some(key));
    }

    fn sync_route_tree(&self) {
        if let Some(slot) = &self.route_tree_slot {
            *slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = self.tree.clone();
        }
    }

    /// Returns `true` if the internal 250ms theme-polling thread has been started.
    #[must_use]
    pub const fn is_theme_watcher_started(&self) -> bool {
        self.theme_watcher_started
    }

    /// Updates the dynamic top inset (bar height + Hyprland `gaps_out`) used to position
    /// [`LauncherLayout::StartMenu`] below the top status bar.
    pub fn set_top_inset(&mut self, px: f32) {
        if px.is_finite() {
            self.top_inset = px.max(0.0);
        }
    }

    /// Returns the shared settings window handle slot so an embedding host can close any open
    /// Settings window on daemon shutdown.
    #[must_use]
    pub fn settings_window_slot(&self) -> Arc<Mutex<Option<SettingsWindowHandle>>> {
        Arc::clone(&self.settings_window)
    }

    /// Closes any standalone Settings window opened directly from this [`MenuState`].
    pub fn close_settings_window(&self) {
        if let Ok(mut guard) = self.settings_window.lock()
            && let Some(handle) = guard.take()
        {
            handle.close();
        }
    }

    /// Pushes live theme + Hyprland active border data from an embedding shell host (`ServiceHub`)
    /// without polling disk on a background thread.
    pub fn apply_shell_theme(
        &mut self,
        omarchy_slug: Option<String>,
        omarchy_colors_toml: Option<String>,
        hyprland_border: Option<LiveHyprlandBorder>,
        settings_override: Option<LauncherSettings>,
        tx: Option<&mut Tx>,
    ) {
        let settings = settings_override.unwrap_or_else(|| {
            self.theme_snapshot.as_ref().map_or_else(
                LauncherSettings::load_live,
                LiveThemeSnapshot::parse_settings,
            )
        });
        let omarchy_raw = match (omarchy_slug.as_deref(), omarchy_colors_toml.as_deref()) {
            (Some(slug), Some(colors)) => Some((slug, colors)),
            _ => None,
        };
        let prev_font = self.look.font.clone();
        self.look =
            Look::resolve_with_hyprland(&settings, omarchy_raw, hyprland_border.as_ref(), true);
        self.theme_snapshot = Some(LiveThemeSnapshot {
            omarchy_slug,
            omarchy_colors_toml,
            settings_toml: toml::to_string_pretty(&settings).ok(),
            strata_seed_toml: None,
            hyprland_border,
        });
        if let Some(tx) = tx
            && self.look.font != prev_font
        {
            self.sync_font_families(tx);
        }
    }

    /// Replaces the cached open-windows list pushed from an embedding compositor client
    /// (`HyprlandClient::clients()`), disabling duplicate `hyprctl clients -j` forks.
    pub fn apply_open_windows(&mut self, windows: Vec<OpenWindow>) {
        self.external_windows_sync = true;
        self.open_windows = windows;
        self.rebuild_browse_rows();
        self.rebuild_search_entries();
        self.clamp_selections();
    }

    /// Attempts to focus `address` via the embedded zero-fork callback when mounted in
    /// [`HostKind::Embedded`]. Returns `true` if the host handled the focus request.
    #[must_use]
    pub fn try_focus_window_embedded(&self, address: &str) -> bool {
        if let Some(HostKind::Embedded { callbacks, .. }) = &self.host
            && let Some(on_focus) = &callbacks.on_focus_window
        {
            return on_focus(address);
        }
        false
    }

    /// Attempts to open an in-process RuneShell modal via [`EmbeddedCallbacks::on_open_modal`]
    /// when `item_id` or `command` maps to a native picker modal. Returns `true` if handled.
    #[must_use]
    pub fn try_open_modal_embedded(&self, item_id: &str, command: Option<&str>) -> bool {
        let Some((modal_id, args_json)) = modal_request_for_action(item_id, command) else {
            return false;
        };
        let args = serde_json::from_str::<serde_json::Value>(&args_json)
            .unwrap_or_else(|_| serde_json::json!({}));
        self.try_open_modal_request_embedded(modal_id, args)
    }

    /// Attempts to open a specific in-process RuneShell modal by `(modal_id, args)` via
    /// [`EmbeddedCallbacks::on_open_modal`]. Returns `true` if handled.
    #[must_use]
    pub fn try_open_modal_request_embedded(&self, modal_id: &str, args: serde_json::Value) -> bool {
        let Some(HostKind::Embedded { callbacks, .. }) = &self.host else {
            return false;
        };
        let Some(on_open_modal) = &callbacks.on_open_modal else {
            return false;
        };
        on_open_modal(modal_id, args)
    }

    /// Attempts to open Unified Shell Settings via [`EmbeddedCallbacks::on_open_settings`].
    /// Returns `true` if handled.
    #[must_use]
    pub fn try_open_settings_embedded(&self, page: Option<&str>) -> bool {
        let Some(HostKind::Embedded { callbacks, .. }) = &self.host else {
            return false;
        };
        let Some(on_open_settings) = &callbacks.on_open_settings else {
            return false;
        };
        on_open_settings(page);
        true
    }

    /// Re-reads the active Omarchy theme + Strata settings if they changed on disk.
    pub fn refresh_theme_if_changed(&mut self) -> bool {
        let Some(next) = LiveThemeSnapshot::read_live() else {
            return false;
        };
        if self.theme_snapshot.as_ref() == Some(&next) {
            return false;
        }
        let Some(look) = Look::from_live_snapshot(&next, OmarchyVariant::Darker) else {
            return false;
        };
        tracing::info!(theme = %look.theme_name, "applied updated Omarchy theme");
        self.look = look;
        self.theme_snapshot = Some(next);
        true
    }

    /// Immediately applies updated launcher settings pushed from the separate Settings window.
    pub fn apply_settings(&mut self, settings: LauncherSettings) {
        let omarchy_raw = self.theme_snapshot.as_ref().and_then(|s| s.omarchy_raw());
        let live_border = self
            .theme_snapshot
            .as_ref()
            .and_then(|s| s.hyprland_border.as_ref());
        self.look = Look::resolve_with_hyprland(&settings, omarchy_raw, live_border, true);
        if matches!(
            self.host,
            Some(HostKind::Embedded {
                external_theme_sync: true,
                ..
            })
        ) {
            let serialized = toml::to_string_pretty(&settings).ok();
            match &mut self.theme_snapshot {
                Some(snap) => {
                    snap.settings_toml = serialized;
                }
                None => {
                    self.theme_snapshot = Some(LiveThemeSnapshot {
                        omarchy_slug: None,
                        omarchy_colors_toml: None,
                        settings_toml: serialized,
                        strata_seed_toml: None,
                        hyprland_border: None,
                    });
                }
            }
        } else if let Some(snap) = LiveThemeSnapshot::read_live() {
            self.theme_snapshot = Some(snap);
        }
    }

    /// Applies the active [`Look`]'s font families to Rune unless embedded with
    /// `manage_global_fonts: false`.
    pub fn sync_font_families(&self, tx: &mut Tx) {
        if matches!(
            self.host,
            Some(HostKind::Embedded {
                manage_global_fonts: false,
                ..
            })
        ) {
            return;
        }
        let (sans, mono) = self.look.font_families();
        tx.set_font_families(sans, mono);
    }

    /// Applies updated launcher settings and optionally syncs preview sizing / font families.
    pub fn apply_settings_with_tx(&mut self, settings: LauncherSettings, tx: &mut Tx) {
        let prev_layout = self.look.launcher_layout;
        let prev_font = self.look.font.clone();
        self.apply_settings(settings);
        self.sync_preview_window_size(prev_layout, tx);
        if self.look.font != prev_font {
            self.sync_font_families(tx);
        }
    }

    fn sync_preview_window_size(&self, prev_layout: LauncherLayout, tx: &mut Tx) {
        if prev_layout != self.look.launcher_layout
            && matches!(self.host, Some(HostKind::Preview { .. }))
        {
            let (w, h) = crate::view::panel_size(self.look.launcher_layout);
            tx.resize_window_instant((w + 32.0, h + 32.0));
        }
    }

    /// Opens (or focuses) the separate Strata-modeled launcher Settings window, or routes to the
    /// embedding shell's Unified Settings window when [`EmbeddedCallbacks::on_open_settings`] is set.
    pub fn open_settings(&mut self, _tx: &mut Tx) {
        self.release_scrollbars();
        self.clear_launch_feedback();
        self.sync_active_route_key(None);
        let hook: SettingsChangedHook = match &self.host {
            Some(HostKind::Daemon { overlay, visible }) => {
                visible.store(false, Ordering::Release);
                overlay.release_keys();
                overlay.hide();
                let overlay = overlay.clone();
                Arc::new(move |next: &LauncherSettings| {
                    let next = next.clone();
                    overlay.update(move |state, tx| state.apply_settings_with_tx(next, tx));
                })
            }
            Some(HostKind::Embedded {
                overlay,
                visible,
                callbacks,
                ..
            }) => {
                let was_visible = visible.swap(false, Ordering::AcqRel);
                overlay.release_keys();
                overlay.hide();
                if was_visible {
                    (callbacks.on_visibility_changed)(false);
                }
                if let Some(on_open) = &callbacks.on_open_settings {
                    on_open(None);
                    return;
                }
                let overlay = overlay.clone();
                Arc::new(move |next: &LauncherSettings| {
                    let next = next.clone();
                    overlay.update(move |state, tx| state.apply_settings_with_tx(next, tx));
                })
            }
            Some(HostKind::Preview { app }) => {
                let app = app.clone();
                Arc::new(move |next: &LauncherSettings| {
                    let next = next.clone();
                    app.update(move |state, tx| state.apply_settings_with_tx(next, tx));
                })
            }
            None => Arc::new(|_| {}),
        };
        settings::open_settings_window(&self.settings_window, hook);
    }

    /// True when the unified search results view should be rendered.
    #[must_use]
    pub fn is_searching(&self) -> bool {
        !self.query.text.trim().is_empty()
    }

    /// Visible recent files shown inside the collapsible `Recent` menu.
    #[must_use]
    pub fn visible_recent_files(&self) -> &[RecentFile] {
        let end = self.recent_files.len().min(MAX_RECENT_MENU);
        &self.recent_files[..end]
    }

    /// Active column count for the right-column pinned section (`3` or `4` for tiles, `1` for list).
    #[must_use]
    pub const fn pinned_cols(&self) -> usize {
        match self.look.pinned_layout {
            PinnedLayout::Tiles => match self.look.launcher_layout {
                LauncherLayout::StartMenu => PIN_GRID_COLS,
                LauncherLayout::Omacast => OMACAST_PIN_GRID_COLS,
            },
            PinnedLayout::List => 1,
        }
    }

    /// Returns the currently highlighted pinned tile to preview in the footer bar of the
    /// pinned column.
    #[must_use]
    pub fn previewed_pin(&self) -> Option<&PinnedTile> {
        if self.home_focus == HomeFocus::Pinned {
            return self.pinned_tiles.get(self.pinned_selected);
        }
        None
    }

    fn pointer_moved(&mut self, point: PointerPress) -> bool {
        if self.context_menu.is_some() {
            return false;
        }
        if let Some((lx, ly)) = self.last_pointer_pos
            && (point.x - lx).abs() < 0.5
            && (point.y - ly).abs() < 0.5
        {
            return false;
        }
        self.last_pointer_pos = Some((point.x, point.y));
        true
    }

    /// Moves active selection to a left-column tree row when the pointer moves over it.
    /// Returns `true` if the visual selection changed.
    pub fn hover_tree_row(&mut self, idx: usize, point: PointerPress) -> bool {
        if !self.pointer_moved(point) {
            return false;
        }
        if !self.tree_rows.get(idx).is_some_and(|r| !r.disabled) {
            return false;
        }
        if self.home_focus == HomeFocus::Menu && self.tree_selected == idx {
            return false;
        }
        self.home_focus = HomeFocus::Menu;
        self.tree_selected = idx;
        true
    }

    /// Moves active selection to a right-column pinned tile when the pointer moves over it.
    /// Returns `true` if the visual selection changed.
    pub fn hover_pinned_tile(&mut self, idx: usize, point: PointerPress) -> bool {
        if !self.pointer_moved(point) {
            return false;
        }
        if !self.pinned_tiles.get(idx).is_some_and(|t| !t.disabled) {
            return false;
        }
        if self.home_focus == HomeFocus::Pinned && self.pinned_selected == idx {
            return false;
        }
        self.home_focus = HomeFocus::Pinned;
        self.pinned_selected = idx;
        true
    }

    /// Moves active selection to a browse row when the pointer moves over it.
    /// Returns `true` if the visual selection changed.
    pub fn hover_browse_row(&mut self, idx: usize, point: PointerPress) -> bool {
        if !self.pointer_moved(point) {
            return false;
        }
        if !self.browse_rows.get(idx).is_some_and(|r| !r.disabled) {
            return false;
        }
        if self.browse_selected == idx {
            return false;
        }
        self.browse_selected = idx;
        true
    }

    /// Moves active selection to a search result row when the pointer moves over it.
    /// Returns `true` if the visual selection changed.
    pub fn hover_search_row(&mut self, idx: usize, point: PointerPress) -> bool {
        if !self.pointer_moved(point) {
            return false;
        }
        if !self.search_entries.get(idx).is_some_and(|e| !e.disabled()) {
            return false;
        }
        if self.search_selected == idx {
            return false;
        }
        self.search_selected = idx;
        true
    }

    /// Opens the right-click context menu for an Omarchy menu item or pinned tile.
    pub fn open_context_menu(
        &mut self,
        item_id: String,
        label: String,
        is_container: bool,
        disabled: bool,
        origin: ContextMenuOrigin,
        point: PointerPress,
    ) {
        self.context_menu = Some(ContextMenuState {
            item_id,
            label,
            is_container,
            disabled,
            origin,
            point,
        });
    }

    /// Closes any active right-click context menu.
    pub fn close_context_menu(&mut self) {
        self.context_menu = None;
    }

    /// Header breadcrumb for the current browse route.
    #[must_use]
    pub fn header_title(&self) -> String {
        match &self.mode {
            ViewMode::Home => "Omarchy".to_owned(),
            ViewMode::Browse { route } => {
                if route == "apps" {
                    "All apps".to_owned()
                } else if route == "windows" {
                    "Open windows".to_owned()
                } else if route == "root" {
                    "Omarchy".to_owned()
                } else {
                    let path = self.tree.path_for(route);
                    if path.is_empty() { route.clone() } else { path }
                }
            }
        }
    }

    /// True when the left Home menu column is currently stepped inside a subfolder.
    #[must_use]
    pub fn is_in_subfolder(&self) -> bool {
        self.menu_folder != "root"
    }

    /// Display title for the currently open left-column folder.
    #[must_use]
    pub fn menu_folder_title(&self) -> String {
        if self.menu_folder == "root" {
            return "Omarchy".to_owned();
        }
        if self.menu_folder == RECENT_FOLDER_ID {
            return "Recent".to_owned();
        }
        self.tree
            .get(&self.menu_folder)
            .map(|entry| MenuTree::label_for(&self.guards, entry))
            .unwrap_or_else(|| self.menu_folder.clone())
    }

    /// True while a stepped-into dynamic provider folder has not finished loading its items yet.
    #[must_use]
    pub fn menu_folder_is_loading(&self) -> bool {
        self.tree_rows.is_empty()
            && self.tree.get(&self.menu_folder).is_some_and(|entry| {
                !entry.provider.is_empty() && !self.providers_loaded.contains(&entry.id)
            })
    }

    /// Opens a specific Omarchy route (plain route string, dotted path, alias, or JSON payload),
    /// refreshes theme/recents/windows, populates the submenu navigation stack, resets search and
    /// cursor, and focuses the query field.
    pub fn open_route(&mut self, route: &str, tx: &mut Tx) {
        let _ = self.open_route_inner(route, true, tx);
    }

    /// Variant of [`Self::open_route`] used by [`crate::LauncherOverlayHandle`] after it has
    /// already attempted any direct modal/settings redirect synchronously.
    pub(crate) fn open_route_without_redirect(&mut self, route: &str, tx: &mut Tx) {
        let _ = self.open_route_inner(route, false, tx);
    }

    /// Toggles `route` on this [`MenuState`]:
    /// - If currently visible on the same canonical route, dismisses and returns `false`.
    /// - If currently visible on a different route (or currently hidden), opens `route` and
    ///   returns `true` (or `false` if redirected to a native modal/settings and dismissed).
    pub fn toggle_route(&mut self, route: &str, tx: &mut Tx) -> bool {
        let resolved = resolve_omarchy_menu_route(&self.tree, route);
        let target_key = resolved.canonical_route_key();
        if self.is_host_visible() && self.active_route_key.as_deref() == Some(target_key.as_str()) {
            self.dismiss(tx);
            return false;
        }
        let remained_open = self.open_route_inner(route, true, tx);
        if remained_open {
            self.mark_host_visible(true);
        }
        remained_open
    }

    fn is_host_visible(&self) -> bool {
        match &self.host {
            Some(HostKind::Daemon { visible, .. } | HostKind::Embedded { visible, .. }) => {
                visible.load(Ordering::Acquire)
            }
            Some(HostKind::Preview { .. }) | None => self.active_route_key.is_some(),
        }
    }

    fn mark_host_visible(&mut self, shown: bool) {
        match &self.host {
            Some(HostKind::Daemon { overlay, visible }) => {
                visible.store(shown, Ordering::Release);
                if shown {
                    overlay.show();
                    overlay.request_keys();
                } else {
                    overlay.release_keys();
                    overlay.hide();
                }
            }
            Some(HostKind::Embedded {
                overlay,
                visible,
                callbacks,
                ..
            }) => {
                let was_visible = visible.swap(shown, Ordering::AcqRel);
                if shown {
                    overlay.show();
                    overlay.request_keys();
                } else {
                    overlay.release_keys();
                    overlay.hide();
                }
                if was_visible != shown {
                    (callbacks.on_visibility_changed)(shown);
                }
            }
            Some(HostKind::Preview { .. }) | None => {}
        }
        if shown {
            if let Some(slot) = &self.active_route_slot {
                *slot
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) =
                    self.active_route_key.clone();
            }
        } else {
            self.sync_active_route_key(None);
        }
    }

    fn open_submenu_path(&mut self, path: &[String]) {
        let Some(target) = path.last().cloned() else {
            self.active_menu = "root".to_owned();
            self.mode = ViewMode::Home;
            self.nav_stack.clear();
            return;
        };
        let mut stack = Vec::with_capacity(path.len());
        stack.push("root".to_owned());
        stack.extend(path[..path.len().saturating_sub(1)].iter().cloned());
        self.nav_stack = stack;
        self.active_menu = target.clone();
        self.mode = ViewMode::Browse {
            route: target.clone(),
        };
        self.ensure_provider_loaded(&target);
    }

    fn open_route_inner(&mut self, route: &str, allow_redirect: bool, tx: &mut Tx) -> bool {
        let prev_layout = self.look.launcher_layout;
        let prev_font = self.look.font.clone();
        if !matches!(
            self.host,
            Some(HostKind::Embedded {
                external_theme_sync: true,
                ..
            })
        ) {
            self.refresh_theme_if_changed();
        }
        self.sync_preview_window_size(prev_layout, tx);
        if self.look.font != prev_font {
            self.sync_font_families(tx);
        }

        let resolved = resolve_omarchy_menu_route(&self.tree, route);
        let canonical_key = resolved.canonical_route_key();

        self.nav_stack.clear();
        self.menu_folder = "root".to_owned();
        self.menu_stack.clear();
        self.query.clear();
        self.status_hint = None;
        self.context_menu = None;
        self.last_pointer_pos = None;
        self.release_scrollbars();
        self.clear_launch_feedback();
        self.home_focus = HomeFocus::Menu;
        self.tree_selected = 0;
        self.pinned_selected = 0;
        self.browse_selected = 0;
        self.search_selected = 0;

        let mut preselect_browse_item: Option<String> = None;
        let mut preselect_tree_item: Option<String> = None;

        match resolved {
            ResolvedMenuRoute::ModalRedirect { modal_id, args } => {
                if allow_redirect && self.try_open_modal_request_embedded(modal_id, args) {
                    self.dismiss(tx);
                    return false;
                }
                if let Some(fallback_id) = modal_fallback_item_id(modal_id)
                    && let Some(entry) = self.tree.get(fallback_id).cloned()
                {
                    let parent_path = if entry.parent.is_empty() || entry.parent == "root" {
                        Vec::new()
                    } else {
                        self.tree.ancestor_path(&entry.parent)
                    };
                    if parent_path.is_empty() {
                        self.active_menu = "root".to_owned();
                        self.mode = ViewMode::Home;
                        preselect_tree_item = Some(entry.id);
                    } else {
                        self.open_submenu_path(&parent_path);
                        preselect_browse_item = Some(entry.id);
                    }
                } else {
                    self.active_menu = "root".to_owned();
                    self.mode = ViewMode::Home;
                }
            }
            ResolvedMenuRoute::BuiltInRoute(BuiltInMenuRoute::Root) => {
                self.active_menu = "root".to_owned();
                self.mode = ViewMode::Home;
            }
            ResolvedMenuRoute::BuiltInRoute(BuiltInMenuRoute::Apps) => {
                self.active_menu = "apps".to_owned();
                self.mode = ViewMode::Browse {
                    route: "apps".to_owned(),
                };
                self.nav_stack = vec!["root".to_owned()];
                self.ensure_provider_loaded("apps");
            }
            ResolvedMenuRoute::BuiltInRoute(BuiltInMenuRoute::Windows) => {
                self.active_menu = "windows".to_owned();
                self.mode = ViewMode::Browse {
                    route: "windows".to_owned(),
                };
                self.nav_stack = vec!["root".to_owned()];
            }
            ResolvedMenuRoute::BuiltInRoute(BuiltInMenuRoute::Recent) => {
                self.active_menu = "root".to_owned();
                self.mode = ViewMode::Home;
                self.menu_folder = RECENT_FOLDER_ID.to_owned();
                self.menu_stack = vec![("root".to_owned(), RECENT_FOLDER_ID.to_owned())];
            }
            ResolvedMenuRoute::BuiltInRoute(BuiltInMenuRoute::Settings) => {
                if allow_redirect && self.try_open_settings_embedded(None) {
                    self.dismiss(tx);
                    return false;
                }
                if self.tree.get("setup").is_some() {
                    self.open_submenu_path(&["setup".to_owned()]);
                } else {
                    self.active_menu = "root".to_owned();
                    self.mode = ViewMode::Home;
                }
            }
            ResolvedMenuRoute::BuiltInRoute(BuiltInMenuRoute::Keybindings) => {
                if allow_redirect
                    && self.try_open_modal_request_embedded(
                        "runeshell.keybindings",
                        serde_json::json!({}),
                    )
                {
                    self.dismiss(tx);
                    return false;
                }
                if let Some(entry) = self.tree.get("learn.keybindings").cloned() {
                    let parent_path = self.tree.ancestor_path(&entry.parent);
                    if parent_path.is_empty() {
                        self.active_menu = "root".to_owned();
                        self.mode = ViewMode::Home;
                        preselect_tree_item = Some(entry.id);
                    } else {
                        self.open_submenu_path(&parent_path);
                        preselect_browse_item = Some(entry.id);
                    }
                } else if self.tree.get("learn").is_some() {
                    self.open_submenu_path(&["learn".to_owned()]);
                } else {
                    self.active_menu = "root".to_owned();
                    self.mode = ViewMode::Home;
                }
            }
            ResolvedMenuRoute::Submenu(path) => {
                self.open_submenu_path(&path);
            }
            ResolvedMenuRoute::Action {
                item_id,
                parent_path,
                command,
            } => {
                if allow_redirect
                    && self.try_open_modal_embedded(
                        &item_id,
                        (!command.is_empty()).then_some(command.as_str()),
                    )
                {
                    self.dismiss(tx);
                    return false;
                }
                if parent_path.is_empty() {
                    self.active_menu = "root".to_owned();
                    self.mode = ViewMode::Home;
                    preselect_tree_item = Some(item_id);
                } else {
                    self.open_submenu_path(&parent_path);
                    preselect_browse_item = Some(item_id);
                }
            }
        }

        self.sync_active_route_key(Some(canonical_key));
        self.rebuild_all();

        if let Some(item_id) = preselect_browse_item {
            if let Some(idx) = self
                .browse_rows
                .iter()
                .position(|row| row.item_id == item_id && !row.disabled)
                .or_else(|| {
                    self.browse_rows
                        .iter()
                        .position(|row| row.item_id == item_id)
                })
            {
                self.browse_selected = idx;
                tx.scroll_into_view_in(LIST_VIEWPORT_KEY, row_element_key(idx));
            }
        } else if matches!(self.mode, ViewMode::Browse { .. }) {
            self.browse_selected = self
                .browse_rows
                .iter()
                .position(|row| !row.disabled)
                .unwrap_or(0);
        }

        if let Some(item_id) = preselect_tree_item {
            if let Some(idx) = self
                .tree_rows
                .iter()
                .position(|row| row.item_id == item_id && !row.disabled)
                .or_else(|| self.tree_rows.iter().position(|row| row.item_id == item_id))
            {
                self.tree_selected = idx;
                tx.scroll_into_view_in(MENU_VIEWPORT_KEY, tree_row_key(&item_id));
            }
        } else if matches!(self.mode, ViewMode::Home) {
            self.tree_selected = self
                .tree_rows
                .iter()
                .position(|row| !row.disabled)
                .unwrap_or(0);
        }

        self.spawn_background_recent();
        self.spawn_background_windows();
        tx.focus(QUERY_FIELD_KEY, true);
        true
    }

    /// Switches into the `All apps` browser view.
    pub fn open_all_apps(&mut self, tx: &mut Tx) {
        self.query.clear();
        self.nav_stack = vec!["root".to_owned()];
        self.context_menu = None;
        self.active_menu = "apps".to_owned();
        self.mode = ViewMode::Browse {
            route: "apps".to_owned(),
        };
        self.browse_selected = 0;
        self.ensure_provider_loaded("apps");
        self.sync_current_view_route_key();
        self.rebuild_all();
        tx.focus(QUERY_FIELD_KEY, true);
    }

    /// Returns to the two-column [`ViewMode::Home`] view.
    pub fn return_home(&mut self, tx: &mut Tx) {
        self.query.clear();
        self.nav_stack.clear();
        self.menu_folder = "root".to_owned();
        self.menu_stack.clear();
        self.context_menu = None;
        self.active_menu = "root".to_owned();
        self.mode = ViewMode::Home;
        self.tree_selected = 0;
        self.sync_current_view_route_key();
        self.rebuild_all();
        tx.focus(QUERY_FIELD_KEY, true);
    }

    /// Reloads Omarchy JSONC sources, live Quattro theme, recents, windows, and guards.
    pub fn reload_all(&mut self) {
        let snap = LiveThemeSnapshot::read_live();
        if let Some(look) = snap
            .as_ref()
            .and_then(|s| Look::from_live_snapshot(s, OmarchyVariant::Darker))
        {
            self.look = look;
            self.theme_snapshot = snap;
        } else {
            self.look = Look::from_live_omarchy(OmarchyVariant::Darker);
        }
        match load_menu_tree(&self.paths) {
            Ok(tree) => {
                self.tree = tree;
                self.power_actions = system::footer_power_actions(&self.tree);
                self.providers_loaded.clear();
                self.sync_route_tree();
            }
            Err(err) => {
                tracing::warn!(error = %err, "menu reload failed; keeping previous items");
            }
        }
        if let Ok(pins) = PinStore::load(&self.paths.pins_file) {
            self.pins = pins;
        }
        if self.menu_folder != "root" && self.menu_folder != RECENT_FOLDER_ID {
            if self.tree.get(&self.menu_folder).is_none() {
                self.menu_folder = "root".to_owned();
                self.menu_stack.clear();
            } else {
                let folder = self.menu_folder.clone();
                self.ensure_provider_loaded(&folder);
            }
        }
        self.rebuild_all();
        self.spawn_background_guards();
        self.spawn_background_apps();
        self.spawn_background_recent();
        self.spawn_background_windows();
    }

    /// Pins `id` and persists the pin store (used by right-click menu and IPC/CLI).
    pub fn pin_item(&mut self, id: &str) -> bool {
        let changed = self.pins.pin(id);
        if changed {
            self.persist_pins();
            self.rebuild_all();
        }
        changed
    }

    /// Unpins `id` and persists the pin store (used by right-click menu and IPC/CLI).
    pub fn unpin_item(&mut self, id: &str) -> bool {
        let changed = self.pins.unpin(id);
        if changed {
            self.persist_pins();
            self.rebuild_all();
        }
        changed
    }

    /// Moves a pinned item one slot earlier in the 9×12 grid and persists the store.
    pub fn move_pin_earlier(&mut self, id: &str) -> bool {
        let changed = self.pins.move_up(id);
        if changed {
            self.persist_pins();
            self.rebuild_all();
            if let Some(idx) = self.pinned_tiles.iter().position(|t| t.item_id == id) {
                self.pinned_selected = idx;
            }
        }
        changed
    }

    /// Moves a pinned item one slot later in the 9×12 grid and persists the store.
    pub fn move_pin_later(&mut self, id: &str) -> bool {
        let changed = self.pins.move_down(id);
        if changed {
            self.persist_pins();
            self.rebuild_all();
            if let Some(idx) = self.pinned_tiles.iter().position(|t| t.item_id == id) {
                self.pinned_selected = idx;
            }
        }
        changed
    }

    fn persist_pins(&self) {
        if let Err(err) = self.pins.save(&self.paths.pins_file) {
            tracing::error!(error = %err, "failed to persist pins");
        }
    }

    /// Recomputes the Omarchy tree rows, pinned tiles, browse rows, and unified search entries.
    pub fn rebuild_all(&mut self) {
        self.rebuild_tree_rows();
        self.rebuild_pinned_tiles();
        self.rebuild_browse_rows();
        self.rebuild_search_entries();
        self.clamp_selections();
    }

    fn rebuild_tree_rows(&mut self) {
        let mut rows = Vec::new();
        let current_folder = self.menu_folder.clone();

        if current_folder == RECENT_FOLDER_ID {
            for file in self.visible_recent_files() {
                rows.push(TreeRow {
                    item_id: format!("{RECENT_FOLDER_ID}.file.{}", file.path.to_string_lossy()),
                    parent_id: RECENT_FOLDER_ID.to_owned(),
                    target: String::new(),
                    row_kind: TreeRowKind::RecentFile(file.clone()),
                    kind: MenuKind::Action,
                    badge: AppBadge::None,
                    app_id: String::new(),
                    label: file.name.clone(),
                    action: String::new(),
                    provider: String::new(),
                    is_folder: false,
                    child_count: 0,
                    disabled: false,
                    checked: false,
                    pinned: false,
                });
            }
            rows.push(TreeRow {
                item_id: RECENT_OPEN_FILES_ID.to_owned(),
                parent_id: RECENT_FOLDER_ID.to_owned(),
                target: String::new(),
                row_kind: TreeRowKind::RecentOpenFiles,
                kind: MenuKind::Action,
                badge: AppBadge::None,
                app_id: String::new(),
                label: "Open in Files".to_owned(),
                action: String::new(),
                provider: String::new(),
                is_folder: false,
                child_count: 0,
                disabled: false,
                checked: false,
                pinned: false,
            });
            self.tree_rows = rows;
            return;
        }

        self.collect_folder_children(&current_folder, &mut rows);

        if current_folder == "root" {
            let recent_visible = self.visible_recent_files();
            rows.push(TreeRow {
                item_id: RECENT_FOLDER_ID.to_owned(),
                parent_id: "root".to_owned(),
                target: RECENT_FOLDER_ID.to_owned(),
                row_kind: TreeRowKind::RecentFolder,
                kind: MenuKind::Menu,
                badge: AppBadge::None,
                app_id: String::new(),
                label: "Recent".to_owned(),
                action: String::new(),
                provider: String::new(),
                is_folder: true,
                child_count: recent_visible.len(),
                disabled: false,
                checked: false,
                pinned: false,
            });
        }

        self.tree_rows = rows;
    }

    fn collect_folder_children(&self, parent_id: &str, out: &mut Vec<TreeRow>) {
        for id in &self.tree.order {
            let Some(entry) = self.tree.get(id) else {
                continue;
            };
            if entry.parent != parent_id {
                continue;
            }
            // The header already provides a dedicated `All apps ›` button for the desktop app list.
            if parent_id == "root" && entry.id == "apps" {
                continue;
            }
            if !self.tree.is_visible(&self.guards, entry) {
                continue;
            }
            let is_folder = entry.is_container();
            let target = entry.open_target().to_owned();
            let child_count = if is_folder {
                self.visible_child_count(&target)
            } else {
                0
            };

            out.push(TreeRow {
                item_id: entry.id.clone(),
                parent_id: parent_id.to_owned(),
                target,
                row_kind: TreeRowKind::Menu,
                kind: entry.kind,
                badge: entry.badge,
                app_id: entry.app_id.clone(),
                label: MenuTree::label_for(&self.guards, entry),
                action: entry.action.clone(),
                provider: entry.provider.clone(),
                is_folder,
                child_count,
                disabled: MenuTree::is_disabled(&self.guards, entry),
                checked: MenuTree::is_marked(&self.guards, entry),
                pinned: self.pins.is_pinned(&entry.id),
            });
        }
    }

    fn rebuild_pinned_tiles(&mut self) {
        let mut tiles = Vec::new();
        let mut push_tile = |id: &str, custom_label: Option<&str>| {
            let Some(entry) = self.tree.get(id) else {
                return;
            };
            if !self.tree.is_visible(&self.guards, entry) {
                return;
            }
            let label = custom_label
                .map(str::to_owned)
                .unwrap_or_else(|| entry.label.clone());
            let detail = if !entry.description.is_empty() {
                entry.description.clone()
            } else {
                let parent_path = self.tree.parent_path_for(id);
                if !parent_path.is_empty() {
                    parent_path
                } else if entry.is_container() {
                    "Submenu".to_owned()
                } else {
                    String::new()
                }
            };
            let shortcut = ALT_SLOT_LABELS.get(tiles.len()).copied();
            tiles.push(PinnedTile {
                item_id: entry.id.clone(),
                label,
                kind: entry.kind,
                badge: entry.badge,
                app_id: entry.app_id.clone(),
                target: entry.open_target().to_owned(),
                action: entry.action.clone(),
                detail,
                disabled: MenuTree::is_disabled(&self.guards, entry),
                shortcut,
            });
        };

        for entry in self.pins.entries() {
            match entry {
                PinEntry::Item { id, label } => push_tile(id, label.as_deref()),
                PinEntry::Folder { items, .. } => {
                    for child in items {
                        push_tile(&child.id, child.label.as_deref());
                    }
                }
            }
        }

        self.pinned_tiles = tiles;
    }

    fn visible_child_count(&self, parent_id: &str) -> usize {
        self.tree
            .order
            .iter()
            .filter_map(|id| self.tree.get(id))
            .filter(|child| child.parent == parent_id && self.tree.is_visible(&self.guards, child))
            .count()
    }

    fn rebuild_browse_rows(&mut self) {
        let route = match &self.mode {
            ViewMode::Browse { route } => route.as_str(),
            ViewMode::Home => self.active_menu.as_str(),
        };
        if route == "windows" {
            self.browse_rows = self
                .open_windows
                .iter()
                .enumerate()
                .map(|(idx, win)| DisplayRow {
                    item_id: window_launch_key(&win.address),
                    kind: MenuKind::Action,
                    badge: AppBadge::None,
                    icon: String::new(),
                    icon_font: String::new(),
                    app_icon: String::new(),
                    app_id: win.class.clone(),
                    label: if win.title.is_empty() {
                        win.class.clone()
                    } else {
                        win.title.clone()
                    },
                    target: String::new(),
                    detail: format!("{} · WS {}", win.class, win.workspace),
                    path: "Open windows".to_owned(),
                    child_count: 0,
                    action: windows::focus_window_action(&win.address),
                    provider: String::new(),
                    disabled: false,
                    checked: false,
                    pinned: false,
                    score: i64::try_from(idx).unwrap_or(0),
                    section: RowSection::Main,
                })
                .collect();
            return;
        }
        if route == "root" {
            let empty_pins = PinStore::default();
            self.browse_rows =
                search::build_display_rows(&self.tree, &self.guards, &empty_pins, route, "");
        } else {
            self.browse_rows =
                search::build_display_rows(&self.tree, &self.guards, &self.pins, route, "");
        }
    }

    fn rebuild_search_entries(&mut self) {
        let trimmed = self.query.text.trim();
        if trimmed.is_empty() {
            self.search_entries.clear();
            return;
        }
        let needle = trimmed.to_lowercase();
        let terms: Vec<&str> = needle.split_whitespace().collect();

        let menu_rows =
            search::build_display_rows(&self.tree, &self.guards, &self.pins, "root", trimmed);

        let mut app_entries = Vec::new();
        let mut other_menu_entries = Vec::new();
        for row in menu_rows {
            if row.kind == MenuKind::App {
                app_entries.push(SearchEntry::Menu(row));
            } else {
                other_menu_entries.push(SearchEntry::Menu(row));
            }
        }

        let window_entries: Vec<SearchEntry> = self
            .open_windows
            .iter()
            .filter(|win| {
                let hay = format!("{} {} {}", win.title, win.class, win.workspace).to_lowercase();
                terms.iter().all(|term| hay.contains(term))
            })
            .take(6)
            .cloned()
            .map(SearchEntry::Window)
            .collect();

        let file_entries: Vec<SearchEntry> = self
            .recent_files
            .iter()
            .filter(|file| {
                let hay = format!("{} {}", file.name, file.parent_display).to_lowercase();
                terms.iter().all(|term| hay.contains(term))
            })
            .take(8)
            .cloned()
            .map(SearchEntry::RecentFile)
            .collect();

        let mut all = Vec::with_capacity(
            app_entries.len()
                + window_entries.len()
                + file_entries.len()
                + other_menu_entries.len(),
        );
        all.extend(app_entries);
        all.extend(window_entries);
        all.extend(file_entries);
        all.extend(other_menu_entries);
        self.search_entries = all;
    }

    fn clamp_selections(&mut self) {
        if self.tree_rows.is_empty() {
            self.tree_selected = 0;
        } else if self.tree_selected >= self.tree_rows.len() {
            self.tree_selected = self.tree_rows.len() - 1;
        }

        if self.pinned_tiles.is_empty() {
            self.pinned_selected = 0;
            if self.home_focus == HomeFocus::Pinned {
                self.home_focus = HomeFocus::Menu;
            }
        } else if self.pinned_selected >= self.pinned_tiles.len() {
            self.pinned_selected = self.pinned_tiles.len() - 1;
        }

        if self.browse_rows.is_empty() || self.browse_selected >= self.browse_rows.len() {
            self.browse_selected = 0;
        }

        if self.search_entries.is_empty() || self.search_selected >= self.search_entries.len() {
            self.search_selected = 0;
        }
    }

    /// Moves selection up (`-1`) or down (`1`) in the active view/column, skipping disabled rows.
    pub fn step_selection(&mut self, delta: isize, tx: &mut Tx) {
        if self.is_searching() {
            let len = self.search_entries.len();
            if len == 0 {
                return;
            }
            let next = next_enabled(self.search_selected, len, delta, |i| {
                !self.search_entries[i].disabled()
            });
            self.search_selected = next;
            tx.scroll_into_view_in(LIST_VIEWPORT_KEY, row_element_key(next));
            return;
        }

        match self.mode {
            ViewMode::Home => match self.home_focus {
                HomeFocus::Menu => {
                    let len = self.tree_rows.len();
                    if len == 0 {
                        return;
                    }
                    let next = next_enabled(self.tree_selected, len, delta, |i| {
                        !self.tree_rows[i].disabled
                    });
                    self.tree_selected = next;
                    let key = tree_row_key(&self.tree_rows[next].item_id);
                    tx.scroll_into_view_in(MENU_VIEWPORT_KEY, key);
                }
                HomeFocus::Pinned => {
                    let len = self.pinned_tiles.len();
                    if len == 0 {
                        return;
                    }
                    let cols = self.pinned_cols();
                    let next = step_grid_vertical(self.pinned_selected, len, cols, delta);
                    self.pinned_selected = next;
                    let key = pinned_tile_key(&self.pinned_tiles[next].item_id);
                    tx.scroll_into_view_in(PINNED_VIEWPORT_KEY, key);
                }
            },
            ViewMode::Browse { .. } => {
                let len = self.browse_rows.len();
                if len == 0 {
                    return;
                }
                let next = next_enabled(self.browse_selected, len, delta, |i| {
                    !self.browse_rows[i].disabled
                });
                self.browse_selected = next;
                tx.scroll_into_view_in(LIST_VIEWPORT_KEY, row_element_key(next));
            }
        }
    }

    /// Handles changes to the search query input.
    pub fn on_query_changed(&mut self) {
        self.status_hint = None;
        self.context_menu = None;
        if !self.query.text.trim().is_empty() {
            self.load_providers_for_search();
        }
        self.search_selected = 0;
        self.rebuild_all();
    }

    /// Activates the currently highlighted item in whichever mode/column is active.
    pub fn activate_selected(&mut self, tx: &mut Tx) {
        let mode = LaunchMode::from_shift(tx.mods().shift);
        self.activate_selected_with_mode(mode, tx);
    }

    /// Activates the currently highlighted item with an explicit [`LaunchMode`].
    pub fn activate_selected_with_mode(&mut self, mode: LaunchMode, tx: &mut Tx) {
        if self.is_searching() {
            self.activate_search_index_with_mode(self.search_selected, mode, tx);
            return;
        }
        match self.mode {
            ViewMode::Home => match self.home_focus {
                HomeFocus::Menu => self.activate_tree_row_with_mode(self.tree_selected, mode, tx),
                HomeFocus::Pinned => {
                    self.activate_pinned_tile_with_mode(self.pinned_selected, mode, tx);
                }
            },
            ViewMode::Browse { .. } => {
                self.activate_browse_index_with_mode(self.browse_selected, mode, tx);
            }
        }
    }

    /// Activates a row in the Home left-column menu (stepping into folders or launching items).
    pub fn activate_tree_row(&mut self, idx: usize, tx: &mut Tx) {
        let mode = LaunchMode::from_shift(tx.mods().shift);
        self.activate_tree_row_with_mode(idx, mode, tx);
    }

    /// Activates a row in the Home left-column menu with an explicit [`LaunchMode`].
    pub fn activate_tree_row_with_mode(&mut self, idx: usize, mode: LaunchMode, tx: &mut Tx) {
        let Some(row) = self.tree_rows.get(idx).cloned() else {
            return;
        };
        if row.disabled {
            return;
        }
        match row.row_kind {
            TreeRowKind::RecentFolder => {
                self.enter_menu_folder(RECENT_FOLDER_ID, &row.item_id, Some(tx));
            }
            TreeRowKind::RecentFile(file) => {
                self.open_recent_file_with_mode(&file, mode, tx);
            }
            TreeRowKind::RecentOpenFiles => {
                self.open_in_files_with_mode(mode, tx);
            }
            TreeRowKind::Menu => {
                if row.is_folder {
                    self.enter_menu_folder(&row.target, &row.item_id, Some(tx));
                    return;
                }
                if !row.action.is_empty() {
                    self.launch_action(row.item_id, row.action, Some(&row.label), mode, tx);
                } else if self.try_open_modal_embedded(&row.item_id, None) {
                    self.dismiss(tx);
                }
            }
        }
    }

    /// Steps into an Omarchy submenu (or the `Recent` folder) so the left column displays only
    /// that folder's contents, loading its dynamic provider if needed.
    pub fn enter_menu_folder(&mut self, target: &str, origin_item_id: &str, tx: Option<&mut Tx>) {
        self.menu_stack
            .push((self.menu_folder.clone(), origin_item_id.to_owned()));
        self.menu_folder = target.to_owned();
        self.home_focus = HomeFocus::Menu;
        self.context_menu = None;
        self.last_pointer_pos = None;
        if target != RECENT_FOLDER_ID {
            self.ensure_provider_loaded(target);
        }
        self.sync_current_view_route_key();
        self.rebuild_all();
        self.tree_selected = self
            .tree_rows
            .iter()
            .position(|row| !row.disabled)
            .unwrap_or(0);
        if let Some(tx) = tx
            && let Some(row) = self.tree_rows.get(self.tree_selected)
        {
            tx.scroll_into_view_in(MENU_VIEWPORT_KEY, tree_row_key(&row.item_id));
        }
    }

    /// Steps back out of the current left-column folder to its parent, restoring selection to the
    /// folder row that was entered.
    pub fn leave_menu_folder(&mut self, tx: Option<&mut Tx>) -> bool {
        if !self.is_in_subfolder() && self.menu_stack.is_empty() {
            return false;
        }
        let (parent, entered_id) = self
            .menu_stack
            .pop()
            .unwrap_or_else(|| ("root".to_owned(), String::new()));
        self.menu_folder = parent;
        self.home_focus = HomeFocus::Menu;
        self.context_menu = None;
        self.last_pointer_pos = None;
        self.sync_current_view_route_key();
        self.rebuild_all();
        if !entered_id.is_empty()
            && let Some(idx) = self
                .tree_rows
                .iter()
                .position(|row| row.item_id == entered_id)
        {
            self.tree_selected = idx;
        } else {
            self.tree_selected = self
                .tree_rows
                .iter()
                .position(|row| !row.disabled)
                .unwrap_or(0);
        }
        if let Some(tx) = tx {
            if let Some(row) = self.tree_rows.get(self.tree_selected) {
                tx.scroll_into_view_in(MENU_VIEWPORT_KEY, tree_row_key(&row.item_id));
            }
            tx.focus(QUERY_FIELD_KEY, true);
        }
        true
    }

    /// Activates a pinned application or shortcut tile in the 9×12 right-column grid.
    pub fn activate_pinned_tile(&mut self, idx: usize, tx: &mut Tx) {
        let mode = LaunchMode::from_shift(tx.mods().shift);
        self.activate_pinned_tile_with_mode(idx, mode, tx);
    }

    /// Activates a pinned application or shortcut tile with an explicit [`LaunchMode`].
    pub fn activate_pinned_tile_with_mode(&mut self, idx: usize, mode: LaunchMode, tx: &mut Tx) {
        let Some(tile) = self.pinned_tiles.get(idx).cloned() else {
            return;
        };
        if tile.disabled {
            return;
        }
        self.activate_item_by_id_with_mode(&tile.item_id, mode, tx);
    }

    /// Activates any Omarchy menu item or application by its `item_id`.
    pub fn activate_item_by_id(&mut self, item_id: &str, tx: &mut Tx) {
        let mode = LaunchMode::from_shift(tx.mods().shift);
        self.activate_item_by_id_with_mode(item_id, mode, tx);
    }

    /// Activates any Omarchy menu item or application by its `item_id` with an explicit [`LaunchMode`].
    pub fn activate_item_by_id_with_mode(&mut self, item_id: &str, mode: LaunchMode, tx: &mut Tx) {
        let Some(entry) = self.tree.get(item_id).cloned() else {
            return;
        };
        if MenuTree::is_disabled(&self.guards, &entry) {
            return;
        }
        self.context_menu = None;
        if entry.is_container() {
            let target = entry.open_target().to_owned();
            self.nav_stack.push(self.active_menu.clone());
            self.active_menu = target.clone();
            self.mode = ViewMode::Browse {
                route: target.clone(),
            };
            self.query.clear();
            self.browse_selected = 0;
            self.status_hint = None;
            self.ensure_provider_loaded(&target);
            self.sync_current_view_route_key();
            self.rebuild_all();
            tx.focus(QUERY_FIELD_KEY, true);
            return;
        }
        if !entry.action.is_empty() {
            let label = MenuTree::label_for(&self.guards, &entry);
            self.launch_action(entry.id, entry.action, Some(&label), mode, tx);
        } else if self.try_open_modal_embedded(&entry.id, None) {
            self.dismiss(tx);
        }
    }

    /// Opens a recent file with `xdg-open`, dismissing unless Shift is held.
    pub fn open_recent_file(&mut self, file: &RecentFile, tx: &mut Tx) {
        let mode = LaunchMode::from_shift(tx.mods().shift);
        self.open_recent_file_with_mode(file, mode, tx);
    }

    fn open_recent_file_with_mode(&mut self, file: &RecentFile, mode: LaunchMode, tx: &mut Tx) {
        let quoted = providers::shell_quote(&file.path.to_string_lossy());
        let cmd = format!("uwsm-app -- xdg-open {quoted}");
        self.launch_action(
            recent_file_launch_key(&file.path),
            cmd,
            Some(&file.name),
            mode,
            tx,
        );
    }

    /// Launches Strata (or the default file manager) at `recent:///`.
    pub fn open_in_files(&mut self, tx: &mut Tx) {
        let mode = LaunchMode::from_shift(tx.mods().shift);
        self.open_in_files_with_mode(mode, tx);
    }

    fn open_in_files_with_mode(&mut self, mode: LaunchMode, tx: &mut Tx) {
        let cmd = "if command -v strata >/dev/null 2>&1; then uwsm-app -- strata recent:///; else uwsm-app -- xdg-open \"$HOME\"; fi".to_owned();
        self.launch_action(
            RECENT_OPEN_FILES_ID.to_owned(),
            cmd,
            Some("Files"),
            mode,
            tx,
        );
    }

    /// Executes one of the 5 footer session/power actions and dismisses.
    pub fn trigger_power_action(&mut self, index: usize, tx: &mut Tx) {
        let Some(action) = self.power_actions.get(index) else {
            return;
        };
        let command = action.command.clone();
        self.launch_action(
            format!("__power__.{index}"),
            command,
            Some(action.label),
            LaunchMode::Dismiss,
            tx,
        );
    }

    /// Activates a row in the `Browse` (`All apps` / explicit Omarchy route) view.
    pub fn activate_browse_index(&mut self, index: usize, tx: &mut Tx) {
        let mode = LaunchMode::from_shift(tx.mods().shift);
        self.activate_browse_index_with_mode(index, mode, tx);
    }

    /// Activates a row in the `Browse` view with an explicit [`LaunchMode`].
    pub fn activate_browse_index_with_mode(&mut self, index: usize, mode: LaunchMode, tx: &mut Tx) {
        let Some(row) = self.browse_rows.get(index).cloned() else {
            return;
        };
        if row.disabled {
            return;
        }
        if matches!(row.kind, MenuKind::Menu | MenuKind::Link) {
            let target = row.target.clone();
            self.nav_stack.push(self.active_menu.clone());
            self.active_menu = target.clone();
            self.mode = ViewMode::Browse {
                route: target.clone(),
            };
            self.query.clear();
            self.browse_selected = 0;
            self.status_hint = None;
            self.ensure_provider_loaded(&target);
            self.sync_current_view_route_key();
            self.rebuild_all();
            tx.focus(QUERY_FIELD_KEY, true);
            return;
        }

        if let Some(address) = row.item_id.strip_prefix("__window__.")
            && self.try_focus_window_embedded(address)
        {
            match mode {
                LaunchMode::Dismiss => self.dismiss(tx),
                LaunchMode::KeepOpenUntilShiftRelease => {
                    self.record_shift_launch(row.item_id, Some(&row.label), tx);
                }
            }
            return;
        }

        if !row.action.is_empty() {
            self.launch_action(row.item_id, row.action, Some(&row.label), mode, tx);
        } else if self.try_open_modal_embedded(&row.item_id, None) {
            self.dismiss(tx);
        }
    }

    /// Activates a unified search entry (app/menu, open window, or recent file).
    pub fn activate_search_index(&mut self, index: usize, tx: &mut Tx) {
        let mode = LaunchMode::from_shift(tx.mods().shift);
        self.activate_search_index_with_mode(index, mode, tx);
    }

    /// Activates a unified search entry with an explicit [`LaunchMode`].
    pub fn activate_search_index_with_mode(&mut self, index: usize, mode: LaunchMode, tx: &mut Tx) {
        let Some(entry) = self.search_entries.get(index).cloned() else {
            return;
        };
        match entry {
            SearchEntry::Menu(row) => {
                if row.disabled {
                    return;
                }
                if matches!(row.kind, MenuKind::Menu | MenuKind::Link) {
                    let target = row.target;
                    self.active_menu = target.clone();
                    self.mode = ViewMode::Browse {
                        route: target.clone(),
                    };
                    self.query.clear();
                    self.browse_selected = 0;
                    self.ensure_provider_loaded(&target);
                    self.sync_current_view_route_key();
                    self.rebuild_all();
                    tx.focus(QUERY_FIELD_KEY, true);
                } else if !row.action.is_empty() {
                    self.launch_action(row.item_id, row.action, Some(&row.label), mode, tx);
                } else if self.try_open_modal_embedded(&row.item_id, None) {
                    self.dismiss(tx);
                }
            }
            SearchEntry::Window(win) => {
                if self.try_focus_window_embedded(&win.address) {
                    match mode {
                        LaunchMode::Dismiss => self.dismiss(tx),
                        LaunchMode::KeepOpenUntilShiftRelease => {
                            self.record_shift_launch(
                                window_launch_key(&win.address),
                                Some(&win.title),
                                tx,
                            );
                        }
                    }
                } else {
                    let cmd = windows::focus_window_action(&win.address);
                    self.launch_action(
                        window_launch_key(&win.address),
                        cmd,
                        Some(&win.title),
                        mode,
                        tx,
                    );
                }
            }
            SearchEntry::RecentFile(file) => {
                self.open_recent_file_with_mode(&file, mode, tx);
            }
        }
    }

    /// Steps back one submenu / view level, or dismisses when already at Home with empty query.
    pub fn go_back_or_dismiss(&mut self, tx: &mut Tx) {
        if !self.query.text.is_empty() {
            self.query.clear();
            self.search_selected = 0;
            self.rebuild_all();
            return;
        }
        match self.mode {
            ViewMode::Browse { .. } => {
                let exited_route = self.active_menu.clone();
                if let Some(prev) = self.nav_stack.pop() {
                    self.active_menu = prev.clone();
                    if prev == "root" {
                        self.mode = ViewMode::Home;
                        self.menu_folder = "root".to_owned();
                        self.menu_stack.clear();
                        self.browse_selected = 0;
                        self.sync_current_view_route_key();
                        self.rebuild_all();
                    } else {
                        self.mode = ViewMode::Browse {
                            route: prev.clone(),
                        };
                        self.ensure_provider_loaded(&prev);
                        self.sync_current_view_route_key();
                        self.rebuild_all();
                        self.browse_selected = self
                            .browse_rows
                            .iter()
                            .position(|row| row.item_id == exited_route && !row.disabled)
                            .or_else(|| self.browse_rows.iter().position(|row| !row.disabled))
                            .unwrap_or(0);
                        if !self.browse_rows.is_empty() {
                            tx.scroll_into_view_in(
                                LIST_VIEWPORT_KEY,
                                row_element_key(self.browse_selected),
                            );
                        }
                    }
                    tx.focus(QUERY_FIELD_KEY, true);
                } else {
                    self.return_home(tx);
                }
            }
            ViewMode::Home => {
                if self.is_in_subfolder() {
                    self.leave_menu_folder(Some(tx));
                } else {
                    self.dismiss(tx);
                }
            }
        }
    }

    /// How many times `launch_key` has been launched during the active Shift-hold session.
    #[must_use]
    pub fn launch_count(&self, launch_key: &str) -> u32 {
        self.launched_counts.get(launch_key).copied().unwrap_or(0)
    }

    /// True while `launch_key` is playing its brief post-launch confirmation flash.
    #[must_use]
    pub fn is_launch_flashing(&self, launch_key: &str) -> bool {
        self.launch_flash
            .as_ref()
            .is_some_and(|flash| flash.key == launch_key)
    }

    /// Clears the transient launch flash once its deadline has passed, re-arming the wake timer
    /// if polled slightly early.
    pub fn expire_launch_flash(&mut self, clock: f64, tx: &mut Tx) -> bool {
        let Some(flash) = &self.launch_flash else {
            return false;
        };
        if clock >= flash.until_clock {
            self.launch_flash = None;
            return true;
        }
        let remaining = (flash.until_clock - clock).max(0.016);
        tx.wake_after(Duration::from_secs_f64(remaining));
        false
    }

    fn clear_launch_feedback(&mut self) {
        self.close_on_shift_release = false;
        self.launched_counts.clear();
        self.launched_total = 0;
        self.last_launched_label = None;
        self.launch_flash = None;
    }

    fn release_scrollbars(&self) {
        self.menu_bar.release();
        self.pinned_bar.release();
        self.list_bar.release();
    }

    /// Hides the daemon or embedded overlay (or quits in preview mode).
    pub fn dismiss(&mut self, tx: &mut Tx) {
        self.context_menu = None;
        self.last_pointer_pos = None;
        self.release_scrollbars();
        self.clear_launch_feedback();
        self.sync_active_route_key(None);
        match &self.host {
            Some(HostKind::Daemon { overlay, visible }) => {
                visible.store(false, Ordering::Release);
                overlay.release_keys();
                overlay.hide();
            }
            Some(HostKind::Embedded {
                overlay,
                visible,
                callbacks,
                ..
            }) => {
                let was_visible = visible.swap(false, Ordering::AcqRel);
                overlay.release_keys();
                overlay.hide();
                if was_visible {
                    (callbacks.on_visibility_changed)(false);
                }
            }
            Some(HostKind::Preview { .. }) | None => {
                tx.quit();
            }
        }
    }

    fn record_shift_launch(&mut self, launch_key: String, label: Option<&str>, tx: &mut Tx) {
        self.close_on_shift_release = true;
        *self.launched_counts.entry(launch_key.clone()).or_insert(0) += 1;
        self.launched_total = self.launched_total.saturating_add(1);
        let clean_label = label.filter(|l| !l.is_empty());
        self.last_launched_label = clean_label.map(str::to_owned);
        self.launch_flash = Some(LaunchFlash {
            key: launch_key,
            until_clock: tx.clock() + LAUNCH_FLASH_DURATION.as_secs_f64(),
        });
        tx.wake_after(LAUNCH_FLASH_DURATION + Duration::from_millis(10));
        self.status_hint = Some(match clean_label {
            Some(label) => format!("Launched {label} · release Shift to close"),
            None => "Release Shift to close".to_owned(),
        });
        tx.focus(QUERY_FIELD_KEY, true);
    }

    fn launch_action(
        &mut self,
        launch_key: String,
        action: String,
        label: Option<&str>,
        mode: LaunchMode,
        tx: &mut Tx,
    ) {
        let cmd = (!action.is_empty()).then_some(action.as_str());
        if self.try_open_modal_embedded(&launch_key, cmd) {
            // Native RuneShell modals are mutually exclusive with Start Menu, so always dismiss
            // cleanly (even if Shift was held) and skip spawning the external shell command.
            self.dismiss(tx);
            return;
        }
        match mode {
            LaunchMode::Dismiss => {
                self.release_scrollbars();
                self.clear_launch_feedback();
                self.sync_active_route_key(None);
                match &self.host {
                    Some(HostKind::Daemon { overlay, visible }) => {
                        visible.store(false, Ordering::Release);
                        let action_for_token = action.clone();
                        overlay.activation_token(move |token| {
                            if let Err(err) =
                                actions::spawn_action(&action_for_token, token.as_deref())
                            {
                                tracing::error!(error = %err, "failed to execute menu action");
                            }
                        });
                        overlay.release_keys();
                        overlay.hide();
                    }
                    Some(HostKind::Embedded {
                        overlay,
                        visible,
                        callbacks,
                        ..
                    }) => {
                        let was_visible = visible.swap(false, Ordering::AcqRel);
                        let action_for_token = action.clone();
                        overlay.activation_token(move |token| {
                            if let Err(err) =
                                actions::spawn_action(&action_for_token, token.as_deref())
                            {
                                tracing::error!(error = %err, "failed to execute menu action");
                            }
                        });
                        overlay.release_keys();
                        overlay.hide();
                        if was_visible {
                            (callbacks.on_visibility_changed)(false);
                        }
                    }
                    Some(HostKind::Preview { .. }) | None => {
                        if let Err(err) = actions::spawn_action(&action, None) {
                            tracing::error!(error = %err, "failed to execute menu action");
                        }
                        tx.quit();
                    }
                }
            }
            LaunchMode::KeepOpenUntilShiftRelease => {
                self.record_shift_launch(launch_key, label, tx);
                match &self.host {
                    Some(HostKind::Daemon { overlay, .. } | HostKind::Embedded { overlay, .. }) => {
                        let action_for_token = action.clone();
                        overlay.activation_token(move |token| {
                            if let Err(err) =
                                actions::spawn_action(&action_for_token, token.as_deref())
                            {
                                tracing::error!(error = %err, "failed to execute menu action");
                            }
                        });
                    }
                    Some(HostKind::Preview { .. }) | None => {
                        if let Err(err) = actions::spawn_action(&action, None) {
                            tracing::error!(error = %err, "failed to execute menu action");
                        }
                    }
                }
            }
        }
    }

    /// Drains any completed background guard, provider, recent-file, and window updates.
    pub fn drain_background(&mut self, tx: &mut Tx) -> bool {
        let mut changed = false;
        while let Ok(event) = self.bg_rx.try_recv() {
            match event {
                BgEvent::GuardsReady(guards) => {
                    self.guards = guards;
                    changed = true;
                }
                BgEvent::AppsReady(apps) => {
                    jsonc::merge_app_rows(&mut self.tree, apps);
                    self.providers_loaded.insert("apps".to_owned());
                    changed = true;
                }
                BgEvent::RecentReady(files) => {
                    self.recent_files = files;
                    changed = true;
                }
                BgEvent::WindowsReady(wins) => {
                    self.open_windows = wins;
                    changed = true;
                }
                BgEvent::ThemeReady { look, snapshot } => {
                    tracing::info!(theme = %look.theme_name, "live Omarchy theme updated");
                    let prev_layout = self.look.launcher_layout;
                    let prev_font = self.look.font.clone();
                    self.look = *look;
                    self.theme_snapshot = Some(snapshot);
                    self.sync_preview_window_size(prev_layout, tx);
                    if self.look.font != prev_font {
                        self.sync_font_families(tx);
                    }
                    changed = true;
                }
                BgEvent::ProviderReady { menu_id, rows } => {
                    jsonc::swap_provider_rows(&mut self.tree, &menu_id, rows);
                    changed = true;
                }
            }
        }
        if changed {
            self.rebuild_all();
        }
        changed
    }

    fn spawn_background_guards(&self) {
        let tree = self.tree.clone();
        let tx = self.bg_tx.clone();
        let wake = self.wake_fn();
        thread::spawn(move || match guards::evaluate_guards(&tree) {
            Ok(results) => {
                let _ = tx.send(BgEvent::GuardsReady(results));
                wake();
            }
            Err(err) => {
                tracing::debug!(error = %err, "guard evaluation skipped");
            }
        });
    }

    fn spawn_background_apps(&self) {
        let tx = self.bg_tx.clone();
        let wake = self.wake_fn();
        thread::spawn(move || {
            let apps = providers::load_desktop_apps();
            let _ = tx.send(BgEvent::AppsReady(apps));
            wake();
        });
    }

    fn spawn_background_recent(&self) {
        let path = self.paths.recent_xbel.clone();
        let tx = self.bg_tx.clone();
        let wake = self.wake_fn();
        thread::spawn(move || {
            let files = recent::load_recent_files(&path, MAX_RECENT_LOADED);
            let _ = tx.send(BgEvent::RecentReady(files));
            wake();
        });
    }

    fn spawn_background_windows(&self) {
        if self.external_windows_sync {
            return;
        }
        let tx = self.bg_tx.clone();
        let wake = self.wake_fn();
        thread::spawn(move || {
            let wins = windows::load_open_windows();
            let _ = tx.send(BgEvent::WindowsReady(wins));
            wake();
        });
    }

    fn spawn_theme_watcher(&self) {
        let tx = self.bg_tx.clone();
        let wake = self.wake_fn();
        let stop = Arc::clone(&self.watcher_stop);
        let mut last = self.theme_snapshot.clone();
        thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                thread::sleep(THEME_WATCH_INTERVAL);
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                let Some(next) = LiveThemeSnapshot::read_live() else {
                    continue;
                };
                if last.as_ref() == Some(&next) {
                    continue;
                }
                let Some(look) = Look::from_live_snapshot(&next, OmarchyVariant::Darker) else {
                    continue;
                };
                last = Some(next.clone());
                if tx
                    .send(BgEvent::ThemeReady {
                        look: Box::new(look),
                        snapshot: next,
                    })
                    .is_err()
                {
                    break;
                }
                wake();
            }
        });
    }

    fn ensure_provider_loaded(&mut self, menu_id: &str) {
        let Some(entry) = self.tree.get(menu_id) else {
            return;
        };
        if entry.provider.is_empty() || self.providers_loaded.contains(menu_id) {
            return;
        }
        let provider_key = entry.provider.clone();
        self.providers_loaded.insert(menu_id.to_owned());
        if provider_key == "apps" {
            self.spawn_background_apps();
            return;
        }
        let id = menu_id.to_owned();
        let tx = self.bg_tx.clone();
        let wake = self.wake_fn();
        thread::spawn(
            move || match providers::load_shell_provider(&id, &provider_key) {
                Ok(rows) => {
                    let _ = tx.send(BgEvent::ProviderReady { menu_id: id, rows });
                    wake();
                }
                Err(err) => {
                    tracing::debug!(provider = %provider_key, error = %err, "provider load failed");
                }
            },
        );
    }

    fn load_providers_for_search(&mut self) {
        let pending: Vec<String> = self
            .tree
            .order
            .iter()
            .filter_map(|id| self.tree.get(id))
            .filter(|entry| {
                !entry.provider.is_empty() && !self.providers_loaded.contains(&entry.id)
            })
            .map(|entry| entry.id.clone())
            .collect();
        for id in pending {
            self.ensure_provider_loaded(&id);
        }
    }

    fn wake_fn(&self) -> Box<dyn Fn() + Send> {
        match &self.host {
            Some(HostKind::Daemon { overlay, .. } | HostKind::Embedded { overlay, .. }) => {
                let overlay = overlay.clone();
                Box::new(move || overlay.update_if(|state, tx| state.drain_background(tx)))
            }
            Some(HostKind::Preview { app }) => {
                let app = app.clone();
                Box::new(move || app.update_if(|state, tx| state.drain_background(tx)))
            }
            None => Box::new(|| {}),
        }
    }

    /// Handles modifier state transitions (closing the menu once Shift is released after a
    /// Shift-held launch).
    pub fn handle_modifiers(&mut self, mods: Mods, tx: &mut Tx) {
        if self.close_on_shift_release && !mods.shift {
            self.dismiss(tx);
        }
    }

    /// Observes physical modifier state updates on the focused search input so releasing Shift
    /// closes the menu even if Shift was already held before the overlay received keyboard focus.
    pub fn handle_physical_input(&mut self, ev: &PhysicalInput, tx: &mut Tx) -> bool {
        // Check `tx.mods().shift` in addition to `ev`: on Wayland layer-shell overlays, Rune's
        // `dispatch_button` queues a transient `PhysicalInput::Modifiers(Mods::default())` on
        // primary mouse-down right before the live XKB `Modifiers` event restores `held_mods`.
        if self.close_on_shift_release
            && let PhysicalInput::Modifiers(mods) = ev
            && !mods.shift
            && !tx.mods().shift
        {
            self.dismiss(tx);
            return true;
        }
        false
    }

    /// Global key handler shared by both the search input and the overlay window.
    pub fn handle_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        if let Key::Modifier {
            modifier: Modifier::ShiftLeft | Modifier::ShiftRight,
            pressed: false,
        } = ev.key
        {
            if self.close_on_shift_release && !ev.mods.shift && !tx.mods().shift {
                self.dismiss(tx);
                return true;
            }
            return false;
        }

        if self.query.is_composing() {
            return false;
        }
        let mods = ev.mods;
        let plain_or_shift = !(mods.ctrl || mods.alt || mods.cmd || mods.logo);

        if ev.key == Key::Escape {
            if !tx.key_repeat() {
                if self.context_menu.is_some() {
                    self.close_context_menu();
                    tx.focus(QUERY_FIELD_KEY, true);
                } else if !matches!(self.mode, ViewMode::Home)
                    || self.is_in_subfolder()
                    || !self.query.text.is_empty()
                {
                    self.go_back_or_dismiss(tx);
                } else {
                    self.dismiss(tx);
                }
            }
            return true;
        }

        // Alt+(1-0) (and Alt+Shift+(1-0) to keep open) launches the top 10 pinned items.
        if mods.alt && !mods.ctrl && !mods.cmd && !mods.logo {
            let slot_idx = match &ev.key {
                Key::Text(ch) if ch.len() == 1 => {
                    ch.chars().next().and_then(alt_digit_to_pin_index)
                }
                _ => None,
            }
            .or_else(|| tx.key_base().and_then(alt_digit_to_pin_index))
            .or_else(|| tx.physical_key().and_then(physical_digit_to_pin_index));
            if let Some(slot_idx) = slot_idx {
                if !tx.key_repeat() {
                    let mode = LaunchMode::from_shift(mods.shift || tx.mods().shift);
                    self.activate_pinned_tile_with_mode(slot_idx, mode, tx);
                }
                return true;
            }
        }

        if mods.ctrl && !mods.alt && !mods.cmd && !mods.logo {
            match &ev.key {
                Key::Text(ch) if ch.eq_ignore_ascii_case("j") || ch.eq_ignore_ascii_case("n") => {
                    self.step_selection(1, tx);
                    return true;
                }
                Key::Text(ch) if ch.eq_ignore_ascii_case("k") => {
                    self.step_selection(-1, tx);
                    return true;
                }
                Key::Text(ch) if ch.eq_ignore_ascii_case("r") => {
                    if !tx.key_repeat() {
                        self.reload_all();
                        self.sync_font_families(tx);
                        self.status_hint = Some("Reloaded Omarchy sources".to_owned());
                    }
                    return true;
                }
                Key::Text(ch) if ch == "," => {
                    if !tx.key_repeat() {
                        self.open_settings(tx);
                    }
                    return true;
                }
                _ => {}
            }
        }

        match ev.key {
            Key::Tab if plain_or_shift => {
                if matches!(self.mode, ViewMode::Home) && !self.is_searching() {
                    self.home_focus = match self.home_focus {
                        HomeFocus::Menu if !self.pinned_tiles.is_empty() => HomeFocus::Pinned,
                        HomeFocus::Menu | HomeFocus::Pinned => HomeFocus::Menu,
                    };
                    return true;
                }
                false
            }
            Key::Right if plain_or_shift && self.query.text.is_empty() => {
                match self.mode {
                    ViewMode::Home => match self.home_focus {
                        HomeFocus::Menu => {
                            if let Some(row) = self.tree_rows.get(self.tree_selected)
                                && row.is_folder
                                && !row.disabled
                            {
                                let item_id = row.item_id.clone();
                                let target = row.target.clone();
                                self.enter_menu_folder(&target, &item_id, Some(tx));
                            } else if !self.pinned_tiles.is_empty() {
                                self.home_focus = HomeFocus::Pinned;
                            }
                            return true;
                        }
                        HomeFocus::Pinned => {
                            if self.pinned_cols() > 1
                                && !self.pinned_tiles.is_empty()
                                && self.pinned_selected + 1 < self.pinned_tiles.len()
                            {
                                self.pinned_selected += 1;
                                let key = pinned_tile_key(
                                    &self.pinned_tiles[self.pinned_selected].item_id,
                                );
                                tx.scroll_into_view_in(PINNED_VIEWPORT_KEY, key);
                            }
                            return true;
                        }
                    },
                    ViewMode::Browse { .. } => {
                        if let Some(row) = self.browse_rows.get(self.browse_selected)
                            && !row.disabled
                            && matches!(row.kind, MenuKind::Menu | MenuKind::Link)
                        {
                            self.activate_browse_index(self.browse_selected, tx);
                            return true;
                        }
                    }
                }
                false
            }
            Key::Left if plain_or_shift && self.query.text.is_empty() => {
                match self.mode {
                    ViewMode::Home => {
                        if self.home_focus == HomeFocus::Pinned {
                            let cols = self.pinned_cols();
                            if self.pinned_selected.is_multiple_of(cols) {
                                self.home_focus = HomeFocus::Menu;
                            } else {
                                self.pinned_selected -= 1;
                                if let Some(tile) = self.pinned_tiles.get(self.pinned_selected) {
                                    tx.scroll_into_view_in(
                                        PINNED_VIEWPORT_KEY,
                                        pinned_tile_key(&tile.item_id),
                                    );
                                }
                            }
                            return true;
                        }
                        if self.leave_menu_folder(Some(tx)) {
                            return true;
                        }
                    }
                    ViewMode::Browse { .. } => {
                        self.go_back_or_dismiss(tx);
                        return true;
                    }
                }
                false
            }
            Key::Down if plain_or_shift => {
                self.step_selection(1, tx);
                true
            }
            Key::Up if plain_or_shift => {
                self.step_selection(-1, tx);
                true
            }
            Key::Enter if plain_or_shift => {
                if !tx.key_repeat() {
                    let mode = LaunchMode::from_shift(mods.shift || tx.mods().shift);
                    self.activate_selected_with_mode(mode, tx);
                }
                true
            }
            Key::Backspace if plain_or_shift && self.query.text.is_empty() => {
                if !tx.key_repeat() {
                    self.go_back_or_dismiss(tx);
                }
                true
            }
            _ => false,
        }
    }
}

/// Maps a Start Menu item ID or shell command to an in-process RuneShell modal `(modal_id, args_json)`
/// request so Omarchy Theme and Background pickers open with zero shell-fork overhead.
#[must_use]
pub fn modal_request_for_action(
    item_id: &str,
    command: Option<&str>,
) -> Option<(&'static str, String)> {
    // Synthetic internal keys (`__recent__.file.*`, `__window__.*`, `__power__.*`) never map to
    // picker modals, even if a recent file path or window title mentions a picker binary name.
    if item_id.starts_with("__") {
        return None;
    }

    match item_id {
        "appearance.theme" => return Some(("omarchy.theme-picker", "{}".to_owned())),
        "appearance.background" => return Some(("omarchy.background-picker", "{}".to_owned())),
        "trigger.reminder.set" => return Some(("runeshell.reminders", "{}".to_owned())),
        "trigger.clipboard-history" => return Some(("runeshell.clipboard", "{}".to_owned())),
        "trigger.emoji" => return Some(("runeshell.emojis", "{}".to_owned())),
        _ => {}
    }

    if let Some(cmd) = command {
        let exe = command_executable_basename(cmd);
        if exe == Some("omarchy-shell")
            && let Some((target, rest)) = omarchy_shell_opening_target(cmd)
        {
            match target {
                "omarchy.image-picker" => {
                    let compact: String = rest
                        .chars()
                        .filter(|c| !c.is_whitespace() && *c != '\\')
                        .collect();
                    if compact.contains("\"source\":\"themes\"") {
                        return Some(("omarchy.theme-picker", "{}".to_owned()));
                    }
                    if compact.contains("\"source\":\"backgrounds\"") {
                        return Some(("omarchy.background-picker", "{}".to_owned()));
                    }
                }
                "omarchy.clipboard" | "runeshell.clipboard" => {
                    return Some(("runeshell.clipboard", "{}".to_owned()));
                }
                "omarchy.emojis" | "runeshell.emojis" => {
                    return Some(("runeshell.emojis", "{}".to_owned()));
                }
                "omarchy.reminders" | "runeshell.reminders" => {
                    return Some(("runeshell.reminders", "{}".to_owned()));
                }
                _ => {}
            }
        }
        if exe == Some("omarchy-theme-switcher") {
            return Some(("omarchy.theme-picker", "{}".to_owned()));
        }
        if exe == Some("omarchy-theme-bg-switcher") {
            return Some(("omarchy.background-picker", "{}".to_owned()));
        }
        if exe == Some("omarchy-menu-emoji") {
            return Some(("runeshell.emojis", "{}".to_owned()));
        }
        if exe == Some("omarchy-reminder")
            && cmd.split_whitespace().any(|tok| {
                matches!(
                    tok.trim_matches(|c| matches!(c, '\'' | '"')),
                    "-i" | "--interactive"
                )
            })
        {
            return Some(("runeshell.reminders", "{}".to_owned()));
        }
    }

    None
}

fn modal_fallback_item_id(modal_id: &str) -> Option<&'static str> {
    match modal_id {
        "runeshell.reminders" => Some("trigger.reminder.set"),
        "omarchy.theme-picker" => Some("appearance.theme"),
        "omarchy.background-picker" => Some("appearance.background"),
        "runeshell.clipboard" => Some("trigger.clipboard-history"),
        "runeshell.emojis" => Some("trigger.emoji"),
        "runeshell.keybindings" => Some("learn.keybindings"),
        _ => None,
    }
}

/// For an `omarchy-shell` command, extracts `(target_id, trailing_payload)` when invoked with an
/// explicit opening verb (`summon`, `toggle`, or `open`), e.g.:
/// - `omarchy-shell shell summon omarchy.image-picker '{"source":"themes"}'`
/// - `omarchy-shell shell toggle omarchy.clipboard`
/// - `omarchy-shell open runeshell.reminders`
///
/// Rejects non-opening verbs (`dismiss`, `hide`, `close`, `call`, `clear`, etc.).
fn omarchy_shell_opening_target(cmd: &str) -> Option<(&str, &str)> {
    let mut rest = cmd;
    let mut after_exe: Option<&str> = None;
    while let Some((tok, next_rest)) = next_shell_token(rest) {
        let base = tok.rsplit('/').next().unwrap_or(tok);
        if base == "omarchy-shell" {
            after_exe = Some(next_rest);
            break;
        }
        rest = next_rest;
    }
    let mut rest = after_exe?;
    let (mut verb, next_rest) = next_shell_token(rest)?;
    rest = next_rest;
    if verb == "shell" {
        let (next_verb, after_verb) = next_shell_token(rest)?;
        verb = next_verb;
        rest = after_verb;
    }
    if !matches!(verb, "summon" | "toggle" | "open") {
        return None;
    }
    let (target, trailing) = next_shell_token(rest)?;
    Some((target, trailing))
}

fn next_shell_token(input: &str) -> Option<(&str, &str)> {
    let trimmed = input.trim_start();
    if trimmed.is_empty() {
        return None;
    }
    let token_len = trimmed.find(char::is_whitespace).unwrap_or(trimmed.len());
    let raw_tok = &trimmed[..token_len];
    let after = &trimmed[token_len..];
    let tok = raw_tok.trim_matches(|c| matches!(c, '\'' | '"'));
    Some((tok, after))
}

/// Extracts the basename of the primary executable invoked by `cmd`, skipping leading shell
/// environment assignments and launcher wrappers (`uwsm-app --`, `env`, `setsid`, `nohup`, `exec`)
/// so file arguments passed to `xdg-open` or editors are never mistaken for the executable.
fn command_executable_basename(cmd: &str) -> Option<&str> {
    let mut iter = cmd.split_whitespace().peekable();
    while let Some(raw_tok) = iter.next() {
        let tok = raw_tok.trim_matches(|c| matches!(c, '\'' | '"'));
        if tok.is_empty() {
            continue;
        }
        if !tok.starts_with('=') && tok.contains('=') && !tok.contains('/') {
            continue;
        }
        let base = tok.rsplit('/').next().unwrap_or(tok);
        match base {
            "env" => {
                while let Some(next_raw) = iter.peek() {
                    let next = next_raw.trim_matches(|c| matches!(c, '\'' | '"'));
                    if next == "--" {
                        iter.next();
                        break;
                    }
                    if next.starts_with('-') || (next.contains('=') && !next.contains('/')) {
                        iter.next();
                    } else {
                        break;
                    }
                }
            }
            "uwsm-app" | "setsid" | "nohup" | "exec" => {
                while let Some(next_raw) = iter.peek() {
                    let next = next_raw.trim_matches(|c| matches!(c, '\'' | '"'));
                    if next == "--" {
                        iter.next();
                        break;
                    }
                    if next.starts_with('-') {
                        iter.next();
                    } else {
                        break;
                    }
                }
            }
            _ => return Some(base),
        }
    }
    None
}

/// Maps `Alt+1`..`Alt+9` to slots `0..=8` and `Alt+0` to slot `9`.
#[must_use]
pub const fn alt_digit_to_pin_index(ch: char) -> Option<usize> {
    match ch {
        '1'..='9' => Some((ch as u8 - b'1') as usize),
        '0' => Some(9),
        _ => None,
    }
}

/// Maps physical top-row digit keys `Digit1`..`Digit9` to `0..=8` and `Digit0` to `9`.
#[must_use]
pub const fn physical_digit_to_pin_index(code: PhysicalKeyCode) -> Option<usize> {
    match code {
        PhysicalKeyCode::Digit1 => Some(0),
        PhysicalKeyCode::Digit2 => Some(1),
        PhysicalKeyCode::Digit3 => Some(2),
        PhysicalKeyCode::Digit4 => Some(3),
        PhysicalKeyCode::Digit5 => Some(4),
        PhysicalKeyCode::Digit6 => Some(5),
        PhysicalKeyCode::Digit7 => Some(6),
        PhysicalKeyCode::Digit8 => Some(7),
        PhysicalKeyCode::Digit9 => Some(8),
        PhysicalKeyCode::Digit0 => Some(9),
        _ => None,
    }
}

fn step_grid_vertical(current: usize, len: usize, cols: usize, delta: isize) -> usize {
    if len == 0 || cols == 0 {
        return 0;
    }
    if delta < 0 {
        if current >= cols {
            current - cols
        } else {
            let col = current % cols;
            let last_row = (len - 1) / cols;
            let candidate = last_row * cols + col;
            if candidate < len {
                candidate
            } else {
                candidate.saturating_sub(cols).min(len - 1)
            }
        }
    } else if current + cols < len {
        current + cols
    } else {
        let col = current % cols;
        col.min(len - 1)
    }
}

fn wrap_step(current: usize, len: usize, delta: isize) -> usize {
    if len == 0 {
        return 0;
    }
    if delta < 0 {
        (current + len - 1) % len
    } else {
        (current + 1) % len
    }
}

fn next_enabled(
    current: usize,
    len: usize,
    delta: isize,
    enabled: impl Fn(usize) -> bool,
) -> usize {
    if len == 0 {
        return 0;
    }
    let mut idx = wrap_step(current, len, delta);
    for _ in 0..len {
        if enabled(idx) {
            return idx;
        }
        idx = wrap_step(idx, len, delta);
    }
    current.min(len - 1)
}

/// Canonical launch-feedback key for a recent file across both the Recent folder and search.
#[must_use]
pub fn recent_file_launch_key(path: &Path) -> String {
    format!("{RECENT_FOLDER_ID}.file.{}", path.to_string_lossy())
}

/// Canonical launch-feedback key for an open window search result.
#[must_use]
pub fn window_launch_key(address: &str) -> String {
    format!("__window__.{address}")
}

/// Stable Rune element key for a rendered Omarchy tree row by its unique `item_id`.
#[must_use]
pub fn tree_row_key(item_id: &str) -> String {
    format!("startmenu-tree-{item_id}")
}

/// Stable Rune element key for a rendered pinned tile by its unique `item_id`.
#[must_use]
pub fn pinned_tile_key(item_id: &str) -> String {
    format!("startmenu-pin-{item_id}")
}

/// Stable Rune element key for a rendered search/browse row at `index`.
#[must_use]
pub fn row_element_key(index: usize) -> String {
    format!("startmenu-row-{index}")
}

/// Rune `poll` callback draining background guard, app, recent, and window events.
pub fn poll(state: &mut MenuState, clock: f64, tx: &mut Tx) -> bool {
    if state.close_on_shift_release && !tx.mods().shift {
        state.dismiss(tx);
        return true;
    }
    let flash_expired = state.expire_launch_flash(clock, tx);
    let bg_changed = state.drain_background(tx);
    flash_expired || bg_changed
}

/// Rune `on_key` fallback handler.
pub fn on_key(state: &mut MenuState, ev: &KeyEvent, tx: &mut Tx) -> bool {
    state.handle_key(ev, tx)
}

/// Rune `on_modifiers` handler for preview/windowed runs.
pub fn on_modifiers(state: &mut MenuState, mods: Mods, tx: &mut Tx) {
    state.handle_modifiers(mods, tx);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn fixture_state() -> (tempfile::TempDir, MenuState) {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = OmarchyPaths {
            omarchy_root: dir.path().to_path_buf(),
            default_menu: dir.path().join("missing-menu.jsonc"),
            user_menu: dir.path().join("missing-user.jsonc"),
            language_file: dir.path().join("missing-lang"),
            pins_file: dir.path().join("pins.toml"),
            recent_xbel: dir.path().join("missing-recent.xbel"),
        };

        let entries = jsonc::parse_menu_jsonc(
            r#"{
                "apps": { "icon": "a", "label": "Apps", "provider": "apps", "action": "omarchy-shell omarchy.dock apps" },
                "learn": { "icon": "l", "label": "Learn" },
                "learn.omarchy": { "icon": "o", "label": "Omarchy", "action": "omarchy-launch-webapp 'https://omarchy.org/manual/'" },
                "appearance": { "icon": "p", "label": "Appearance" },
                "appearance.theme": { "icon": "t", "label": "Theme", "action": "omarchy-theme" },
                "appearance.top-bar": { "icon": "b", "label": "Menu Bar" },
                "appearance.top-bar.hide": { "icon": "h", "label": "Hide Bar", "action": "omarchy-toggle-bar" },
                "about": { "icon": "i", "label": "About", "action": "omarchy-launch-tui fastfetch" }
            }"#,
        )
        .expect("parse fixture jsonc");
        let mut tree = jsonc::merge_menu_sources(&entries, &[], None);
        jsonc::merge_app_rows(
            &mut tree,
            vec![MenuItem {
                id: "apps.strata".to_owned(),
                parent: "apps".to_owned(),
                kind: MenuKind::App,
                app_id: "io.github.lgse.Strata".to_owned(),
                label: "Strata".to_owned(),
                action: "uwsm-app -- strata".to_owned(),
                ..MenuItem::default()
            }],
        );

        let (bg_tx, bg_rx) = mpsc::channel();
        let look = Look::from_theme(&startmenu_style::OmarchyTheme::fallback_dark());
        let power_actions = system::footer_power_actions(&tree);
        let mut state = MenuState {
            paths,
            look,
            tree,
            guards: GuardResults::default(),
            pins: PinStore::default(),
            session: SessionInfo {
                username: "alice".to_owned(),
                hostname: "workstation".to_owned(),
                distro: "Omarchy".to_owned(),
                initial: "A".to_owned(),
            },
            power_actions,
            mode: ViewMode::Home,
            home_focus: HomeFocus::Menu,
            active_menu: "root".to_owned(),
            nav_stack: Vec::new(),
            query: TextEdit::new(""),
            menu_folder: "root".to_owned(),
            menu_stack: Vec::new(),
            tree_rows: Vec::new(),
            tree_selected: 0,
            pinned_tiles: Vec::new(),
            pinned_selected: 0,
            recent_files: vec![RecentFile {
                path: PathBuf::from("/home/alice/work/values-prod.yaml"),
                name: "values-prod.yaml".to_owned(),
                parent_display: "~/work".to_owned(),
                is_dir: false,
                modified_unix: 100,
                relative_time: "yesterday".to_owned(),
            }],
            open_windows: vec![OpenWindow {
                address: "0xabc".to_owned(),
                title: "values-prod.yaml - Neovim".to_owned(),
                class: "com.mitchellh.ghostty".to_owned(),
                workspace: "2".to_owned(),
            }],
            browse_rows: Vec::new(),
            browse_selected: 0,
            search_entries: Vec::new(),
            search_selected: 0,
            context_menu: None,
            last_pointer_pos: None,
            close_on_shift_release: false,
            launched_counts: HashMap::new(),
            launched_total: 0,
            last_launched_label: None,
            launch_flash: None,
            host: None,
            top_inset: DEFAULT_TOP_INSET,
            status_hint: None,
            menu_bar: ScrollBar::always(),
            pinned_bar: ScrollBar::always(),
            list_bar: ScrollBar::always(),
            settings_window: Arc::new(Mutex::new(None)),
            active_route_key: Some("builtin:root".to_owned()),
            active_route_slot: None,
            route_tree_slot: None,
            theme_snapshot: None,
            theme_watcher_started: false,
            external_windows_sync: false,
            watcher_stop: Arc::new(AtomicBool::new(false)),
            providers_loaded: HashSet::from(["apps".to_owned()]),
            bg_tx,
            bg_rx,
        };
        state.rebuild_all();
        (dir, state)
    }

    #[test]
    fn steps_into_folders_displaying_only_their_contents_and_steps_out_with_left() {
        let (_dir, mut state) = fixture_state();

        // Root entries: Learn, Appearance, About, plus Recent folder.
        let root_ids: Vec<&str> = state.tree_rows.iter().map(|r| r.item_id.as_str()).collect();
        assert_eq!(
            root_ids,
            vec!["learn", "appearance", "about", RECENT_FOLDER_ID]
        );
        assert!(state.tree_rows[0].is_folder);
        assert_eq!(state.tree_rows[0].child_count, 1);
        assert!(!state.tree_rows[2].is_folder);
        assert_eq!(state.tree_rows[2].badge, AppBadge::Tui);
        assert!(matches!(
            state.tree_rows[3].row_kind,
            TreeRowKind::RecentFolder
        ));
        assert_eq!(state.tree_rows[3].child_count, 1);

        // Stepping into `appearance` shows ONLY its direct children (no root siblings).
        state.enter_menu_folder("appearance", "appearance", None);
        assert_eq!(state.menu_folder, "appearance");
        assert_eq!(state.menu_folder_title(), "Appearance");
        let appearance_ids: Vec<&str> =
            state.tree_rows.iter().map(|r| r.item_id.as_str()).collect();
        assert_eq!(
            appearance_ids,
            vec!["appearance.theme", "appearance.top-bar"]
        );

        // Stepping into nested `appearance.top-bar` shows ONLY its contents.
        state.enter_menu_folder("appearance.top-bar", "appearance.top-bar", None);
        assert_eq!(state.menu_folder, "appearance.top-bar");
        assert_eq!(state.menu_folder_title(), "Menu Bar");
        let topbar_ids: Vec<&str> = state.tree_rows.iter().map(|r| r.item_id.as_str()).collect();
        assert_eq!(topbar_ids, vec!["appearance.top-bar.hide"]);

        // Stepping back out returns to `appearance` with `appearance.top-bar` re-selected.
        assert!(state.leave_menu_folder(None));
        assert_eq!(state.menu_folder, "appearance");
        assert_eq!(
            state.tree_rows[state.tree_selected].item_id,
            "appearance.top-bar"
        );

        // Stepping back out again returns to `root` with `appearance` re-selected.
        assert!(state.leave_menu_folder(None));
        assert_eq!(state.menu_folder, "root");
        assert_eq!(state.tree_rows[state.tree_selected].item_id, "appearance");
        assert!(!state.leave_menu_folder(None));

        // Stepping into `Recent` shows ONLY recent files + Open in Files.
        state.enter_menu_folder(RECENT_FOLDER_ID, RECENT_FOLDER_ID, None);
        assert_eq!(state.menu_folder_title(), "Recent");
        assert_eq!(state.tree_rows.len(), 2);
        assert!(matches!(
            &state.tree_rows[0].row_kind,
            TreeRowKind::RecentFile(f) if f.name == "values-prod.yaml"
        ));
        assert!(matches!(
            state.tree_rows[1].row_kind,
            TreeRowKind::RecentOpenFiles
        ));
    }

    #[test]
    fn pinned_grid_maps_top_10_to_alt_1_through_0_and_scrolls_past_visible_rows() {
        let (_dir, mut state) = fixture_state();

        // Optional pins start empty when no pins.toml exists.
        assert!(state.pinned_tiles.is_empty());

        // Populate 20 desktop apps (more than 3x4 = 12) and pin them all.
        let extra_apps: Vec<MenuItem> = (0..20)
            .map(|i| MenuItem {
                id: format!("apps.tool-{i:03}"),
                parent: "apps".to_owned(),
                kind: MenuKind::App,
                app_id: format!("tool-{i:03}"),
                label: format!("Tool {i:03}"),
                action: format!("uwsm-app -- tool-{i:03}"),
                ..MenuItem::default()
            })
            .collect();
        jsonc::merge_app_rows(&mut state.tree, extra_apps);

        // Pin `learn` first (slot 0 -> Alt+1) and `appearance` tenth (slot 9 -> Alt+0)
        // so we can verify Alt+1 and Alt+0 open the corresponding routes without spawning processes.
        assert!(state.pin_item("learn"));
        for i in 0..8 {
            assert!(state.pin_item(&format!("apps.tool-{i:03}")));
        }
        assert!(state.pin_item("appearance"));
        for i in 8..20 {
            assert!(state.pin_item(&format!("apps.tool-{i:03}")));
        }

        assert_eq!(state.pinned_tiles.len(), 22);
        let shortcuts: Vec<Option<&str>> = state
            .pinned_tiles
            .iter()
            .take(12)
            .map(|t| t.shortcut)
            .collect();
        assert_eq!(
            shortcuts,
            vec![
                Some("1"),
                Some("2"),
                Some("3"),
                Some("4"),
                Some("5"),
                Some("6"),
                Some("7"),
                Some("8"),
                Some("9"),
                Some("0"),
                None,
                None,
            ]
        );

        let mut rt = rune::Runtime::new(
            state,
            crate::view::view,
            (
                crate::view::PANEL_WIDTH + 32.0,
                crate::view::PANEL_HEIGHT + 32.0,
            ),
            rune::Env::new(false, 1.0),
        );
        rt.frame(1.0 / 60.0);

        // Verify 3 columns × 4 rows fit inside the pinned viewport and row 5+ scrolls.
        let rect_by_key = |rt: &rune::Runtime<MenuState>, key: &str| {
            rt.elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some(key))
                .map(|e| e.rect)
        };
        let tile_rect =
            |rt: &rune::Runtime<MenuState>, id: &str| rect_by_key(rt, &pinned_tile_key(id));
        let viewport = rect_by_key(&rt, PINNED_VIEWPORT_KEY).expect("pinned viewport");
        let r0 = tile_rect(&rt, "learn").expect("slot 0 tile");
        let r2 = tile_rect(&rt, "apps.tool-001").expect("slot 2 tile");
        let r3 = tile_rect(&rt, "apps.tool-002").expect("slot 3 tile");
        let r11 = tile_rect(&rt, "apps.tool-009").expect("slot 11 (row 4 col 3) tile");
        let r12 = tile_rect(&rt, "apps.tool-010").expect("slot 12 (row 5 col 1) tile");
        assert!(
            (r0[1] - r2[1]).abs() < 0.5,
            "tiles 0 and 2 should share row 0: r0={r0:?}, r2={r2:?}"
        );
        assert!(
            r2[0] + r2[2] <= viewport[0] + viewport[2] + 0.5,
            "3rd column must fit inside pinned viewport: r2={r2:?}, viewport={viewport:?}"
        );
        assert!(
            r3[1] > r0[1] + 100.0 && (r3[0] - r0[0]).abs() < 0.5,
            "tile 3 should wrap to column 0 of row 1: r0={r0:?}, r3={r3:?}"
        );
        assert!(
            r11[1] + r11[3] <= viewport[1] + viewport[3] + 0.5,
            "4th row (slot 11) should fit inside pinned viewport: r11={r11:?}, viewport={viewport:?}"
        );
        assert!(
            r12[1] + r12[3] > viewport[1] + viewport[3],
            "5th row (slot 12) should overflow into scrollable area: r12={r12:?}, viewport={viewport:?}"
        );

        // Verify Alt+0 triggers slot 9 (`appearance`) -> switches to Browse { route: "appearance" }.
        let alt0 = KeyEvent {
            key: Key::Text("0".to_owned()),
            mods: rune::Mods {
                alt: true,
                ..rune::Mods::default()
            },
        };
        rt.update(|s, tx| {
            assert!(s.handle_key(&alt0, tx));
        });
        assert_eq!(
            rt.state.mode,
            ViewMode::Browse {
                route: "appearance".to_owned()
            }
        );

        // Return home and verify Alt+1 triggers slot 0 (`learn`).
        rt.update(|s, tx| s.return_home(tx));
        let alt1 = KeyEvent {
            key: Key::Text("1".to_owned()),
            mods: rune::Mods {
                alt: true,
                ..rune::Mods::default()
            },
        };
        rt.update(|s, tx| {
            assert!(s.handle_key(&alt1, tx));
        });
        assert_eq!(
            rt.state.mode,
            ViewMode::Browse {
                route: "learn".to_owned()
            }
        );
    }

    #[test]
    fn right_click_context_menu_pins_reorders_and_unpins_items() {
        let (_dir, state) = fixture_state();
        let mut rt = rune::Runtime::new(
            state,
            crate::view::view,
            (
                crate::view::PANEL_WIDTH + 32.0,
                crate::view::PANEL_HEIGHT + 32.0,
            ),
            rune::Env::new(false, 1.0),
        );
        rt.frame(1.0 / 60.0);

        let rect_by_key = |rt: &rune::Runtime<MenuState>, key: &str| {
            rt.elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some(key))
                .map(|e| e.rect)
        };

        // End-to-end pointer right-click on `about` row in the left tree opens the context menu.
        let about_rect = rect_by_key(&rt, &tree_row_key("about")).expect("about row rect");
        let about_cx = about_rect[0] + about_rect[2] * 0.5;
        let about_cy = about_rect[1] + about_rect[3] * 0.5;
        rt.secondary_down(about_cx, about_cy);
        rt.secondary_up(about_cx, about_cy);
        rt.frame(1.0 / 60.0);

        let pin_btn = rect_by_key(&rt, "ctx-pin").expect("expected 'Pin to Start Menu' item");
        let pin_cx = pin_btn[0] + pin_btn[2] * 0.5;
        let pin_cy = pin_btn[1] + pin_btn[3] * 0.5;
        rt.pointer_down(pin_cx, pin_cy);
        rt.pointer_up(pin_cx, pin_cy);
        rt.frame(1.0 / 60.0);

        assert!(rt.state.context_menu.is_none());
        assert_eq!(rt.state.pinned_tiles.len(), 1);
        assert_eq!(rt.state.pinned_tiles[0].item_id, "about");

        // Pin a second item (`apps.strata`) and verify reordering puts it in Alt+1 (slot 0).
        rt.update(|s, _tx| {
            assert!(s.pin_item("apps.strata"));
            assert!(s.move_pin_earlier("apps.strata"));
        });
        assert_eq!(rt.state.pinned_tiles.len(), 2);
        assert_eq!(rt.state.pinned_tiles[0].item_id, "apps.strata");
        assert_eq!(rt.state.pinned_tiles[0].shortcut, Some("1"));
        for _ in 0..45 {
            rt.frame(1.0 / 60.0);
        }

        // End-to-end pointer right-click on the pinned `apps.strata` tile opens the tile menu,
        // and clicking `ctx-unpin` removes it and persists to disk.
        let strata_rect =
            rect_by_key(&rt, &pinned_tile_key("apps.strata")).expect("pinned strata tile");
        let about_tile_rect =
            rect_by_key(&rt, &pinned_tile_key("about")).expect("pinned about tile");
        let tile_cx = strata_rect[0] + strata_rect[2] * 0.5;
        let tile_cy = strata_rect[1] + strata_rect[3] * 0.5;
        rt.secondary_down(tile_cx, tile_cy);
        rt.secondary_up(tile_cx, tile_cy);
        rt.frame(1.0 / 60.0);

        assert_eq!(
            rt.state.context_menu.as_ref().map(|c| c.item_id.as_str()),
            Some("apps.strata"),
            "strata_rect={strata_rect:?}, about_tile_rect={about_tile_rect:?}, ctx={:?}",
            rt.state.context_menu
        );

        assert!(rect_by_key(&rt, "ctx-move-earlier").is_some());
        assert!(rect_by_key(&rt, "ctx-move-later").is_some());
        let unpin_btn = rect_by_key(&rt, "ctx-unpin").expect("expected 'Unpin' item");
        let unpin_cx = unpin_btn[0] + unpin_btn[2] * 0.5;
        let unpin_cy = unpin_btn[1] + unpin_btn[3] * 0.5;
        rt.pointer_down(unpin_cx, unpin_cy);
        rt.pointer_up(unpin_cx, unpin_cy);
        rt.frame(1.0 / 60.0);

        assert!(rt.state.context_menu.is_none());
        assert_eq!(rt.state.pinned_tiles.len(), 1);
        let reloaded = PinStore::load(&rt.state.paths.pins_file).expect("reload pins");
        assert_eq!(reloaded.ids(), vec!["about".to_owned()]);
    }

    #[test]
    fn pinned_list_layout_renders_vertical_rows_and_uses_single_column_navigation() {
        let (_dir, mut state) = fixture_state();
        state.pin_item("learn");
        state.pin_item("appearance");
        state.pin_item("about");
        state.apply_settings(LauncherSettings {
            pinned_layout: PinnedLayout::List,
            ..LauncherSettings::default()
        });

        let mut rt = rune::Runtime::new(
            state,
            crate::view::view,
            (
                crate::view::PANEL_WIDTH + 32.0,
                crate::view::PANEL_HEIGHT + 32.0,
            ),
            rune::Env::new(false, 1.0),
        );
        rt.frame(1.0 / 60.0);

        let rect_by_key = |rt: &rune::Runtime<MenuState>, key: &str| {
            rt.elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some(key))
                .map(|e| e.rect)
        };
        let r0 = rect_by_key(&rt, &pinned_tile_key("learn")).expect("row 0");
        let r1 = rect_by_key(&rt, &pinned_tile_key("appearance")).expect("row 1");
        let r2 = rect_by_key(&rt, &pinned_tile_key("about")).expect("row 2");

        // All rows stack vertically in a single full-width column.
        assert!((r0[0] - r1[0]).abs() < 0.5 && (r1[0] - r2[0]).abs() < 0.5);
        assert!(r0[2] > 300.0, "list row should span column width: {r0:?}");
        assert!(r1[1] > r0[1] && r2[1] > r1[1]);

        // Tab into Pinned list, Down steps by 1, Left immediately returns to Menu.
        let tab = KeyEvent {
            key: Key::Tab,
            mods: rune::Mods::default(),
        };
        let down = KeyEvent {
            key: Key::Down,
            mods: rune::Mods::default(),
        };
        let left = KeyEvent {
            key: Key::Left,
            mods: rune::Mods::default(),
        };
        rt.update(|s, tx| {
            assert!(s.handle_key(&tab, tx));
            assert_eq!(s.home_focus, HomeFocus::Pinned);
            assert_eq!(s.pinned_selected, 0);
            assert!(s.handle_key(&down, tx));
            assert_eq!(s.pinned_selected, 1);
            assert!(s.handle_key(&left, tx));
            assert_eq!(s.home_focus, HomeFocus::Menu);
        });
    }

    #[test]
    fn omacast_layout_renders_wider_centered_dialog_with_four_pinned_columns() {
        let (_dir, mut state) = fixture_state();
        let extra_apps: Vec<MenuItem> = (1..=12)
            .map(|n| MenuItem {
                id: format!("apps.tool-{n:03}"),
                parent: "apps".to_owned(),
                kind: MenuKind::App,
                app_id: format!("org.example.Tool{n:03}"),
                label: format!("Tool {n:02}"),
                action: format!("tool-{n:03}"),
                ..MenuItem::default()
            })
            .collect();
        jsonc::merge_app_rows(&mut state.tree, extra_apps);
        state.pin_item("learn");
        state.pin_item("about");
        for n in 1..=11 {
            state.pin_item(&format!("apps.tool-{n:03}"));
        }
        state.apply_settings(LauncherSettings {
            launcher_layout: LauncherLayout::Omacast,
            ..LauncherSettings::default()
        });

        let viewport_w = 1920.0;
        let viewport_h = 1080.0;
        let mut rt = rune::Runtime::new(
            state,
            crate::view::view,
            (viewport_w, viewport_h),
            rune::Env::new(false, 1.0),
        );
        rt.frame(1.0 / 60.0);

        let rect_by_key = |rt: &rune::Runtime<MenuState>, key: &str| {
            rt.elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some(key))
                .map(|e| e.rect)
        };

        let panel = rect_by_key(&rt, "startmenu-panel").expect("panel rect");
        assert!(
            (panel[2] - crate::view::OMACAST_PANEL_WIDTH).abs() < 0.5
                && (panel[3] - crate::view::OMACAST_PANEL_HEIGHT).abs() < 0.5,
            "expected Omacast panel dimensions, got {panel:?}"
        );
        assert!(
            ((panel[0] + panel[2] * 0.5) - viewport_w * 0.5).abs() < 1.0
                && ((panel[1] + panel[3] * 0.5) - viewport_h * 0.5).abs() < 1.0,
            "Omacast dialog should be centered in viewport: panel={panel:?}"
        );
        assert!(
            rect_by_key(&rt, "startmenu-search-box").is_none(),
            "Omacast mode should use flush command header instead of boxed search input"
        );

        let pinned_vp = rect_by_key(&rt, PINNED_VIEWPORT_KEY).expect("pinned viewport");
        let r0 = rect_by_key(&rt, &pinned_tile_key("learn")).expect("slot 0");
        let r3 = rect_by_key(&rt, &pinned_tile_key("apps.tool-002")).expect("slot 3 (col 4)");
        let r4 = rect_by_key(&rt, &pinned_tile_key("apps.tool-003")).expect("slot 4 (row 2 col 1)");
        let r11 =
            rect_by_key(&rt, &pinned_tile_key("apps.tool-010")).expect("slot 11 (row 3 col 4)");
        let r12 =
            rect_by_key(&rt, &pinned_tile_key("apps.tool-011")).expect("slot 12 (row 4 col 1)");

        assert!(
            (r0[1] - r3[1]).abs() < 0.5,
            "tiles 0 and 3 should share row 0 in 4-column Omacast grid: r0={r0:?}, r3={r3:?}"
        );
        assert!(
            r3[0] + r3[2] <= pinned_vp[0] + pinned_vp[2] + 0.5,
            "4th column must fit inside pinned viewport: r3={r3:?}, vp={pinned_vp:?}"
        );
        assert!(
            r4[1] > r0[1] + 100.0 && (r4[0] - r0[0]).abs() < 0.5,
            "tile 4 should wrap to column 0 of row 1: r0={r0:?}, r4={r4:?}"
        );
        assert!(
            r11[1] + r11[3] <= pinned_vp[1] + pinned_vp[3] + 0.5,
            "3rd row (slot 11) should fit inside Omacast pinned viewport: r11={r11:?}, vp={pinned_vp:?}"
        );
        assert!(
            r12[1] + r12[3] > pinned_vp[1] + pinned_vp[3],
            "4th row (slot 12) should overflow into scrollable area: r12={r12:?}, vp={pinned_vp:?}"
        );

        // Verify 4-column keyboard navigation (Down steps by 4, Left from col 0 returns to Menu).
        let tab = KeyEvent {
            key: Key::Tab,
            mods: rune::Mods::default(),
        };
        let down = KeyEvent {
            key: Key::Down,
            mods: rune::Mods::default(),
        };
        let left = KeyEvent {
            key: Key::Left,
            mods: rune::Mods::default(),
        };
        rt.update(|s, tx| {
            assert!(s.handle_key(&tab, tx));
            assert_eq!(s.home_focus, HomeFocus::Pinned);
            assert_eq!(s.pinned_selected, 0);
            assert!(s.handle_key(&down, tx));
            assert_eq!(s.pinned_selected, 4);
            assert!(s.handle_key(&left, tx));
            assert_eq!(s.home_focus, HomeFocus::Menu);
        });
    }

    #[test]
    fn hyprland_gradient_border_renders_square_and_rounded_without_blocking_input() {
        let (_dir, mut state) = fixture_state();
        state.look.hyprland_border = Some(
            startmenu_style::HyprlandBorder::parse_gradient(
                "ff3ee0e8 ff27b2b9 ff108389 ff914208 ffc25c11 fff2751a 45deg",
                2.0,
            )
            .expect("parse gradient"),
        );

        let mut rt = rune::Runtime::new(
            state,
            crate::view::view,
            (
                crate::view::PANEL_WIDTH + 32.0,
                crate::view::PANEL_HEIGHT + 32.0,
            ),
            rune::Env::new(false, 1.0),
        );
        rt.frame(1.0 / 60.0);

        let rect_by_key = |rt: &rune::Runtime<MenuState>, key: &str| {
            rt.elements()
                .into_iter()
                .find(|e| !e.exiting && e.key.as_deref() == Some(key))
                .map(|e| e.rect)
        };

        let panel = rect_by_key(&rt, "startmenu-panel").expect("panel");
        let border = rect_by_key(&rt, "startmenu-hyprland-border").expect("hyprland border");
        let top = rect_by_key(&rt, "startmenu-hyprland-border-top").expect("top strip");
        let left = rect_by_key(&rt, "startmenu-hyprland-border-left").expect("left strip");
        assert!((border[2] - panel[2]).abs() < 0.5 && (border[3] - panel[3]).abs() < 0.5);
        assert!((top[3] - 2.0).abs() < 0.1, "top strip height: {top:?}");
        assert!((left[2] - 2.0).abs() < 0.1, "left strip width: {left:?}");

        // Pointer click passes through the inert border overlay onto `appearance` row.
        let app_row = rect_by_key(&rt, &tree_row_key("appearance")).expect("appearance row");
        let cx = app_row[0] + app_row[2] * 0.5;
        let cy = app_row[1] + app_row[3] * 0.5;
        rt.pointer_down(cx, cy);
        rt.pointer_up(cx, cy);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.menu_folder, "appearance");

        // Rounded corners switch cleanly to the Shape perimeter path (no square strips).
        rt.update(|s, _| {
            s.look.roundness = 1.0;
        });
        rt.frame(1.0 / 60.0);
        assert!(rect_by_key(&rt, "startmenu-hyprland-border").is_some());
        assert!(rect_by_key(&rt, "startmenu-hyprland-border-top").is_none());

        // Solid Hyprland border renders as a top-layer overlay spanning the entire panel (including footer).
        rt.update(|s, tx| {
            tx.instant();
            s.look.launcher_layout = LauncherLayout::Omacast;
            s.look.hyprland_border =
                startmenu_style::HyprlandBorder::parse_gradient("fff38d70 0deg", 1.0);
        });
        rt.frame(1.0 / 60.0);
        assert!(rect_by_key(&rt, "startmenu-hyprland-border").is_none());
        let omacast_panel = rect_by_key(&rt, "startmenu-panel").expect("omacast panel");
        let omacast_footer = rect_by_key(&rt, "startmenu-footer").expect("omacast footer");
        let solid_border = rect_by_key(&rt, "startmenu-panel-border").expect("solid border");
        assert!(
            (solid_border[0] - omacast_panel[0]).abs() < 0.5
                && (solid_border[1] - omacast_panel[1]).abs() < 0.5
                && (solid_border[2] - omacast_panel[2]).abs() < 0.5
                && (solid_border[3] - omacast_panel[3]).abs() < 0.5,
            "solid border overlay should cover full panel including footer: border={solid_border:?}, panel={omacast_panel:?}, footer={omacast_footer:?}"
        );
        assert!(
            solid_border[1] + solid_border[3] >= omacast_footer[1] + omacast_footer[3] - 0.5,
            "border must extend to the bottom of the footer: border={solid_border:?}, footer={omacast_footer:?}"
        );

        // Disabling Hyprland border falls back to the top-layer Strata border overlay.
        rt.update(|s, _| {
            s.look.hyprland_border = None;
        });
        rt.frame(1.0 / 60.0);
        assert!(rect_by_key(&rt, "startmenu-hyprland-border").is_none());
        assert!(rect_by_key(&rt, "startmenu-panel-border").is_some());

        // Disabling panel_border renders zero border around Start Menu.
        rt.update(|s, _| {
            s.apply_settings(LauncherSettings {
                panel_border: false,
                hyprland_border: true,
                menu_backdrop_dim: 0,
                ..LauncherSettings::default()
            });
        });
        rt.frame(1.0 / 60.0);
        assert!(!rt.state.look.panel_border);
        assert!(rt.state.look.hyprland_border.is_none());
        assert_eq!(rt.state.look.fill.panel_scrim.a, 0.0);
        assert!(rect_by_key(&rt, "startmenu-hyprland-border").is_none());
        assert!(rect_by_key(&rt, "startmenu-panel-border").is_none());
    }

    #[test]
    fn mouseover_moves_active_selection_and_enter_activates_hovered_item() {
        let (_dir, mut state) = fixture_state();
        state.pin_item("about");
        state.pin_item("appearance");

        let mut rt = rune::Runtime::new(
            state,
            crate::view::view,
            (
                crate::view::PANEL_WIDTH + 32.0,
                crate::view::PANEL_HEIGHT + 32.0,
            ),
            rune::Env::new(false, 1.0),
        );
        rt.frame(1.0 / 60.0);

        let rect_by_key = |rt: &rune::Runtime<MenuState>, key: &str| {
            rt.elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some(key))
                .map(|e| e.rect)
        };

        // Initially row 0 (`learn`) is selected in the left menu column.
        assert_eq!(rt.state.home_focus, HomeFocus::Menu);
        assert_eq!(rt.state.tree_selected, 0);

        // Moving pointer over `appearance` row (index 1) transfers active selection there.
        let app_row = rect_by_key(&rt, &tree_row_key("appearance")).expect("appearance row");
        rt.pointer_move(app_row[0] + app_row[2] * 0.5, app_row[1] + app_row[3] * 0.5);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.home_focus, HomeFocus::Menu);
        assert_eq!(rt.state.tree_selected, 1);

        // Pressing Enter now steps into `appearance` (the hovered row, not `learn`).
        let enter = KeyEvent {
            key: Key::Enter,
            mods: rune::Mods::default(),
        };
        rt.update(|s, tx| {
            assert!(s.handle_key(&enter, tx));
        });
        assert_eq!(rt.state.menu_folder, "appearance");
        rt.frame(1.0 / 60.0);

        // Moving pointer onto pinned `appearance` tile (slot 1) switches focus + selection to Pinned.
        let pin_tile =
            rect_by_key(&rt, &pinned_tile_key("appearance")).expect("pinned appearance tile");
        rt.pointer_move(
            pin_tile[0] + pin_tile[2] * 0.5,
            pin_tile[1] + pin_tile[3] * 0.5,
        );
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.home_focus, HomeFocus::Pinned);
        assert_eq!(rt.state.pinned_selected, 1);

        // Pressing Enter activates the hovered pinned tile (`appearance` -> Browse mode).
        rt.update(|s, tx| {
            assert!(s.handle_key(&enter, tx));
        });
        assert_eq!(
            rt.state.mode,
            ViewMode::Browse {
                route: "appearance".to_owned()
            }
        );
    }

    #[test]
    fn unified_search_returns_apps_windows_and_recent_files() {
        let (_dir, mut state) = fixture_state();
        state.query = TextEdit::new("values-prod");
        state.on_query_changed();
        assert!(state.is_searching());
        assert_eq!(state.search_entries.len(), 2);
        assert!(matches!(&state.search_entries[0], SearchEntry::Window(_)));
        assert!(matches!(
            &state.search_entries[1],
            SearchEntry::RecentFile(_)
        ));
    }

    #[test]
    fn headless_rune_runtime_renders_omarchy_folders_recent_pins_search_and_all_apps() {
        let (_dir, mut state) = fixture_state();
        state.pin_item("apps.strata");
        state.pin_item("about");
        state.recent_files.push(RecentFile {
            path: PathBuf::from("/home/alice/work/Q4-capacity-review.pdf"),
            name: "Q4-capacity-review.pdf".to_owned(),
            parent_display: "~/work".to_owned(),
            is_dir: false,
            modified_unix: 200,
            relative_time: "12 min ago".to_owned(),
        });
        state.recent_files.push(RecentFile {
            path: PathBuf::from("/home/alice/Pictures/rack-B7-cabling.jpg"),
            name: "rack-B7-cabling.jpg".to_owned(),
            parent_display: "~/Pictures".to_owned(),
            is_dir: false,
            modified_unix: 180,
            relative_time: "1h ago".to_owned(),
        });
        state.recent_files.push(RecentFile {
            path: PathBuf::from("/home/alice/notes/incident-2291-timeline.md"),
            name: "incident-2291-timeline.md".to_owned(),
            parent_display: "~/notes".to_owned(),
            is_dir: false,
            modified_unix: 90,
            relative_time: "Mon".to_owned(),
        });
        state.enter_menu_folder("appearance", "appearance", None);

        let mut rt = rune::Runtime::new(
            state,
            crate::view::view,
            (
                crate::view::PANEL_WIDTH + 32.0,
                crate::view::PANEL_HEIGHT + 32.0,
            ),
            rune::Env::new(false, 1.0),
        );
        rt.frame(1.0 / 60.0);

        // Recent folder view
        rt.update(|s, tx| {
            s.leave_menu_folder(Some(tx));
            s.enter_menu_folder(RECENT_FOLDER_ID, RECENT_FOLDER_ID, Some(tx));
        });
        rt.frame(1.0 / 60.0);

        // Search mode
        rt.update(|s, _| {
            s.query = TextEdit::new("values");
            s.on_query_changed();
        });
        rt.frame(1.0 / 60.0);

        // All apps browse mode
        rt.update(|s, tx| s.open_all_apps(tx));
        rt.frame(1.0 / 60.0);
    }

    #[test]
    fn keyboard_and_header_back_button_step_into_and_out_of_folders() {
        let (_dir, state) = fixture_state();
        let mut rt = rune::Runtime::new(
            state,
            crate::view::view,
            (
                crate::view::PANEL_WIDTH + 32.0,
                crate::view::PANEL_HEIGHT + 32.0,
            ),
            rune::Env::new(false, 1.0),
        );
        rt.frame(1.0 / 60.0);

        let rect_by_key = |rt: &rune::Runtime<MenuState>, key: &str| {
            rt.elements()
                .into_iter()
                .find(|e| !e.exiting && e.key.as_deref() == Some(key))
                .map(|e| e.rect)
        };

        let down = KeyEvent {
            key: Key::Down,
            mods: rune::Mods::default(),
        };
        let right = KeyEvent {
            key: Key::Right,
            mods: rune::Mods::default(),
        };
        let left = KeyEvent {
            key: Key::Left,
            mods: rune::Mods::default(),
        };

        // At root: no back button, `about` is visible alongside `appearance`.
        assert!(rect_by_key(&rt, "startmenu-menu-back").is_none());
        assert!(rect_by_key(&rt, &tree_row_key("about")).is_some());

        // Move down to `appearance` and press Right to step into it.
        rt.update(|s, tx| {
            assert!(s.handle_key(&down, tx));
            assert_eq!(s.tree_rows[s.tree_selected].item_id, "appearance");
            assert!(s.handle_key(&right, tx));
        });
        rt.frame(1.0 / 60.0);

        assert_eq!(rt.state.menu_folder, "appearance");
        assert!(rect_by_key(&rt, "startmenu-menu-back").is_some());
        assert!(rect_by_key(&rt, &tree_row_key("appearance.theme")).is_some());
        assert!(rect_by_key(&rt, &tree_row_key("appearance.top-bar")).is_some());
        assert!(
            rect_by_key(&rt, &tree_row_key("about")).is_none(),
            "root siblings must not be shown when stepped into a folder"
        );

        // Move down to nested folder `appearance.top-bar` and step into it with Right.
        rt.update(|s, tx| {
            assert!(s.handle_key(&down, tx));
            assert_eq!(s.tree_rows[s.tree_selected].item_id, "appearance.top-bar");
            assert!(s.handle_key(&right, tx));
        });
        rt.frame(1.0 / 60.0);

        assert_eq!(rt.state.menu_folder, "appearance.top-bar");
        assert!(rect_by_key(&rt, &tree_row_key("appearance.top-bar.hide")).is_some());
        assert!(rect_by_key(&rt, &tree_row_key("appearance.theme")).is_none());

        // Press Left arrow to step back out to `appearance` with `appearance.top-bar` selected.
        rt.update(|s, tx| {
            assert!(s.handle_key(&left, tx));
        });
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.menu_folder, "appearance");
        assert_eq!(
            rt.state.tree_rows[rt.state.tree_selected].item_id,
            "appearance.top-bar"
        );

        // Click the header back button to step back to root with `appearance` selected.
        let back_btn = rect_by_key(&rt, "startmenu-menu-back").expect("back button");
        let cx = back_btn[0] + back_btn[2] * 0.5;
        let cy = back_btn[1] + back_btn[3] * 0.5;
        rt.pointer_down(cx, cy);
        rt.pointer_up(cx, cy);
        rt.frame(1.0 / 60.0);

        assert_eq!(rt.state.menu_folder, "root");
        assert_eq!(
            rt.state.tree_rows[rt.state.tree_selected].item_id,
            "appearance"
        );
        assert!(rect_by_key(&rt, "startmenu-menu-back").is_none());
        assert!(rect_by_key(&rt, &tree_row_key("about")).is_some());
    }

    fn shift_fixture_runtime() -> (tempfile::TempDir, rune::Runtime<MenuState>) {
        let (dir, mut state) = fixture_state();
        // Use harmless shell no-ops so tests exercise real launch paths without spawning desktop apps.
        if let Some(about) = state.tree.items.get_mut("about") {
            about.action = "true".to_owned();
        }
        if let Some(strata) = state.tree.items.get_mut("apps.strata") {
            strata.action = "true".to_owned();
        }
        if let Some(theme) = state.tree.items.get_mut("appearance.theme") {
            theme.action = "true".to_owned();
        }
        state.pin_item("apps.strata");
        state.pin_item("about");
        state.rebuild_all();

        let mut rt = rune::Runtime::new(
            state,
            crate::view::view,
            (
                crate::view::PANEL_WIDTH + 32.0,
                crate::view::PANEL_HEIGHT + 32.0,
            ),
            rune::Env::new(false, 1.0),
        );
        rt.set_modifier_keys(true);
        rt.on_key = Some(on_key);
        rt.poll = Some(poll);
        rt.update(|_, tx| tx.focus(QUERY_FIELD_KEY, true));
        rt.frame(1.0 / 60.0);
        (dir, rt)
    }

    fn shift_key_physical(key: PhysicalKeyCode, pressed: bool, mods: Mods) -> PhysicalInput {
        PhysicalInput::Key {
            key,
            mods,
            pressed,
            repeat: false,
            text: None,
            consumed_mods: Mods::default(),
        }
    }

    #[test]
    fn shift_click_keeps_menu_open_for_multiple_launches_and_closes_on_shift_release() {
        let (_dir, mut rt) = shift_fixture_runtime();
        let shift_mods = Mods {
            shift: true,
            ..Mods::default()
        };

        let rect_by_key = |rt: &rune::Runtime<MenuState>, key: &str| {
            rt.elements()
                .into_iter()
                .find(|e| !e.exiting && e.key.as_deref() == Some(key))
                .map(|e| e.rect)
        };

        // Hold Left Shift.
        rt.physical_input(shift_key_physical(
            PhysicalKeyCode::ShiftLeft,
            true,
            shift_mods,
        ));
        rt.physical_input(PhysicalInput::Modifiers(shift_mods));
        rt.frame(1.0 / 60.0);

        // Shift-click `about` in the left menu -> launches without closing.
        let about_rect = rect_by_key(&rt, &tree_row_key("about")).expect("about row");
        rt.pointer_down(
            about_rect[0] + about_rect[2] * 0.5,
            about_rect[1] + about_rect[3] * 0.5,
        );
        rt.pointer_up(
            about_rect[0] + about_rect[2] * 0.5,
            about_rect[1] + about_rect[3] * 0.5,
        );
        rt.frame(1.0 / 60.0);

        assert!(
            rt.shell_request.is_none(),
            "menu should remain open while Shift is held after launching"
        );
        assert!(rt.state.close_on_shift_release);

        // Shift-click pinned `apps.strata` tile -> also launches without closing.
        let strata_rect =
            rect_by_key(&rt, &pinned_tile_key("apps.strata")).expect("pinned strata tile");
        rt.pointer_down(
            strata_rect[0] + strata_rect[2] * 0.5,
            strata_rect[1] + strata_rect[3] * 0.5,
        );
        rt.pointer_up(
            strata_rect[0] + strata_rect[2] * 0.5,
            strata_rect[1] + strata_rect[3] * 0.5,
        );
        rt.frame(1.0 / 60.0);

        assert!(
            rt.shell_request.is_none(),
            "menu should remain open across multiple Shift-held launches"
        );
        assert!(rt.state.close_on_shift_release);

        // Releasing Shift closes the menu immediately.
        rt.physical_input(shift_key_physical(
            PhysicalKeyCode::ShiftLeft,
            false,
            Mods::default(),
        ));
        rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
        rt.frame(1.0 / 60.0);

        assert!(
            rt.shell_request.is_some(),
            "menu should close as soon as Shift is released after launching"
        );
        assert!(!rt.state.close_on_shift_release);
    }

    #[test]
    fn shift_enter_and_alt_shift_digit_keep_menu_open_until_shift_release() {
        let (_dir, mut rt) = shift_fixture_runtime();
        let shift_mods = Mods {
            shift: true,
            ..Mods::default()
        };

        // Hold Left Shift, navigate with Shift+Down to `about` (index 2), and press Shift+Enter.
        rt.physical_input(shift_key_physical(
            PhysicalKeyCode::ShiftLeft,
            true,
            shift_mods,
        ));
        rt.physical_input(PhysicalInput::Modifiers(shift_mods));
        rt.frame(1.0 / 60.0);

        let shift_down = KeyEvent {
            key: Key::Down,
            mods: shift_mods,
        };
        let shift_enter = KeyEvent {
            key: Key::Enter,
            mods: shift_mods,
        };
        rt.key(shift_down.clone());
        rt.key(shift_down);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.tree_rows[rt.state.tree_selected].item_id, "about");

        rt.key(shift_enter);
        rt.frame(1.0 / 60.0);
        assert!(rt.shell_request.is_none());
        assert!(rt.state.close_on_shift_release);

        // Alt+Shift+1 (US layout yields "!" with key_base '1' / physical Digit1) launches pin 0 and stays open.
        let alt_shift_1 = KeyEvent {
            key: Key::Text("!".to_owned()),
            mods: Mods {
                alt: true,
                shift: true,
                ..Mods::default()
            },
        };
        rt.key_with(alt_shift_1, PhysicalKeyCode::Digit1, Some('1'));
        rt.frame(1.0 / 60.0);
        assert!(rt.shell_request.is_none());
        assert!(rt.state.close_on_shift_release);

        // Release Shift -> closes immediately.
        rt.physical_input(shift_key_physical(
            PhysicalKeyCode::ShiftLeft,
            false,
            Mods::default(),
        ));
        rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
        rt.frame(1.0 / 60.0);
        assert!(rt.shell_request.is_some());
    }

    #[test]
    fn releasing_shift_without_launching_or_after_folder_navigation_does_not_close_menu() {
        let (_dir, mut rt) = shift_fixture_runtime();
        let shift_mods = Mods {
            shift: true,
            ..Mods::default()
        };

        // Hold Shift, navigate to `appearance` folder, press Shift+Enter to open it, then release Shift.
        rt.physical_input(shift_key_physical(
            PhysicalKeyCode::ShiftLeft,
            true,
            shift_mods,
        ));
        rt.physical_input(PhysicalInput::Modifiers(shift_mods));
        rt.key(KeyEvent {
            key: Key::Down,
            mods: shift_mods,
        });
        rt.key(KeyEvent {
            key: Key::Enter,
            mods: shift_mods,
        });
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.menu_folder, "appearance");
        assert!(!rt.state.close_on_shift_release);

        rt.physical_input(shift_key_physical(
            PhysicalKeyCode::ShiftLeft,
            false,
            Mods::default(),
        ));
        rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
        rt.frame(1.0 / 60.0);

        assert!(
            rt.shell_request.is_none(),
            "releasing Shift when nothing was launched must not close the menu"
        );
    }

    #[test]
    fn both_shifts_held_waits_until_last_shift_is_released() {
        let (_dir, mut rt) = shift_fixture_runtime();
        let shift_mods = Mods {
            shift: true,
            ..Mods::default()
        };

        // Hold both Left Shift and Right Shift.
        rt.physical_input(shift_key_physical(
            PhysicalKeyCode::ShiftLeft,
            true,
            shift_mods,
        ));
        rt.physical_input(shift_key_physical(
            PhysicalKeyCode::ShiftRight,
            true,
            shift_mods,
        ));
        rt.physical_input(PhysicalInput::Modifiers(shift_mods));
        rt.frame(1.0 / 60.0);

        // Launch pinned slot 0 with Shift held.
        rt.key_with(
            KeyEvent {
                key: Key::Text("!".to_owned()),
                mods: Mods {
                    alt: true,
                    shift: true,
                    ..Mods::default()
                },
            },
            PhysicalKeyCode::Digit1,
            Some('1'),
        );
        rt.frame(1.0 / 60.0);
        assert!(rt.state.close_on_shift_release);
        assert!(rt.shell_request.is_none());

        // Release Left Shift while Right Shift stays held -> menu must remain open.
        rt.physical_input(shift_key_physical(
            PhysicalKeyCode::ShiftLeft,
            false,
            shift_mods,
        ));
        rt.physical_input(PhysicalInput::Modifiers(shift_mods));
        rt.frame(1.0 / 60.0);
        assert!(rt.shell_request.is_none());
        assert!(rt.state.close_on_shift_release);

        // Release Right Shift -> menu closes.
        rt.physical_input(shift_key_physical(
            PhysicalKeyCode::ShiftRight,
            false,
            Mods::default(),
        ));
        rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
        rt.frame(1.0 / 60.0);
        assert!(rt.shell_request.is_some());
    }

    #[test]
    fn pre_held_shift_closes_when_modifiers_clear_on_release() {
        let (_dir, mut rt) = shift_fixture_runtime();
        let shift_mods = Mods {
            shift: true,
            ..Mods::default()
        };

        // Shift was already held before the overlay saw a key-down (only Modifiers arrives).
        rt.physical_input(PhysicalInput::Modifiers(shift_mods));
        rt.frame(1.0 / 60.0);

        let about_rect = rt
            .elements()
            .into_iter()
            .find(|e| !e.exiting && e.key.as_deref() == Some(&tree_row_key("about")))
            .map(|e| e.rect)
            .expect("about row");
        rt.pointer_down(
            about_rect[0] + about_rect[2] * 0.5,
            about_rect[1] + about_rect[3] * 0.5,
        );
        rt.pointer_up(
            about_rect[0] + about_rect[2] * 0.5,
            about_rect[1] + about_rect[3] * 0.5,
        );
        rt.frame(1.0 / 60.0);

        assert!(rt.shell_request.is_none());
        assert!(rt.state.close_on_shift_release);

        // Modifiers clear when Shift is released -> focused search input's physical handler closes menu.
        rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
        rt.frame(1.0 / 60.0);
        assert!(rt.shell_request.is_some());
    }

    #[test]
    fn plain_click_without_shift_still_dismisses_immediately() {
        let (_dir, mut rt) = shift_fixture_runtime();
        let about_rect = rt
            .elements()
            .into_iter()
            .find(|e| !e.exiting && e.key.as_deref() == Some(&tree_row_key("about")))
            .map(|e| e.rect)
            .expect("about row");
        rt.pointer_down(
            about_rect[0] + about_rect[2] * 0.5,
            about_rect[1] + about_rect[3] * 0.5,
        );
        rt.pointer_up(
            about_rect[0] + about_rect[2] * 0.5,
            about_rect[1] + about_rect[3] * 0.5,
        );
        rt.frame(1.0 / 60.0);

        assert!(rt.shell_request.is_some());
        assert!(!rt.state.close_on_shift_release);
    }

    #[test]
    fn wayland_layer_shell_second_shift_click_survives_spurious_default_mods_on_pointer_down() {
        let (_dir, mut rt) = shift_fixture_runtime();
        let shift_mods = Mods {
            shift: true,
            ..Mods::default()
        };

        let rect_by_key = |rt: &rune::Runtime<MenuState>, key: &str| {
            rt.elements()
                .into_iter()
                .find(|e| !e.exiting && e.key.as_deref() == Some(key))
                .map(|e| e.rect)
        };

        // Hold Left Shift.
        rt.physical_input(shift_key_physical(
            PhysicalKeyCode::ShiftLeft,
            true,
            shift_mods,
        ));
        rt.physical_input(PhysicalInput::Modifiers(shift_mods));
        rt.frame(1.0 / 60.0);

        // Simulate Wayland layer-shell primary click: `dispatch_button` queues a spurious
        // `PhysicalInput::Modifiers(Mods::default())` right before `devices.rs` queues the
        // real XKB `PhysicalInput::Modifiers(shift_mods)`.
        let wayland_shift_click = |rt: &mut rune::Runtime<MenuState>, rect: [f32; 4]| {
            let cx = rect[0] + rect[2] * 0.5;
            let cy = rect[1] + rect[3] * 0.5;
            rt.pointer_down(cx, cy);
            rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
            rt.physical_input(PhysicalInput::Modifiers(shift_mods));
            rt.frame(1.0 / 60.0);
            rt.pointer_up(cx, cy);
            rt.frame(1.0 / 60.0);
        };

        // Click #1 on `about` in the left menu.
        let about_rect = rect_by_key(&rt, &tree_row_key("about")).expect("about row");
        wayland_shift_click(&mut rt, about_rect);
        assert!(rt.shell_request.is_none());
        assert!(rt.state.close_on_shift_release);
        assert_eq!(
            rt.state.status_hint.as_deref(),
            Some("Launched About · release Shift to close")
        );

        // Click #2 on pinned `apps.strata` tile — must NOT close on mouse-down and must launch!
        let strata_rect =
            rect_by_key(&rt, &pinned_tile_key("apps.strata")).expect("pinned strata tile");
        wayland_shift_click(&mut rt, strata_rect);
        assert!(
            rt.shell_request.is_none(),
            "second Shift-click must not dismiss on Wayland layer-shell pointer-down"
        );
        assert!(rt.state.close_on_shift_release);
        assert_eq!(
            rt.state.status_hint.as_deref(),
            Some("Launched Strata · release Shift to close")
        );

        // Click #3 back on `about` — still open and launching.
        wayland_shift_click(&mut rt, about_rect);
        assert!(rt.shell_request.is_none());
        assert_eq!(
            rt.state.status_hint.as_deref(),
            Some("Launched About · release Shift to close")
        );

        // Releasing Shift closes the menu immediately.
        rt.physical_input(shift_key_physical(
            PhysicalKeyCode::ShiftLeft,
            false,
            Mods::default(),
        ));
        rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
        rt.frame(1.0 / 60.0);
        assert!(
            rt.shell_request.is_some(),
            "releasing Shift after multiple Wayland layer-shell clicks must close the menu"
        );
        assert!(!rt.state.close_on_shift_release);
    }

    #[test]
    fn shift_launch_feedback_tracks_counts_flashes_and_renders_footer_pill_until_release() {
        let (_dir, mut rt) = shift_fixture_runtime();
        let shift_mods = Mods {
            shift: true,
            ..Mods::default()
        };

        let rect_by_key = |rt: &rune::Runtime<MenuState>, key: &str| {
            rt.elements()
                .into_iter()
                .find(|e| !e.exiting && e.key.as_deref() == Some(key))
                .map(|e| e.rect)
        };

        assert!(rect_by_key(&rt, "startmenu-launch-feedback").is_none());

        rt.physical_input(shift_key_physical(
            PhysicalKeyCode::ShiftLeft,
            true,
            shift_mods,
        ));
        rt.physical_input(PhysicalInput::Modifiers(shift_mods));
        rt.frame(1.0 / 60.0);

        // Launch `about` twice while holding Shift.
        let about_rect = rect_by_key(&rt, &tree_row_key("about")).expect("about row");
        let cx = about_rect[0] + about_rect[2] * 0.5;
        let cy = about_rect[1] + about_rect[3] * 0.5;
        rt.pointer_down(cx, cy);
        rt.pointer_up(cx, cy);
        rt.frame(1.0 / 60.0);

        assert_eq!(rt.state.launch_count("about"), 1);
        assert_eq!(rt.state.launched_total, 1);
        assert!(rt.state.is_launch_flashing("about"));
        assert!(rect_by_key(&rt, "startmenu-launch-feedback").is_some());

        rt.pointer_down(cx, cy);
        rt.pointer_up(cx, cy);
        rt.frame(1.0 / 60.0);

        assert_eq!(rt.state.launch_count("about"), 2);
        assert_eq!(rt.state.launched_total, 2);
        assert_eq!(rt.state.last_launched_label.as_deref(), Some("About"));
        assert!(rt.state.is_launch_flashing("about"));

        // Advancing frames past LAUNCH_FLASH_DURATION clears the transient flash while keeping
        // the per-item launched count and footer pill visible until Shift is released.
        for _ in 0..25 {
            rt.frame(1.0 / 60.0);
        }
        assert!(!rt.state.is_launch_flashing("about"));
        assert_eq!(rt.state.launch_count("about"), 2);
        assert!(rect_by_key(&rt, "startmenu-launch-feedback").is_some());

        // Releasing Shift closes the menu and resets all launch feedback.
        rt.physical_input(shift_key_physical(
            PhysicalKeyCode::ShiftLeft,
            false,
            Mods::default(),
        ));
        rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
        rt.frame(1.0 / 60.0);
        assert!(rt.shell_request.is_some());
        assert_eq!(rt.state.launch_count("about"), 0);
        assert_eq!(rt.state.launched_total, 0);
        assert!(rt.state.last_launched_label.is_none());
        assert!(rt.state.launch_flash.is_none());
    }

    #[test]
    fn embedded_host_skips_theme_watcher_tracks_top_inset_focus_window_and_visibility() {
        let mut app = rune::App::new(rune::AppSpec::new(
            "TestHost",
            (1.0, 1.0),
            || (),
            |_, _| rune::el(),
        ))
        .windowless();
        let dummy_spec = rune::OverlaySpec::new("test-embedded", (780.0, 560.0), crate::view::view);
        let (_dir_dummy, dummy_state) = fixture_state();
        let overlay = app.overlay(dummy_spec, dummy_state);

        let visibility_events: Arc<Mutex<Vec<bool>>> = Arc::new(Mutex::new(Vec::new()));
        let focused_addresses: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let settings_pages: Arc<Mutex<Vec<Option<String>>>> = Arc::new(Mutex::new(Vec::new()));

        let vis_cb = Arc::clone(&visibility_events);
        let focus_cb = Arc::clone(&focused_addresses);
        let settings_cb = Arc::clone(&settings_pages);
        let visible_flag = Arc::new(AtomicBool::new(true));

        let (_dir, mut state) = fixture_state();
        assert_eq!(state.top_inset, DEFAULT_TOP_INSET);
        state.set_top_inset(42.0);
        assert_eq!(state.top_inset, 42.0);
        // NaN/negative values are safely ignored or clamped.
        state.set_top_inset(f32::NAN);
        assert_eq!(state.top_inset, 42.0);
        state.set_top_inset(-5.0);
        assert_eq!(state.top_inset, 0.0);
        state.set_top_inset(34.0);

        state.set_host(HostKind::Embedded {
            overlay: overlay.clone(),
            visible: Arc::clone(&visible_flag),
            callbacks: EmbeddedCallbacks {
                on_visibility_changed: Arc::new(move |vis| {
                    vis_cb
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push(vis);
                }),
                on_focus_window: Some(Arc::new(move |addr| {
                    focus_cb
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push(addr.to_owned());
                    true
                })),
                on_open_settings: Some(Arc::new(move |page| {
                    settings_cb
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push(page.map(str::to_owned));
                })),
                on_open_modal: None,
            },
            external_theme_sync: true,
            manage_global_fonts: false,
        });

        // No duplicate 250ms theme watcher thread is started under `external_theme_sync: true`.
        assert!(!state.is_theme_watcher_started());

        // External open windows & theme push update state without disk/hyprctl polling.
        state.apply_open_windows(vec![OpenWindow {
            address: "0xdeadbeef".to_owned(),
            title: "RuneShell Editor".to_owned(),
            class: "dev.zed.Zed".to_owned(),
            workspace: "3".to_owned(),
        }]);
        assert_eq!(state.open_windows.len(), 1);
        assert_eq!(state.open_windows[0].address, "0xdeadbeef");
        assert!(state.try_focus_window_embedded("0xdeadbeef"));
        assert_eq!(
            *focused_addresses
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            vec!["0xdeadbeef".to_owned()]
        );

        state.apply_shell_theme(
            Some("nord".to_owned()),
            Some(
                "mode = \"dark\"\nbackground = \"#2e3440\"\nforeground = \"#eceff4\"\naccent = \"#88c0d0\"\n"
                    .to_owned(),
            ),
            None,
            Some(LauncherSettings::default()),
            None,
        );
        assert_eq!(state.look.theme_id, "nord");

        // Verify StartMenu uses dynamic `top_inset` (34.0) while Omacast stays centered.
        let mut rt = rune::Runtime::new(
            state,
            crate::view::view,
            (1920.0, 1080.0),
            rune::Env::new(false, 1.0),
        );
        rt.on_key = Some(on_key);
        rt.frame(1.0 / 60.0);

        let panel_rect = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("startmenu-panel"))
            .map(|e| e.rect)
            .expect("startmenu-panel rect");
        assert!(
            (panel_rect[1] - 34.0).abs() < 1.0,
            "StartMenu top should track dynamic top_inset (34.0), got {}",
            panel_rect[1]
        );

        // Ctrl+, routes to `on_open_settings` and notifies `on_visibility_changed(false)`.
        rt.key(KeyEvent {
            key: Key::Text(",".to_owned()),
            mods: Mods {
                ctrl: true,
                ..Mods::default()
            },
        });
        rt.frame(1.0 / 60.0);
        assert!(!visible_flag.load(Ordering::Acquire));
        assert_eq!(
            *visibility_events
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            vec![false]
        );
        assert_eq!(
            *settings_pages
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            vec![None]
        );

        // Re-arm visibility and verify Escape dismiss fires `on_visibility_changed(false)` again.
        visible_flag.store(true, Ordering::Release);
        rt.key(KeyEvent {
            key: Key::Escape,
            mods: Mods::default(),
        });
        rt.frame(1.0 / 60.0);
        assert!(!visible_flag.load(Ordering::Acquire));
        assert_eq!(
            *visibility_events
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            vec![false, false]
        );

        // Verify Omacast layout stays vertically centered even with an embedded host + top_inset.
        let mut omacast_state = rt.state;
        omacast_state.look.launcher_layout = LauncherLayout::Omacast;
        let mut rt_omacast = rune::Runtime::new(
            omacast_state,
            crate::view::view,
            (1920.0, 1080.0),
            rune::Env::new(false, 1.0),
        );
        rt_omacast.frame(1.0 / 60.0);
        let omacast_rect = rt_omacast
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("startmenu-panel"))
            .map(|e| e.rect)
            .expect("omacast panel rect");
        assert!(
            omacast_rect[1] > 100.0,
            "Omacast layout must remain vertically centered, got y={}",
            omacast_rect[1]
        );

        // Verify `load_embedded(..., true)` disables `hyprctl` background window forks from startup,
        // and `apply_settings` under `external_theme_sync: true` updates `theme_snapshot` in-place
        // without re-reading disk.
        let embedded_loaded = MenuState::load_embedded(OmarchyPaths::discover(), "root", true);
        assert!(embedded_loaded.is_external_windows_sync());

        let mut in_place_state = rt_omacast.state;
        in_place_state.apply_settings(LauncherSettings {
            launcher_layout: LauncherLayout::StartMenu,
            ..LauncherSettings::default()
        });
        assert_eq!(in_place_state.look.theme_id, "nord");
        assert_eq!(
            in_place_state.look.launcher_layout,
            LauncherLayout::StartMenu
        );
        assert!(
            in_place_state
                .theme_snapshot
                .as_ref()
                .and_then(|s| s.settings_toml.as_deref())
                .is_some()
        );
    }

    #[test]
    fn hide_and_reset_transitions_release_active_scrollbar_drag_state() {
        let (_dir, mut state) = fixture_state();
        for idx in 0..24 {
            let id = format!("extra-{idx}");
            state.tree.items.insert(
                id.clone(),
                MenuItem {
                    id: id.clone(),
                    parent: "root".to_owned(),
                    kind: MenuKind::App,
                    app_id: id.clone(),
                    label: format!("Extra App {idx}"),
                    action: "true".to_owned(),
                    ..MenuItem::default()
                },
            );
            state.tree.order.push(id);
        }
        state.rebuild_all();

        let mut rt = rune::Runtime::new(
            state,
            crate::view::view,
            (
                crate::view::PANEL_WIDTH + 32.0,
                crate::view::PANEL_HEIGHT + 32.0,
            ),
            rune::Env::new(false, 1.0),
        );
        for _ in 0..4 {
            rt.frame(1.0 / 60.0);
        }
        assert!(rt.state.menu_bar.overflows());

        let start_drag = |rt: &mut rune::Runtime<MenuState>| {
            let rect = rt
                .elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some("startmenu-menu-scrollbar"))
                .map(|e| e.rect)
                .expect("startmenu-menu-scrollbar rect");
            rt.pointer_down(rect[0] + rect[2] * 0.5, rect[1] + 20.0);
            rt.frame(1.0 / 60.0);
            assert!(rt.state.menu_bar.is_dragging());
        };

        // 1. open_route releases scrollbar drag state.
        start_drag(&mut rt);
        rt.update(|s, tx| s.open_route("root", tx));
        rt.frame(1.0 / 60.0);
        assert!(!rt.state.menu_bar.is_dragging());

        // 2. dismiss releases scrollbar drag state.
        start_drag(&mut rt);
        rt.update(|s, tx| s.dismiss(tx));
        rt.frame(1.0 / 60.0);
        assert!(!rt.state.menu_bar.is_dragging());

        // 3. launch_action(LaunchMode::Dismiss) releases scrollbar drag state.
        start_drag(&mut rt);
        rt.update(|s, tx| {
            s.launch_action(
                "extra-0".to_owned(),
                String::new(),
                Some("Extra App 0"),
                LaunchMode::Dismiss,
                tx,
            );
        });
        rt.frame(1.0 / 60.0);
        assert!(!rt.state.menu_bar.is_dragging());
    }

    #[test]
    fn modal_request_for_action_matches_theme_and_background_and_ignores_unrelated() {
        assert_eq!(
            modal_request_for_action("appearance.theme", None),
            Some(("omarchy.theme-picker", "{}".to_owned()))
        );
        assert_eq!(
            modal_request_for_action("appearance.background", None),
            Some(("omarchy.background-picker", "{}".to_owned()))
        );
        assert_eq!(
            modal_request_for_action(
                "custom.themes",
                Some(r#"omarchy-shell shell summon omarchy.image-picker '{"source":"themes"}'"#),
            ),
            Some(("omarchy.theme-picker", "{}".to_owned()))
        );
        assert_eq!(
            modal_request_for_action(
                "custom.themes-spaced",
                Some(r#"omarchy-shell shell summon omarchy.image-picker '{"source": "themes"}'"#),
            ),
            Some(("omarchy.theme-picker", "{}".to_owned()))
        );
        assert_eq!(
            modal_request_for_action(
                "custom.backgrounds",
                Some(
                    r#"omarchy-shell shell summon omarchy.image-picker '{"source":"backgrounds"}'"#,
                ),
            ),
            Some(("omarchy.background-picker", "{}".to_owned()))
        );
        assert_eq!(
            modal_request_for_action(
                "legacy.theme",
                Some("/usr/share/omarchy/bin/omarchy-theme-switcher"),
            ),
            Some(("omarchy.theme-picker", "{}".to_owned()))
        );
        assert_eq!(
            modal_request_for_action("legacy.bg", Some("uwsm-app -- omarchy-theme-bg-switcher")),
            Some(("omarchy.background-picker", "{}".to_owned()))
        );

        // Unrelated appearance, install, remove, and unknown image-picker sources must not match.
        assert_eq!(
            modal_request_for_action("appearance.font", Some("omarchy-font-menu")),
            None
        );
        assert_eq!(
            modal_request_for_action(
                "install.style.theme",
                Some("omarchy-launch-floating-terminal-with-presentation omarchy-theme-install"),
            ),
            None
        );
        assert_eq!(
            modal_request_for_action("install.style.background", Some("omarchy-theme-bg-install")),
            None
        );
        assert_eq!(
            modal_request_for_action("remove.theme", Some("omarchy-theme-remove")),
            None
        );
        assert_eq!(
            modal_request_for_action(
                "custom.other-picker",
                Some(r#"omarchy-shell shell summon omarchy.image-picker '{"source":"icons"}'"#),
            ),
            None
        );

        // Token-boundary collisions must not falsely match.
        assert_eq!(
            modal_request_for_action(
                "custom.suffix-collision",
                Some(
                    r#"omarchy-shell shell summon omarchy.image-picker-foo '{"source":"themes"}'"#
                ),
            ),
            None
        );
        assert_eq!(
            modal_request_for_action(
                "custom.prefix-collision",
                Some(r#"custom-omarchy.image-picker '{"source":"themes"}'"#),
            ),
            None
        );
        assert_eq!(
            modal_request_for_action("custom.binary-suffix", Some("omarchy-theme-switcher-foo")),
            None
        );

        // Recent-file `xdg-open` and other synthetic/file-argument commands must never be intercepted.
        assert_eq!(
            modal_request_for_action(
                &recent_file_launch_key(Path::new("/usr/share/omarchy/bin/omarchy-theme-switcher")),
                Some("uwsm-app -- xdg-open '/usr/share/omarchy/bin/omarchy-theme-switcher'"),
            ),
            None
        );
        assert_eq!(
            modal_request_for_action(
                "custom.open-script",
                Some("uwsm-app -- xdg-open '/usr/share/omarchy/bin/omarchy-theme-switcher'"),
            ),
            None
        );
        assert_eq!(
            modal_request_for_action(
                "custom.edit-bg-script",
                Some("nvim /usr/share/omarchy/bin/omarchy-theme-bg-switcher"),
            ),
            None
        );
    }

    #[test]
    fn embedded_on_open_modal_intercepts_pickers_and_falls_back_when_unhandled() {
        let mut app = rune::App::new(rune::AppSpec::new(
            "TestModalHost",
            (1.0, 1.0),
            || (),
            |_, _| rune::el(),
        ))
        .windowless();
        let dummy_spec =
            rune::OverlaySpec::new("test-modal-embedded", (780.0, 560.0), crate::view::view);
        let (_dir_dummy, dummy_state) = fixture_state();
        let overlay = app.overlay(dummy_spec, dummy_state);

        let modal_calls: Arc<Mutex<Vec<(String, serde_json::Value)>>> =
            Arc::new(Mutex::new(Vec::new()));
        let visibility_events: Arc<Mutex<Vec<bool>>> = Arc::new(Mutex::new(Vec::new()));
        let handle_modals = Arc::new(AtomicBool::new(true));
        let visible_flag = Arc::new(AtomicBool::new(true));

        let (_dir, mut state) = fixture_state();
        // Add `appearance.background` and an unrelated `appearance.font` alongside `appearance.theme`
        // with harmless shell commands so fallback paths stay isolated in tests.
        if let Some(theme) = state.tree.items.get_mut("appearance.theme") {
            theme.action = "true".to_owned();
        }
        state.tree.items.insert(
            "appearance.background".to_owned(),
            MenuItem {
                id: "appearance.background".to_owned(),
                parent: "appearance".to_owned(),
                kind: MenuKind::Action,
                label: "Background".to_owned(),
                action:
                    r#"omarchy-shell shell summon omarchy.image-picker '{"source":"backgrounds"}'"#
                        .to_owned(),
                ..MenuItem::default()
            },
        );
        state.tree.order.push("appearance.background".to_owned());
        state.tree.items.insert(
            "appearance.font".to_owned(),
            MenuItem {
                id: "appearance.font".to_owned(),
                parent: "appearance".to_owned(),
                kind: MenuKind::Action,
                label: "Font".to_owned(),
                action: "true".to_owned(),
                ..MenuItem::default()
            },
        );
        state.tree.order.push("appearance.font".to_owned());
        state.rebuild_all();

        let modal_cb_calls = Arc::clone(&modal_calls);
        let modal_cb_flag = Arc::clone(&handle_modals);
        let vis_cb = Arc::clone(&visibility_events);
        state.set_host(HostKind::Embedded {
            overlay: overlay.clone(),
            visible: Arc::clone(&visible_flag),
            callbacks: EmbeddedCallbacks {
                on_visibility_changed: Arc::new(move |vis| {
                    vis_cb
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push(vis);
                }),
                on_open_modal: Some(Arc::new(move |modal_id, args| {
                    modal_cb_calls
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push((modal_id.to_owned(), args));
                    modal_cb_flag.load(Ordering::Acquire)
                })),
                ..EmbeddedCallbacks::default()
            },
            external_theme_sync: true,
            manage_global_fonts: false,
        });

        let mut rt = rune::Runtime::new(
            state,
            crate::view::view,
            (
                crate::view::PANEL_WIDTH + 32.0,
                crate::view::PANEL_HEIGHT + 32.0,
            ),
            rune::Env::new(false, 1.0),
        );
        rt.frame(1.0 / 60.0);

        // 1. Activating `appearance.theme` invokes `on_open_modal("omarchy.theme-picker", {})`,
        //    dismisses Start Menu, and suppresses external command spawn (even under KeepOpen).
        rt.update(|s, tx| {
            s.activate_item_by_id_with_mode(
                "appearance.theme",
                LaunchMode::KeepOpenUntilShiftRelease,
                tx,
            );
        });
        assert!(!visible_flag.load(Ordering::Acquire));
        assert!(!rt.state.close_on_shift_release);
        assert_eq!(rt.state.launched_total, 0);
        assert_eq!(
            *visibility_events
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            vec![false]
        );
        assert_eq!(
            *modal_calls
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            vec![("omarchy.theme-picker".to_owned(), serde_json::json!({}))]
        );

        // 2. Re-show and activate `appearance.background` via tree navigation -> invokes
        //    `on_open_modal("omarchy.background-picker", {})` and dismisses cleanly.
        visible_flag.store(true, Ordering::Release);
        rt.update(|s, tx| {
            s.enter_menu_folder("appearance", "appearance", Some(tx));
            let bg_idx = s
                .tree_rows
                .iter()
                .position(|r| r.item_id == "appearance.background")
                .expect("appearance.background row");
            s.activate_tree_row_with_mode(bg_idx, LaunchMode::Dismiss, tx);
        });
        assert!(!visible_flag.load(Ordering::Acquire));
        assert_eq!(
            *modal_calls
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            vec![
                ("omarchy.theme-picker".to_owned(), serde_json::json!({})),
                (
                    "omarchy.background-picker".to_owned(),
                    serde_json::json!({})
                ),
            ]
        );

        // 3. Unrelated action (`appearance.font`) does not invoke `on_open_modal` and uses normal launch.
        visible_flag.store(true, Ordering::Release);
        rt.update(|s, tx| {
            s.activate_item_by_id_with_mode(
                "appearance.font",
                LaunchMode::KeepOpenUntilShiftRelease,
                tx,
            );
        });
        assert!(visible_flag.load(Ordering::Acquire));
        assert!(rt.state.close_on_shift_release);
        assert_eq!(rt.state.launched_total, 1);
        assert_eq!(
            modal_calls
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .len(),
            2
        );

        // 4. When `on_open_modal` returns `false`, it falls back to the normal launch path
        //    (verified by KeepOpen recording the launch and keeping the menu open).
        handle_modals.store(false, Ordering::Release);
        rt.update(|s, tx| {
            s.activate_item_by_id_with_mode(
                "appearance.theme",
                LaunchMode::KeepOpenUntilShiftRelease,
                tx,
            );
        });
        assert!(visible_flag.load(Ordering::Acquire));
        assert!(rt.state.close_on_shift_release);
        assert_eq!(rt.state.launched_total, 2);
        assert_eq!(rt.state.launch_count("appearance.theme"), 1);
        assert_eq!(
            modal_calls
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .len(),
            3
        );
    }

    fn subroute_fixture_state() -> (tempfile::TempDir, MenuState) {
        let (dir, mut state) = fixture_state();
        let entries = jsonc::parse_menu_jsonc(
            r#"{
                "apps": { "label": "Apps", "aliases": ["app", "applications"], "provider": "apps", "action": "omarchy-shell omarchy.dock apps" },
                "appearance": { "label": "Appearance", "aliases": ["style"] },
                "appearance.theme": { "label": "Theme", "aliases": ["theme"], "action": "omarchy-theme-switcher" },
                "appearance.background": { "label": "Background", "aliases": ["background"], "action": "omarchy-theme-bg-switcher" },
                "trigger": { "label": "Trigger" },
                "trigger.capture": { "label": "Capture", "aliases": ["capture"] },
                "trigger.capture.screenshot": { "label": "Screenshot", "action": "omarchy-capture-screenshot" },
                "trigger.capture.screenrecord": { "label": "Screenrecord" },
                "trigger.capture.screenrecord.no-audio": { "label": "With no audio", "action": "omarchy-capture-screenrecording" },
                "trigger.capture.screenrecord.desktop-audio": { "label": "With desktop audio", "action": "omarchy-capture-screenrecording --with-desktop-audio" },
                "trigger.share": { "label": "Share", "aliases": ["share"] },
                "trigger.share.clipboard": { "label": "Clipboard", "action": "omarchy-menu-share clipboard" },
                "trigger.share.file": { "label": "File", "action": "omarchy-menu-share file" },
                "trigger.reminder": { "label": "Reminder", "aliases": ["reminder"] },
                "trigger.reminder.set": { "label": "Set one", "aliases": ["reminder-set", "remind"], "action": "omarchy-reminder -i" },
                "trigger.reminder.show": { "label": "Show all", "action": "omarchy-reminder show" },
                "trigger.emoji": { "label": "Emoji", "aliases": ["emoji", "emojis"], "action": "omarchy-menu-emoji" },
                "trigger.clipboard-history": { "label": "Clipboard History", "action": "omarchy-shell shell summon omarchy.clipboard" },
                "setup": { "label": "Setup", "aliases": ["settings"] },
                "setup.network": { "label": "Network", "aliases": ["network"] },
                "setup.network.dns": { "label": "DNS", "action": "omarchy-dns DHCP" },
                "learn": { "label": "Learn" },
                "learn.keybindings": { "label": "Keybindings", "action": "omarchy-shell shell summon omarchy.menu '{\"mode\":\"keybindings\"}'" },
                "system": { "label": "System", "aliases": ["power-menu"] },
                "system.about": { "label": "About", "aliases": ["about"], "action": "omarchy-launch-about" },
                "system.lock": { "label": "Lock", "action": "omarchy-system-lock" }
            }"#,
        )
        .expect("parse subroute fixture jsonc");
        let mut tree = jsonc::merge_menu_sources(&entries, &[], None);
        jsonc::merge_app_rows(
            &mut tree,
            vec![MenuItem {
                id: "apps.strata".to_owned(),
                parent: "apps".to_owned(),
                kind: MenuKind::App,
                app_id: "io.github.lgse.Strata".to_owned(),
                label: "Strata".to_owned(),
                action: "uwsm-app -- strata".to_owned(),
                ..MenuItem::default()
            }],
        );
        state.tree = tree;
        state.external_windows_sync = true;
        state.rebuild_all();
        (dir, state)
    }

    #[test]
    fn open_route_populates_submenu_nav_stack_and_steps_back_cleanly() {
        let (_dir, mut state) = subroute_fixture_state();
        let mut app = rune::App::new(rune::AppSpec::new(
            "TestSubrouteNavHost",
            (1.0, 1.0),
            || (),
            |_, _| rune::el(),
        ));
        let visible_flag = Arc::new(AtomicBool::new(true));
        let overlay = app.overlay(
            rune::OverlaySpec::new("test-subroute-nav", (100.0, 100.0), crate::view::view),
            fixture_state().1,
        );
        state.set_host(HostKind::Embedded {
            overlay,
            visible: Arc::clone(&visible_flag),
            callbacks: EmbeddedCallbacks::default(),
            external_theme_sync: true,
            manage_global_fonts: false,
        });

        let mut rt = rune::Runtime::new(
            state,
            crate::view::view,
            (
                crate::view::PANEL_WIDTH + 32.0,
                crate::view::PANEL_HEIGHT + 32.0,
            ),
            rune::Env::new(false, 1.0),
        );

        // Open deep dotted submenu `trigger.capture.screenrecord`.
        rt.update(|s, tx| s.open_route("trigger.capture.screenrecord", tx));
        assert_eq!(
            rt.state.mode,
            ViewMode::Browse {
                route: "trigger.capture.screenrecord".to_owned()
            }
        );
        assert_eq!(
            rt.state.nav_stack,
            vec!["root", "trigger", "trigger.capture"]
        );
        assert_eq!(rt.state.browse_rows.len(), 2);

        // Step back #1 -> `trigger.capture` with `trigger.capture.screenrecord` selected.
        rt.update(|s, tx| s.go_back_or_dismiss(tx));
        assert_eq!(
            rt.state.mode,
            ViewMode::Browse {
                route: "trigger.capture".to_owned()
            }
        );
        assert_eq!(rt.state.nav_stack, vec!["root", "trigger"]);
        assert_eq!(
            rt.state.browse_rows[rt.state.browse_selected].item_id,
            "trigger.capture.screenrecord"
        );

        // Step back #2 -> `trigger` with `trigger.capture` selected.
        rt.update(|s, tx| s.go_back_or_dismiss(tx));
        assert_eq!(
            rt.state.mode,
            ViewMode::Browse {
                route: "trigger".to_owned()
            }
        );
        assert_eq!(rt.state.nav_stack, vec!["root"]);
        assert_eq!(
            rt.state.browse_rows[rt.state.browse_selected].item_id,
            "trigger.capture"
        );

        // Step back #3 -> Home (`root`), still visible.
        rt.update(|s, tx| s.go_back_or_dismiss(tx));
        assert_eq!(rt.state.mode, ViewMode::Home);
        assert!(rt.state.nav_stack.is_empty());
        assert!(visible_flag.load(Ordering::Acquire));

        // Step back #4 (Escape at Home) -> dismisses cleanly.
        rt.update(|s, tx| s.go_back_or_dismiss(tx));
        assert!(!visible_flag.load(Ordering::Acquire));
    }

    #[test]
    fn open_route_handles_json_leaf_actions_builtins_modals_and_unknown_fallback() {
        let (_dir, mut state) = subroute_fixture_state();
        let mut app = rune::App::new(rune::AppSpec::new(
            "TestSubrouteDispatchHost",
            (1.0, 1.0),
            || (),
            |_, _| rune::el(),
        ));
        let visible_flag = Arc::new(AtomicBool::new(true));
        let modal_calls = Arc::new(Mutex::new(Vec::<(String, serde_json::Value)>::new()));
        let handle_modals = Arc::new(AtomicBool::new(true));
        let focus_calls = Arc::new(Mutex::new(Vec::<String>::new()));

        let overlay = app.overlay(
            rune::OverlaySpec::new("test-subroute-dispatch", (100.0, 100.0), crate::view::view),
            fixture_state().1,
        );
        let modal_cb = Arc::clone(&modal_calls);
        let modal_flag = Arc::clone(&handle_modals);
        let focus_cb = Arc::clone(&focus_calls);
        state.set_host(HostKind::Embedded {
            overlay,
            visible: Arc::clone(&visible_flag),
            callbacks: EmbeddedCallbacks {
                on_focus_window: Some(Arc::new(move |addr| {
                    focus_cb
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push(addr.to_owned());
                    true
                })),
                on_open_modal: Some(Arc::new(move |id, args| {
                    modal_cb
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push((id.to_owned(), args));
                    modal_flag.load(Ordering::Acquire)
                })),
                ..EmbeddedCallbacks::default()
            },
            external_theme_sync: true,
            manage_global_fonts: false,
        });

        let mut rt = rune::Runtime::new(
            state,
            crate::view::view,
            (
                crate::view::PANEL_WIDTH + 32.0,
                crate::view::PANEL_HEIGHT + 32.0,
            ),
            rune::Env::new(false, 1.0),
        );

        // 1. JSON payload `{"menu":"share"}` navigates directly to `trigger.share`.
        rt.update(|s, tx| s.open_route(r#"{"menu":"share"}"#, tx));
        assert_eq!(
            rt.state.mode,
            ViewMode::Browse {
                route: "trigger.share".to_owned()
            }
        );
        assert_eq!(rt.state.nav_stack, vec!["root", "trigger"]);
        assert_eq!(rt.state.browse_rows.len(), 2);

        // 2. Leaf action `about` opens parent submenu `system` with `system.about` pre-selected
        //    (never an empty view).
        rt.update(|s, tx| s.open_route("about", tx));
        assert_eq!(
            rt.state.mode,
            ViewMode::Browse {
                route: "system".to_owned()
            }
        );
        assert_eq!(rt.state.nav_stack, vec!["root"]);
        assert!(!rt.state.browse_rows.is_empty());
        assert_eq!(
            rt.state.browse_rows[rt.state.browse_selected].item_id,
            "system.about"
        );

        // 3. Built-in `apps` via JSON `{"route":"apps"}` opens All apps browser.
        rt.update(|s, tx| s.open_route(r#"{"route":"apps"}"#, tx));
        assert_eq!(
            rt.state.mode,
            ViewMode::Browse {
                route: "apps".to_owned()
            }
        );
        assert_eq!(rt.state.browse_rows.len(), 1);
        assert_eq!(rt.state.browse_rows[0].item_id, "apps.strata");

        // 4. Built-in `windows` lists open windows and focuses zero-fork on activation.
        rt.update(|s, tx| s.open_route("windows", tx));
        assert_eq!(
            rt.state.mode,
            ViewMode::Browse {
                route: "windows".to_owned()
            }
        );
        assert_eq!(rt.state.browse_rows.len(), 1);
        rt.update(|s, tx| s.activate_browse_index_with_mode(0, LaunchMode::Dismiss, tx));
        assert_eq!(
            *focus_calls
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            vec!["0xabc".to_owned()]
        );
        assert!(!visible_flag.load(Ordering::Acquire));

        // 5. Built-in `recent` opens the Recent folder inside Home.
        visible_flag.store(true, Ordering::Release);
        rt.update(|s, tx| s.open_route("recent", tx));
        assert_eq!(rt.state.mode, ViewMode::Home);
        assert_eq!(rt.state.menu_folder, RECENT_FOLDER_ID);

        // 6. `reminder-set` redirects to `on_open_modal("runeshell.reminders", {})` and dismisses.
        rt.update(|s, tx| s.open_route("reminder-set", tx));
        assert!(!visible_flag.load(Ordering::Acquire));
        assert_eq!(
            *modal_calls
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            vec![("runeshell.reminders".to_owned(), serde_json::json!({}))]
        );

        // 7. When `on_open_modal` returns `false`, `reminder-set` falls back cleanly to
        //    `trigger.reminder` with `trigger.reminder.set` pre-selected.
        handle_modals.store(false, Ordering::Release);
        visible_flag.store(true, Ordering::Release);
        rt.update(|s, tx| s.open_route("reminder-set", tx));
        assert!(visible_flag.load(Ordering::Acquire));
        assert_eq!(
            rt.state.mode,
            ViewMode::Browse {
                route: "trigger.reminder".to_owned()
            }
        );
        assert_eq!(
            rt.state.browse_rows[rt.state.browse_selected].item_id,
            "trigger.reminder.set"
        );

        // 8. `toggle_route` on `MenuState`: different route switches, same route closes.
        let mut opened = false;
        rt.update(|s, tx| {
            opened = s.toggle_route("share", tx);
        });
        assert!(opened);
        assert!(visible_flag.load(Ordering::Acquire));
        assert_eq!(
            rt.state.mode,
            ViewMode::Browse {
                route: "trigger.share".to_owned()
            }
        );
        rt.update(|s, tx| {
            opened = s.toggle_route(r#"{"menu":"trigger.share"}"#, tx);
        });
        assert!(!opened);
        assert!(!visible_flag.load(Ordering::Acquire));

        // 9. Unknown route safely falls back to `root` (`ViewMode::Home`) without panic.
        rt.update(|s, tx| {
            opened = s.toggle_route("unknown.nonexistent.route", tx);
        });
        assert!(opened);
        assert_eq!(rt.state.mode, ViewMode::Home);
        assert_eq!(rt.state.active_menu, "root");
    }

    #[test]
    fn modal_request_for_action_covers_reminders_clipboard_and_emojis() {
        assert_eq!(
            modal_request_for_action("trigger.reminder.set", Some("omarchy-reminder -i")),
            Some(("runeshell.reminders", "{}".to_owned()))
        );
        assert_eq!(
            modal_request_for_action("custom.remind", Some("omarchy-reminder -i")),
            Some(("runeshell.reminders", "{}".to_owned()))
        );
        assert_eq!(
            modal_request_for_action("trigger.reminder.show", Some("omarchy-reminder show")),
            None
        );
        assert_eq!(
            modal_request_for_action(
                "trigger.clipboard-history",
                Some("omarchy-shell shell summon omarchy.clipboard"),
            ),
            Some(("runeshell.clipboard", "{}".to_owned()))
        );
        assert_eq!(
            modal_request_for_action(
                "custom.clip-toggle",
                Some("omarchy-shell shell toggle runeshell.clipboard")
            ),
            Some(("runeshell.clipboard", "{}".to_owned()))
        );
        assert_eq!(
            modal_request_for_action(
                "custom.rem-open",
                Some("omarchy-shell open omarchy.reminders")
            ),
            Some(("runeshell.reminders", "{}".to_owned()))
        );
        assert_eq!(
            modal_request_for_action("trigger.emoji", Some("omarchy-menu-emoji")),
            Some(("runeshell.emojis", "{}".to_owned()))
        );

        // Negative cases: non-opening verbs and non-`omarchy-shell` commands must never be intercepted.
        assert_eq!(
            modal_request_for_action(
                "custom.dismiss-clip",
                Some("omarchy-shell shell dismiss omarchy.clipboard"),
            ),
            None
        );
        assert_eq!(
            modal_request_for_action(
                "custom.clear-clip",
                Some("omarchy-shell omarchy.clipboard clear")
            ),
            None
        );
        assert_eq!(
            modal_request_for_action(
                "custom.non-shell-picker",
                Some(r#"echo omarchy.image-picker '{"source":"themes"}'"#),
            ),
            None
        );
    }

    #[test]
    fn open_settings_and_dismiss_launch_clear_active_route_and_hidden_open_does_not_overwrite_slot()
    {
        let (_dir, mut state) = subroute_fixture_state();
        let mut app = rune::App::new(rune::AppSpec::new(
            "TestActiveRouteClearHost",
            (1.0, 1.0),
            || (),
            |_, _| rune::el(),
        ));
        let visible_flag = Arc::new(AtomicBool::new(true));
        let active_route_slot = Arc::new(Mutex::new(Some("submenu:trigger.share".to_owned())));
        let route_tree_slot = Arc::new(Mutex::new(state.tree.clone()));
        state.set_route_sync(Arc::clone(&active_route_slot), route_tree_slot);

        let overlay = app.overlay(
            rune::OverlaySpec::new("test-clear-route", (100.0, 100.0), crate::view::view),
            fixture_state().1,
        );
        state.set_host(HostKind::Embedded {
            overlay,
            visible: Arc::clone(&visible_flag),
            callbacks: EmbeddedCallbacks {
                on_open_settings: Some(Arc::new(|_| {})),
                ..EmbeddedCallbacks::default()
            },
            external_theme_sync: true,
            manage_global_fonts: false,
        });

        let mut rt = rune::Runtime::new(
            state,
            crate::view::view,
            (
                crate::view::PANEL_WIDTH + 32.0,
                crate::view::PANEL_HEIGHT + 32.0,
            ),
            rune::Env::new(false, 1.0),
        );

        // 1. Opening `share` populates the shared slot while visible; `open_settings` clears it.
        rt.update(|s, tx| s.open_route("share", tx));
        assert_eq!(
            *active_route_slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            Some("submenu:trigger.share".to_owned())
        );
        rt.update(|s, tx| s.open_settings(tx));
        assert!(!visible_flag.load(Ordering::Acquire));
        assert_eq!(rt.state.active_route_key(), None);
        assert_eq!(
            *active_route_slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            None
        );

        // 2. If `open_route_without_redirect` runs after the overlay was already hidden, it must
        //    not write `Some(...)` back into `active_route_slot`.
        rt.update(|s, tx| s.open_route_without_redirect("share", tx));
        assert!(!visible_flag.load(Ordering::Acquire));
        assert_eq!(
            *active_route_slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            None
        );

        // 3. Re-show and dismiss via `launch_action(LaunchMode::Dismiss)` -> clears `active_route`.
        visible_flag.store(true, Ordering::Release);
        rt.update(|s, tx| s.open_route("share", tx));
        assert_eq!(
            *active_route_slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            Some("submenu:trigger.share".to_owned())
        );
        rt.update(|s, tx| {
            s.launch_action(
                "system.about".to_owned(),
                "true".to_owned(),
                Some("About"),
                LaunchMode::Dismiss,
                tx,
            );
        });
        assert!(!visible_flag.load(Ordering::Acquire));
        assert_eq!(rt.state.active_route_key(), None);
        assert_eq!(
            *active_route_slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            None
        );
    }
}
