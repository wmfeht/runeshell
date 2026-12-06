//! In-process Rune overlay mounting for embedding Start Menu directly inside `runeshell`'s
//! single warm `App<()>` (`WI-07`).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use rune::{
    App, KeyPolicy, OverlayHandle, OverlayInput, OverlayLevel, OverlayOptions, OverlayPlacement,
    OverlaySpec,
};
use startmenu_omarchy::{OmarchyPaths, OpenWindow};
use startmenu_style::{LauncherSettings, LiveHyprlandBorder};

use crate::settings::SettingsWindowHandle;
use crate::state::{DEFAULT_TOP_INSET, EmbeddedCallbacks, HostKind, MenuState, on_key, poll};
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
    callbacks: EmbeddedCallbacks,
    settings_window: Arc<Mutex<Option<SettingsWindowHandle>>>,
}

impl LauncherOverlayHandle {
    /// Opens the launcher overlay on `route` (e.g. `"root"`, `"apps"`), showing it and grabbing
    /// exclusive keyboard focus.
    pub fn show_route(&self, route: impl Into<String>) {
        let route = route.into();
        let was_visible = self.visible.swap(true, Ordering::AcqRel);
        self.overlay
            .update(move |state, tx| state.open_route(&route, tx));
        self.overlay.show();
        self.overlay.request_keys();
        if !was_visible {
            (self.callbacks.on_visibility_changed)(true);
        }
    }

    /// Toggles the launcher overlay: hides if currently visible, otherwise opens `route`.
    /// Returns `true` if the launcher is now visible, or `false` if hidden.
    pub fn toggle_route(&self, route: impl Into<String>) -> bool {
        if self.is_visible() {
            self.hide();
            false
        } else {
            self.show_route(route);
            true
        }
    }

    /// Hides the launcher overlay and releases exclusive keyboard focus.
    /// Returns `true` if it transitioned from visible to hidden.
    pub fn hide(&self) -> bool {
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
        let was_visible = self.visible.swap(false, Ordering::AcqRel);
        if let Ok(mut guard) = self.settings_window.lock()
            && let Some(win) = guard.take()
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
    .modifier_keys()
    .on_key(on_key)
    .poll(poll);

    let mut initial_state = MenuState::load_embedded(
        config.paths,
        &config.initial_route,
        config.external_windows_sync,
    );
    initial_state.set_top_inset(config.top_inset);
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
        callbacks: config.callbacks,
        settings_window,
    }
}
