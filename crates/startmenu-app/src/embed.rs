//! In-process Rune overlay mounting for embedding Start Menu directly inside `runeshell`'s
//! single warm `App<()>` (`WI-07`).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use rune::{
    App, KeyPolicy, OverlayHandle, OverlayInput, OverlayLevel, OverlayOptions, OverlayPlacement,
    OverlaySpec,
};
use startmenu_omarchy::{
    BuiltInMenuRoute, MenuTree, OmarchyPaths, OpenWindow, ResolvedMenuRoute,
    resolve_omarchy_menu_route,
};
use startmenu_style::{LauncherSettings, LiveHyprlandBorder};

use crate::settings::SettingsWindowHandle;
use crate::state::{
    DEFAULT_TOP_INSET, EmbeddedCallbacks, HostKind, MenuState, modal_request_for_action, on_key,
    poll,
};
use crate::view;

/// Wayland layer-shell namespace used by the embedded Start Menu overlay.
pub const LAUNCHER_OVERLAY_NAMESPACE: &str = "omarchy-startmenu";

/// Configuration for mounting the Start Menu overlay directly inside an existing Rune `App<()>`.
pub struct EmbeddedLauncherConfig {
    pub paths: OmarchyPaths,
    pub initial_route: String,
    pub top_inset: f32,
    pub external_theme_sync: bool,
    pub external_windows_sync: bool,
    pub manage_global_fonts: bool,
    pub callbacks: EmbeddedCallbacks,
}

impl Default for EmbeddedLauncherConfig {
    fn default() -> Self {
        Self {
            paths: OmarchyPaths::discover(),
            initial_route: "root".to_owned(),
            top_inset: DEFAULT_TOP_INSET,
            external_theme_sync: true,
            external_windows_sync: true,
            manage_global_fonts: false,
            callbacks: EmbeddedCallbacks::default(),
        }
    }
}

/// Thread-safe handle to control an embedded Start Menu overlay mounted on `ShellHost`'s `App<()>`.
#[derive(Clone)]
pub struct LauncherOverlayHandle {
    overlay: OverlayHandle<MenuState>,
    visible: Arc<AtomicBool>,
    active_route: Arc<Mutex<Option<String>>>,
    route_tree: Arc<Mutex<MenuTree>>,
    callbacks: EmbeddedCallbacks,
    settings_window: Arc<Mutex<Option<SettingsWindowHandle>>>,
}

impl LauncherOverlayHandle {
    fn resolve_route(&self, raw_route: &str) -> ResolvedMenuRoute {
        let tree = self
            .route_tree
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        resolve_omarchy_menu_route(&tree, raw_route)
    }

    fn try_handle_direct_redirect(&self, resolved: &ResolvedMenuRoute) -> bool {
        match resolved {
            ResolvedMenuRoute::ModalRedirect { modal_id, args } => {
                if let Some(on_open_modal) = &self.callbacks.on_open_modal
                    && on_open_modal(modal_id, args.clone())
                {
                    self.hide();
                    return true;
                }
            }
            ResolvedMenuRoute::BuiltInRoute(BuiltInMenuRoute::Settings) => {
                if let Some(on_open_settings) = &self.callbacks.on_open_settings {
                    self.hide();
                    on_open_settings(None);
                    return true;
                }
            }
            ResolvedMenuRoute::BuiltInRoute(BuiltInMenuRoute::Keybindings) => {
                if let Some(on_open_modal) = &self.callbacks.on_open_modal
                    && on_open_modal("runeshell.keybindings", serde_json::json!({}))
                {
                    self.hide();
                    return true;
                }
            }
            ResolvedMenuRoute::Action {
                item_id, command, ..
            } => {
                if let Some(on_open_modal) = &self.callbacks.on_open_modal
                    && let Some((modal_id, args_json)) = modal_request_for_action(
                        item_id,
                        (!command.is_empty()).then_some(command.as_str()),
                    )
                {
                    let args = serde_json::from_str::<serde_json::Value>(&args_json)
                        .unwrap_or_else(|_| serde_json::json!({}));
                    if on_open_modal(modal_id, args) {
                        self.hide();
                        return true;
                    }
                }
            }
            ResolvedMenuRoute::BuiltInRoute(_) | ResolvedMenuRoute::Submenu(_) => {}
        }
        false
    }

    fn open_resolved(&self, raw_route: String, canonical_key: String) {
        *self
            .active_route
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(canonical_key);
        let was_visible = self.visible.swap(true, Ordering::AcqRel);
        self.overlay
            .update(move |state, tx| state.open_route_without_redirect(&raw_route, tx));
        self.overlay.show();
        self.overlay.request_keys();
        if !was_visible {
            (self.callbacks.on_visibility_changed)(true);
        }
    }

    /// Opens the launcher overlay on `route` (plain route string, dotted path, alias, or JSON
    /// payload such as `{"menu":"share"}`), redirecting modal routes (`reminder-set`, `theme`,
    /// `background`, `clipboard`, `emojis`) directly through [`EmbeddedCallbacks::on_open_modal`]
    /// without flashing the launcher overlay.
    pub fn show_route(&self, route: impl Into<String>) {
        let route = route.into();
        let resolved = self.resolve_route(&route);
        if self.try_handle_direct_redirect(&resolved) {
            return;
        }
        let target_key = resolved.canonical_route_key();
        self.open_resolved(route, target_key);
    }

    /// Toggles the launcher overlay on `route`:
    /// - If `route` resolves to a handled modal/settings redirect, opens that modal/settings,
    ///   hides the launcher if visible, and returns `false`.
    /// - If already visible on the same canonical route, hides the launcher and returns `false`.
    /// - If visible on a different route or currently hidden, opens/switches to `route` and
    ///   returns `true`.
    pub fn toggle_route(&self, route: impl Into<String>) -> bool {
        let route = route.into();
        let resolved = self.resolve_route(&route);
        if self.try_handle_direct_redirect(&resolved) {
            return false;
        }
        let target_key = resolved.canonical_route_key();
        let current_key = self
            .active_route
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if self.is_visible() && current_key.as_deref() == Some(target_key.as_str()) {
            self.hide();
            return false;
        }
        self.open_resolved(route, target_key);
        true
    }

    /// Hides the launcher overlay and releases exclusive keyboard focus.
    /// Returns `true` if it transitioned from visible to hidden.
    pub fn hide(&self) -> bool {
        *self
            .active_route
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;
        let was_visible = self.visible.swap(false, Ordering::AcqRel);
        self.overlay.release_keys();
        self.overlay.hide();
        if was_visible {
            (self.callbacks.on_visibility_changed)(false);
        }
        was_visible
    }

    /// Returns `true` when the launcher overlay is currently shown.
    #[must_use]
    pub fn is_visible(&self) -> bool {
        self.visible.load(Ordering::Acquire)
    }

    /// Returns the canonical key of the currently active route while the launcher is open.
    #[must_use]
    pub fn active_route(&self) -> Option<String> {
        if !self.is_visible() {
            return None;
        }
        self.active_route
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Reloads Omarchy JSONC sources, pins, guards, apps, and recent files.
    pub fn refresh(&self) {
        self.overlay.update(|state, tx| {
            state.reload_all();
            state.sync_font_families(tx);
        });
    }

    /// Triggers Settings via the launcher's configured host callback (or fallback Settings window).
    pub fn open_settings(&self) {
        self.overlay.update(|state, tx| state.open_settings(tx));
    }

    /// Pins `id` in `pins.toml` and refreshes the pinned grid.
    pub fn pin(&self, id: impl Into<String>) {
        let id = id.into();
        self.overlay.update(move |state, _| {
            state.pin_item(&id);
        });
    }

    /// Unpins `id` from `pins.toml` and refreshes the pinned grid.
    pub fn unpin(&self, id: impl Into<String>) {
        let id = id.into();
        self.overlay.update(move |state, _| {
            state.unpin_item(&id);
        });
    }

    /// Pushes updated live Omarchy theme colors + Hyprland border from `ServiceHub` directly into
    /// the embedded launcher without spawning duplicate disk watchers.
    pub fn apply_shell_theme(
        &self,
        omarchy_slug: Option<String>,
        omarchy_colors_toml: Option<String>,
        hyprland_border: Option<LiveHyprlandBorder>,
        settings_override: Option<LauncherSettings>,
    ) {
        self.overlay.update(move |state, tx| {
            state.apply_shell_theme(
                omarchy_slug,
                omarchy_colors_toml,
                hyprland_border,
                settings_override,
                Some(tx),
            );
        });
    }

    /// Immediately applies updated [`LauncherSettings`] pushed from the Unified Settings window.
    pub fn apply_settings(&self, settings: LauncherSettings) {
        self.overlay.update(move |state, tx| {
            state.apply_settings_with_tx(settings, tx);
        });
    }

    /// Pushes fresh open-window metadata from `HyprlandClient::clients()` into Start Menu search.
    pub fn apply_open_windows(&self, windows: Vec<OpenWindow>) {
        self.overlay.update(move |state, _| {
            state.apply_open_windows(windows);
        });
    }

    /// Updates the live top inset (status bar height + Hyprland `gaps_out`) for `StartMenu` layout.
    pub fn set_top_inset(&self, px: f32) {
        self.overlay.update(move |state, _| {
            state.set_top_inset(px);
        });
    }

    /// Closes the launcher overlay and any standalone Settings window it opened.
    pub fn close(&self) {
        *self
            .active_route
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;
        let was_visible = self.visible.swap(false, Ordering::AcqRel);
        if let Some(win) = self
            .settings_window
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            win.close();
        }
        self.overlay.release_keys();
        self.overlay.close();
        if was_visible {
            (self.callbacks.on_visibility_changed)(false);
        }
    }
}

/// Mounts the Start Menu overlay directly onto an existing Rune [`App<()>`] so `runeshell` hosts
/// both the bar and launcher in a single process & GPU device (`WI-07`).
#[must_use]
pub fn mount_overlay(app: &mut App<()>, config: EmbeddedLauncherConfig) -> LauncherOverlayHandle {
    let visible = Arc::new(AtomicBool::new(false));
    let active_route = Arc::new(Mutex::new(None));

    let overlay_spec = OverlaySpec::new(
        LAUNCHER_OVERLAY_NAMESPACE,
        (view::PANEL_WIDTH, view::PANEL_HEIGHT),
        view::view,
    )
    .options(OverlayOptions {
        placement: Some(OverlayPlacement::FullScreen),
        level: OverlayLevel::AboveStatus,
        keys: KeyPolicy::Exclusive,
        input: OverlayInput::All,
        prewarm: true,
        ..OverlayOptions::default()
    })
    .wayland_layer(rune::WaylandLayer::Overlay)
    .exclusive_zone(rune::ExclusiveZone::Ignore)
    .modifier_keys()
    .on_key(on_key)
    .poll(poll);

    let mut initial_state = MenuState::load_embedded(
        config.paths,
        &config.initial_route,
        config.external_windows_sync,
    );
    initial_state.set_top_inset(config.top_inset);
    let route_tree = Arc::new(Mutex::new(initial_state.tree.clone()));
    initial_state.set_route_sync(Arc::clone(&active_route), Arc::clone(&route_tree));
    let settings_window = initial_state.settings_window_slot();

    let overlay_handle = app.overlay(overlay_spec, initial_state);
    let host = HostKind::Embedded {
        overlay: overlay_handle.clone(),
        visible: Arc::clone(&visible),
        callbacks: config.callbacks.clone(),
        external_theme_sync: config.external_theme_sync,
        manage_global_fonts: config.manage_global_fonts,
    };

    overlay_handle.update(move |state, tx| {
        state.set_host(host);
        state.sync_font_families(tx);
    });

    LauncherOverlayHandle {
        overlay: overlay_handle,
        visible,
        active_route,
        route_tree,
        callbacks: config.callbacks,
        settings_window,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use startmenu_omarchy::jsonc;

    fn test_handle(
        callbacks: EmbeddedCallbacks,
    ) -> (rune::App<()>, tempfile::TempDir, LauncherOverlayHandle) {
        let dir = tempfile::tempdir().expect("tempdir");
        let menu_path = dir.path().join("omarchy-menu.jsonc");
        std::fs::write(
            &menu_path,
            r#"{
                "apps": { "label": "Apps", "aliases": ["app"], "provider": "apps", "action": "omarchy-shell omarchy.dock apps" },
                "appearance": { "label": "Appearance", "aliases": ["style"] },
                "appearance.theme": { "label": "Theme", "aliases": ["theme"], "action": "omarchy-theme-switcher" },
                "trigger": { "label": "Trigger" },
                "trigger.capture": { "label": "Capture", "aliases": ["capture"] },
                "trigger.capture.screenrecord": { "label": "Screenrecord" },
                "trigger.capture.screenrecord.no-audio": { "label": "With no audio", "action": "omarchy-capture-screenrecording" },
                "trigger.share": { "label": "Share", "aliases": ["share"] },
                "trigger.share.clipboard": { "label": "Clipboard", "action": "omarchy-menu-share clipboard" },
                "trigger.reminder": { "label": "Reminder", "aliases": ["reminder"] },
                "trigger.reminder.set": { "label": "Set one", "aliases": ["reminder-set"], "action": "omarchy-reminder -i" },
                "system": { "label": "System" },
                "system.about": { "label": "About", "aliases": ["about"], "action": "omarchy-launch-about" }
            }"#,
        )
        .expect("write fixture menu");

        let raw = std::fs::read_to_string(&menu_path).expect("read fixture menu");
        let entries = jsonc::parse_menu_jsonc(&raw).expect("parse fixture menu");
        let tree = jsonc::merge_menu_sources(&entries, &[], None);

        let mut app = rune::App::new(rune::AppSpec::new(
            "TestLauncherHandleHost",
            (1.0, 1.0),
            || (),
            |_, _| rune::el(),
        ));
        let paths = OmarchyPaths {
            omarchy_root: dir.path().to_path_buf(),
            default_menu: menu_path,
            user_menu: dir.path().join("missing-user.jsonc"),
            language_file: dir.path().join("missing-lang"),
            pins_file: dir.path().join("pins.toml"),
            recent_xbel: dir.path().join("missing-recent.xbel"),
        };
        let handle = mount_overlay(
            &mut app,
            EmbeddedLauncherConfig {
                paths,
                initial_route: "root".to_owned(),
                external_theme_sync: true,
                external_windows_sync: true,
                manage_global_fonts: false,
                callbacks,
                ..EmbeddedLauncherConfig::default()
            },
        );
        *handle
            .route_tree
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = tree;
        (app, dir, handle)
    }

    #[test]
    fn toggle_route_opens_switches_different_routes_and_closes_same_route() {
        let vis_events = Arc::new(Mutex::new(Vec::<bool>::new()));
        let vis_cb = Arc::clone(&vis_events);
        let (_app, _dir, handle) = test_handle(EmbeddedCallbacks {
            on_visibility_changed: Arc::new(move |vis| {
                vis_cb
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(vis);
            }),
            ..EmbeddedCallbacks::default()
        });

        // 1. Hidden -> open on `share` (`trigger.share`).
        assert!(handle.toggle_route("share"));
        assert!(handle.is_visible());
        assert_eq!(
            handle.active_route().as_deref(),
            Some("submenu:trigger.share")
        );

        // 2. Open on `share` -> toggle different route `apps` switches without hiding.
        assert!(handle.toggle_route(r#"{"route":"apps"}"#));
        assert!(handle.is_visible());
        assert_eq!(handle.active_route().as_deref(), Some("builtin:apps"));

        // 3. Open on `apps` -> toggle `trigger.capture.screenrecord` switches cleanly.
        assert!(handle.toggle_route("trigger.capture.screenrecord"));
        assert!(handle.is_visible());
        assert_eq!(
            handle.active_route().as_deref(),
            Some("submenu:trigger.capture.screenrecord")
        );

        // 4. Open on `trigger.capture.screenrecord` -> toggle same route via JSON closes it.
        assert!(!handle.toggle_route(r#"{"menu":"trigger.capture.screenrecord"}"#));
        assert!(!handle.is_visible());
        assert_eq!(handle.active_route(), None);

        // Visibility transitioned once open and once closed (no redundant true events on switch).
        assert_eq!(
            *vis_events.lock().unwrap_or_else(PoisonError::into_inner),
            vec![true, false]
        );
    }

    #[test]
    fn toggle_route_redirects_modal_routes_and_unknown_routes_fall_back_to_root() {
        let modal_calls = Arc::new(Mutex::new(Vec::<(String, serde_json::Value)>::new()));
        let settings_calls = Arc::new(Mutex::new(Vec::<Option<String>>::new()));
        let modal_cb = Arc::clone(&modal_calls);
        let settings_cb = Arc::clone(&settings_calls);

        let (_app, _dir, handle) = test_handle(EmbeddedCallbacks {
            on_open_modal: Some(Arc::new(move |id, args| {
                modal_cb
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push((id.to_owned(), args));
                true
            })),
            on_open_settings: Some(Arc::new(move |page| {
                settings_cb
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(page.map(str::to_owned));
            })),
            ..EmbeddedCallbacks::default()
        });

        // Opening `reminder-set` while hidden invokes `on_open_modal("runeshell.reminders", {})`
        // directly without flashing Start Menu visible.
        assert!(!handle.toggle_route("reminder-set"));
        assert!(!handle.is_visible());

        // Open on `share`, then invoke JSON `{"menu":"reminder-set"}`: hides Start Menu and opens modal.
        assert!(handle.toggle_route("share"));
        assert!(handle.is_visible());
        assert!(!handle.toggle_route(r#"{"menu":"reminder-set"}"#));
        assert!(!handle.is_visible());

        // Direct modal redirects for theme, background, clipboard, emojis.
        handle.show_route("theme");
        handle.show_route("background");
        handle.show_route("clipboard");
        handle.show_route("emojis");
        assert!(!handle.is_visible());

        // `settings` routes to `on_open_settings(None)`.
        assert!(!handle.toggle_route("settings"));
        assert!(!handle.is_visible());

        assert_eq!(
            *modal_calls.lock().unwrap_or_else(PoisonError::into_inner),
            vec![
                ("runeshell.reminders".to_owned(), serde_json::json!({})),
                ("runeshell.reminders".to_owned(), serde_json::json!({})),
                ("omarchy.theme-picker".to_owned(), serde_json::json!({})),
                (
                    "omarchy.background-picker".to_owned(),
                    serde_json::json!({})
                ),
                ("runeshell.clipboard".to_owned(), serde_json::json!({})),
                ("runeshell.emojis".to_owned(), serde_json::json!({})),
            ]
        );
        assert_eq!(
            *settings_calls
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
            vec![None]
        );

        // Unknown route safely falls back to `root` without panic.
        assert!(handle.toggle_route("completely.unknown.route"));
        assert!(handle.is_visible());
        assert_eq!(handle.active_route().as_deref(), Some("builtin:root"));
        assert!(!handle.toggle_route("root"));
        assert!(!handle.is_visible());
    }

    #[test]
    fn toggle_route_handles_keybindings_redirect_unhandled_modal_fallback_and_visibility_gate() {
        let modal_calls = Arc::new(Mutex::new(Vec::<(String, serde_json::Value)>::new()));
        let handle_modals = Arc::new(AtomicBool::new(true));
        let modal_cb = Arc::clone(&modal_calls);
        let modal_flag = Arc::clone(&handle_modals);

        let (_app, _dir, handle) = test_handle(EmbeddedCallbacks {
            on_open_modal: Some(Arc::new(move |id, args| {
                modal_cb
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push((id.to_owned(), args));
                modal_flag.load(Ordering::Acquire)
            })),
            ..EmbeddedCallbacks::default()
        });

        // 1. `keybindings` and `{"mode":"keybindings"}` redirect to `runeshell.keybindings` modal
        //    without showing Start Menu when handled.
        assert!(!handle.toggle_route("keybindings"));
        assert!(!handle.is_visible());
        assert!(!handle.toggle_route(r#"{"mode":"keybindings"}"#));
        assert!(!handle.is_visible());
        assert_eq!(
            *modal_calls.lock().unwrap_or_else(PoisonError::into_inner),
            vec![
                ("runeshell.keybindings".to_owned(), serde_json::json!({})),
                ("runeshell.keybindings".to_owned(), serde_json::json!({})),
            ]
        );

        // 2. When `on_open_modal` returns `false` (unhandled modal), `toggle_route("reminder-set")`
        //    falls back to opening Start Menu on the fallback submenu route, and toggling again closes it.
        handle_modals.store(false, Ordering::Release);
        assert!(handle.toggle_route("reminder-set"));
        assert!(handle.is_visible());
        assert_eq!(
            handle.active_route().as_deref(),
            Some("modal:runeshell.reminders")
        );
        assert!(!handle.toggle_route(r#"{"menu":"reminder-set"}"#));
        assert!(!handle.is_visible());
        assert_eq!(handle.active_route(), None);

        // 3. `active_route()` is gated on `is_visible()`: even if the slot holds a stale value
        //    while hidden, `active_route()` returns `None`.
        *handle
            .active_route
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some("submenu:trigger.share".to_owned());
        assert!(!handle.is_visible());
        assert_eq!(handle.active_route(), None);
    }
}
