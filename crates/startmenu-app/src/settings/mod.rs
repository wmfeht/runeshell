//! Unified Interactive Shell Settings window modeled on Strata's left-rail settings dialog (`WI-08`).
//!
//! Covers all six shell configuration domains — `Appearance`, `Bar`, `Launcher`,
//! `WidgetsExtensions`, `SystemIntegrations`, and `About` — applying changes live through a
//! decoupled [`ShellSettingsHost`] bridge.

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anyhow::{Result, anyhow};
use rune::{
    App, AppHandle, AppSpec, Color, Cursor, Cx, El, Key, KeyEvent, ScrollSpec, TextEdit, Tx,
    WindowHandle, WindowOptions, WindowSpec, col, el, row, text,
};
use runeshell_services::{
    BarBackground, BarPosition, BarZone, NotificationsConfig, ShellConfig, ShellStyleConfig,
    WidgetEntry,
};
use serde_json::Value;
use startmenu_style::{
    AtmosphereOverrides, CornerRoundness, FAMILIES, IconName, LauncherSettings, Look,
    MAX_EFFECT_BLUR, MAX_EFFECT_OFFSET, MAX_EFFECT_SPREAD, MAX_MENU_BACKDROP_DIM,
    MAX_SCROLLBAR_HOVER_WIDTH, MAX_SURFACE_TRANSPARENCY, MAX_UNFOCUSED_TRANSPARENCY_MULTIPLIER,
    MIN_EFFECT_BLUR, MIN_EFFECT_OFFSET, MIN_EFFECT_SPREAD, MIN_MENU_BACKDROP_DIM,
    MIN_SCROLLBAR_HOVER_WIDTH, MIN_SURFACE_TRANSPARENCY, MIN_UNFOCUSED_TRANSPARENCY_MULTIPLIER,
    ScrollBar, ThemeAtmospherePreset, UNFOCUSED_TRANSPARENCY_MULTIPLIER_STEP,
    bounded_scroll_with_bar, read_live_omarchy_raw,
};

use crate::APP_ID;

mod about;
mod appearance;
mod bar;
pub mod bridge;
mod controls;
pub mod extensions;
pub mod font_picker;
mod launcher;
mod notifications;
mod system;

pub use bridge::{
    BASE_FONT_SIZE_STOPS, BorderSurface, ExtensionHealth, ExtensionSettingsDescriptor,
    PinnedItemSummary, SettingEnumOption, SettingFieldDescriptor, SettingFieldType,
    ShellDiagnostics, ShellSettingsHost, StandaloneSettingsHost, bar_zone_key, bar_zone_label,
};
use controls::{
    BadgeTone, NumberFieldState, Range, SliderFieldState, badge_pill, panel_border, search_field,
};
use font_picker::FontPickerState;

pub const SETTINGS_WIDTH: f32 = 960.0;
pub const SETTINGS_HEIGHT: f32 = 720.0;
const RAIL_WIDTH: f32 = 250.0;

/// Handle to an open Unified Shell Settings window paired with its [`AppHandle`] so re-opening
/// Settings for a specific [`SettingsPage`] refreshes host state and navigates live without
/// spawning a second window (`WI-08`).
#[derive(Clone)]
pub struct SettingsWindowHandle {
    pub window: WindowHandle,
    pub app: AppHandle<SettingsState>,
}

impl SettingsWindowHandle {
    /// Returns `true` while the underlying Rune window is still live.
    #[must_use]
    pub fn is_ready(&self) -> bool {
        self.window.is_ready()
    }

    /// Focuses the existing window, refreshes live host snapshots, and navigates to `page`.
    pub fn focus_page(&self, page: SettingsPage) {
        self.app.update(move |state, _| {
            state.refresh_from_host();
            state.navigate_to(page);
        });
        self.window.open();
    }

    /// Closes the Settings window cleanly.
    pub fn close(&self) {
        self.window.close();
    }
}

/// Callback invoked whenever a [`LauncherSettings`] field changes so the running launcher updates live.
pub type SettingsChangedHook = Arc<dyn Fn(&LauncherSettings) + Send + Sync>;

/// Active page inside the Unified Shell Settings window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SettingsPage {
    #[default]
    Appearance,
    Bar,
    Launcher,
    Notifications,
    WidgetsExtensions,
    SystemIntegrations,
    About,
}

impl SettingsPage {
    /// All seven settings pages in left-rail declaration order.
    pub const ALL: [Self; 7] = [
        Self::Appearance,
        Self::Bar,
        Self::Launcher,
        Self::Notifications,
        Self::WidgetsExtensions,
        Self::SystemIntegrations,
        Self::About,
    ];

    /// Parses a case-insensitive page slug or alias (used by IPC `call shell settings [page]`).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "appearance" | "theme" | "style" => Some(Self::Appearance),
            "bar" | "layout" | "zones" => Some(Self::Bar),
            "launcher" | "startmenu" | "menu" => Some(Self::Launcher),
            "notifications" | "notification" | "notif" | "toasts" | "dnd" => {
                Some(Self::Notifications)
            }
            "widgets" | "extensions" | "widgets-extensions" | "plugins" | "luau" => {
                Some(Self::WidgetsExtensions)
            }
            "system" | "integrations" | "system-integrations" | "idle" | "ipc" => {
                Some(Self::SystemIntegrations)
            }
            "about" | "diagnostics" | "info" => Some(Self::About),
            _ => None,
        }
    }

    /// Display title rendered in the main header bar.
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Appearance => "Appearance",
            Self::Bar => "Bar",
            Self::Launcher => "Launcher",
            Self::Notifications => "Notifications",
            Self::WidgetsExtensions => "Widgets & Extensions",
            Self::SystemIntegrations => "System & Integrations",
            Self::About => "About & Diagnostics",
        }
    }

    /// Stable slug key used for UI element keys and reset targets.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Appearance => "appearance",
            Self::Bar => "bar",
            Self::Launcher => "launcher",
            Self::Notifications => "notifications",
            Self::WidgetsExtensions => "widgets-extensions",
            Self::SystemIntegrations => "system-integrations",
            Self::About => "about",
        }
    }
}

struct NavEntry {
    page: SettingsPage,
    label: &'static str,
    subtitle: &'static str,
    icon: IconName,
}

const NAV_ENTRIES: [NavEntry; 7] = [
    NavEntry {
        page: SettingsPage::Appearance,
        label: "Appearance",
        subtitle: "Theme, font, borders, glow",
        icon: IconName::Palette,
    },
    NavEntry {
        page: SettingsPage::Bar,
        label: "Bar",
        subtitle: "Edge, background, 5-zone layout",
        icon: IconName::Monitor,
    },
    NavEntry {
        page: SettingsPage::Launcher,
        label: "Launcher",
        subtitle: "StartMenu, Omacast, pins",
        icon: IconName::AppWindow,
    },
    NavEntry {
        page: SettingsPage::Notifications,
        label: "Notifications",
        subtitle: "Anchor, decks, timeouts, rules",
        icon: IconName::ListChecks,
    },
    NavEntry {
        page: SettingsPage::WidgetsExtensions,
        label: "Widgets & Extensions",
        subtitle: "Luau plugins & schema settings",
        icon: IconName::Blocks,
    },
    NavEntry {
        page: SettingsPage::SystemIntegrations,
        label: "System & Integrations",
        subtitle: "Idle, monitors, IPC",
        icon: IconName::Sliders,
    },
    NavEntry {
        page: SettingsPage::About,
        label: "About",
        subtitle: "Versions, paths, diagnostics",
        icon: IconName::Info,
    },
];

/// Polarity filter for the bundled Strata theme catalog.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ThemeFilter {
    #[default]
    All,
    Light,
    Dark,
}

/// Complete state owned by the Unified Interactive Shell Settings window.
pub struct SettingsState {
    pub settings: LauncherSettings,
    pub settings_path: Option<PathBuf>,
    pub look: Look,
    pub omarchy_raw: Option<(String, String)>,
    pub window_active: bool,
    pub page: SettingsPage,
    pub search_query: TextEdit,
    pub theme_query: TextEdit,
    pub theme_filter: ThemeFilter,
    pub open_choice: Option<String>,
    pub font_picker: FontPickerState,
    pub roundness_field: NumberFieldState,
    pub bg_transparency: SliderFieldState,
    pub raised_transparency: SliderFieldState,
    pub unfocused_multiplier: SliderFieldState,
    pub menu_backdrop_dim: SliderFieldState,
    pub scrollbar_hover_width: SliderFieldState,
    pub glow_blur: SliderFieldState,
    pub glow_spread: SliderFieldState,
    pub glow_offset_x: SliderFieldState,
    pub glow_offset_y: SliderFieldState,
    pub shadow_blur: SliderFieldState,
    pub shadow_spread: SliderFieldState,
    pub shadow_offset_x: SliderFieldState,
    pub shadow_offset_y: SliderFieldState,
    pub page_bar: ScrollBar,
    pub theme_bar: ScrollBar,

    // Unified Shell Settings host bridge & cached snapshots (`WI-08`).
    pub host: Arc<dyn ShellSettingsHost>,
    pub shell_config: ShellConfig,
    pub shell_style: ShellStyleConfig,
    pub extensions: Vec<ExtensionSettingsDescriptor>,
    pub diagnostics: ShellDiagnostics,
    pub pinned_items: Vec<PinnedItemSummary>,
    pub selected_extension_id: Option<String>,
    pub expanded_tracebacks: BTreeSet<String>,
    pub text_edits: HashMap<String, TextEdit>,
    pub draft_edits: HashMap<String, TextEdit>,
    pub slider_fields: HashMap<String, SliderFieldState>,

    pub save_error: Option<String>,
    pub status_banner: Option<String>,
    pub(crate) app_handle: Option<AppHandle<Self>>,
    window_handle: Option<WindowHandle>,
    slot: Option<Arc<Mutex<Option<SettingsWindowHandle>>>>,
    standalone: bool,
    on_changed: Option<SettingsChangedHook>,
}

impl SettingsState {
    /// Creates an initialized settings state backed by [`StandaloneSettingsHost`].
    #[must_use]
    pub fn new(
        settings: LauncherSettings,
        settings_path: Option<PathBuf>,
        omarchy_raw: Option<(String, String)>,
        standalone: bool,
        on_changed: Option<SettingsChangedHook>,
    ) -> Self {
        Self::with_host(
            settings,
            settings_path,
            omarchy_raw,
            standalone,
            on_changed,
            Arc::new(StandaloneSettingsHost::new()),
            SettingsPage::Appearance,
        )
    }

    /// Creates an initialized settings state wired to an explicit [`ShellSettingsHost`].
    #[must_use]
    pub fn with_host(
        settings: LauncherSettings,
        settings_path: Option<PathBuf>,
        omarchy_raw: Option<(String, String)>,
        standalone: bool,
        on_changed: Option<SettingsChangedHook>,
        host: Arc<dyn ShellSettingsHost>,
        initial_page: SettingsPage,
    ) -> Self {
        let look = resolve_look(&settings, omarchy_raw.as_ref(), true);
        let roundness_range = Range::new(
            f64::from(CornerRoundness::MIN),
            f64::from(CornerRoundness::MAX),
            f64::from(CornerRoundness::STEP),
        );
        let percent_range = Range::new(
            f64::from(MIN_SURFACE_TRANSPARENCY),
            f64::from(MAX_SURFACE_TRANSPARENCY),
            1.0,
        )
        .page(10.0);
        let multiplier_range = Range::new(
            MIN_UNFOCUSED_TRANSPARENCY_MULTIPLIER,
            MAX_UNFOCUSED_TRANSPARENCY_MULTIPLIER,
            UNFOCUSED_TRANSPARENCY_MULTIPLIER_STEP,
        )
        .page(0.25);
        let blur_range =
            Range::new(f64::from(MIN_EFFECT_BLUR), f64::from(MAX_EFFECT_BLUR), 1.0).page(8.0);
        let spread_range = Range::new(
            f64::from(MIN_EFFECT_SPREAD),
            f64::from(MAX_EFFECT_SPREAD),
            1.0,
        )
        .page(4.0);
        let offset_range = Range::new(
            f64::from(MIN_EFFECT_OFFSET),
            f64::from(MAX_EFFECT_OFFSET),
            1.0,
        )
        .page(4.0);
        let backdrop_dim_range = Range::new(
            f64::from(MIN_MENU_BACKDROP_DIM),
            f64::from(MAX_MENU_BACKDROP_DIM),
            1.0,
        )
        .page(10.0);
        let scrollbar_width_range = Range::new(
            f64::from(MIN_SCROLLBAR_HOVER_WIDTH),
            f64::from(MAX_SCROLLBAR_HOVER_WIDTH),
            1.0,
        )
        .page(4.0);

        let shell_config = host.shell_config();
        let shell_style = host.shell_style();
        let extensions = host.list_extensions();
        let diagnostics = host.diagnostics();
        let pinned_items = host.pinned_items();
        let selected_extension_id = extensions.first().map(|e| e.id.clone());

        Self {
            roundness_field: NumberFieldState::new(
                f64::from(settings.corner_roundness.percent()),
                roundness_range,
            )
            .suffix("%"),
            bg_transparency: SliderFieldState::new(
                f64::from(settings.transparency.background_transparency),
                percent_range,
                "%",
            ),
            raised_transparency: SliderFieldState::new(
                f64::from(settings.transparency.raised_surface_transparency),
                percent_range,
                "%",
            ),
            unfocused_multiplier: SliderFieldState::new(
                settings.transparency.unfocused_multiplier,
                multiplier_range,
                "\u{00D7}",
            ),
            menu_backdrop_dim: SliderFieldState::new(
                f64::from(look.menu_backdrop_dim),
                backdrop_dim_range,
                "%",
            ),
            scrollbar_hover_width: SliderFieldState::new(
                f64::from(settings.scrollbar_hover_width.get()),
                scrollbar_width_range,
                "px",
            ),
            glow_blur: SliderFieldState::new(f64::from(look.effects.glow_blur), blur_range, "px"),
            glow_spread: SliderFieldState::new(
                f64::from(look.effects.glow_spread),
                spread_range,
                "px",
            ),
            glow_offset_x: SliderFieldState::new(
                f64::from(look.effects.glow_offset_x),
                offset_range,
                "px",
            ),
            glow_offset_y: SliderFieldState::new(
                f64::from(look.effects.glow_offset_y),
                offset_range,
                "px",
            ),
            shadow_blur: SliderFieldState::new(
                f64::from(look.effects.shadow_blur),
                blur_range,
                "px",
            ),
            shadow_spread: SliderFieldState::new(
                f64::from(look.effects.shadow_spread),
                spread_range,
                "px",
            ),
            shadow_offset_x: SliderFieldState::new(
                f64::from(look.effects.shadow_offset_x),
                offset_range,
                "px",
            ),
            shadow_offset_y: SliderFieldState::new(
                f64::from(look.effects.shadow_offset_y),
                offset_range,
                "px",
            ),
            page_bar: controls::settings_bar(),
            theme_bar: controls::settings_bar(),
            settings,
            settings_path,
            look,
            omarchy_raw,
            window_active: true,
            page: initial_page,
            search_query: TextEdit::new(""),
            theme_query: TextEdit::new(""),
            theme_filter: ThemeFilter::All,
            open_choice: None,
            font_picker: FontPickerState::new(),
            host,
            shell_config,
            shell_style,
            extensions,
            diagnostics,
            pinned_items,
            selected_extension_id,
            expanded_tracebacks: BTreeSet::new(),
            text_edits: HashMap::new(),
            draft_edits: HashMap::new(),
            slider_fields: HashMap::new(),
            save_error: None,
            status_banner: None,
            app_handle: None,
            window_handle: None,
            slot: None,
            standalone,
            on_changed,
        }
    }

    /// Loads live launcher settings and active Omarchy theme from disk with a standalone host.
    #[must_use]
    pub fn load_live(standalone: bool, on_changed: Option<SettingsChangedHook>) -> Self {
        Self::load_live_with_host(
            standalone,
            on_changed,
            Arc::new(StandaloneSettingsHost::new()),
            SettingsPage::Appearance,
        )
    }

    /// Loads live launcher settings and active Omarchy theme from disk wired to `host`.
    #[must_use]
    pub fn load_live_with_host(
        standalone: bool,
        on_changed: Option<SettingsChangedHook>,
        host: Arc<dyn ShellSettingsHost>,
        initial_page: SettingsPage,
    ) -> Self {
        let settings = LauncherSettings::load_live();
        let settings_path = LauncherSettings::default_path();
        let omarchy_raw = read_live_omarchy_raw();
        Self::with_host(
            settings,
            settings_path,
            omarchy_raw,
            standalone,
            on_changed,
            host,
            initial_page,
        )
    }

    /// Navigates to `page` and dismisses any open dropdown popovers.
    pub fn navigate_to(&mut self, page: SettingsPage) {
        self.page = page;
        self.open_choice = None;
        self.font_picker.close();
        self.page_bar.release();
        self.theme_bar.release();
    }

    /// Jumps directly to `WidgetsExtensions` with `ext_id` selected (used by Bar zone gear icons).
    pub fn open_extension_settings(&mut self, ext_id: &str) {
        self.selected_extension_id = Some(ext_id.to_owned());
        self.navigate_to(SettingsPage::WidgetsExtensions);
    }

    /// Re-fetches all shell config, style, extension, pin, and diagnostic snapshots from `self.host`.
    pub fn refresh_from_host(&mut self) {
        self.shell_config = self.host.shell_config();
        self.shell_style = self.host.shell_style();
        self.extensions = self.host.list_extensions();
        self.diagnostics = self.host.diagnostics();
        self.pinned_items = self.host.pinned_items();
        if self
            .selected_extension_id
            .as_deref()
            .is_none_or(|id| !self.extensions.iter().any(|e| e.id == id))
        {
            self.selected_extension_id = self.extensions.first().map(|e| e.id.clone());
        }
    }

    /// Returns `true` if `page` contains any setting matching the current global `search_query`.
    #[must_use]
    pub fn page_matches_search(&self, page: SettingsPage) -> bool {
        let needle = self.search_query.text.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return true;
        }
        match page {
            SettingsPage::Appearance => appearance::matches_search(&needle),
            SettingsPage::Bar => bar::matches_search(self, &needle),
            SettingsPage::Launcher => launcher::matches_search(self, &needle),
            SettingsPage::Notifications => notifications::matches_search(self, &needle),
            SettingsPage::WidgetsExtensions => extensions::matches_search(self, &needle),
            SettingsPage::SystemIntegrations => system::matches_search(self, &needle),
            SettingsPage::About => about::matches_search(self, &needle),
        }
    }

    /// Lists all [`SettingsPage`]s matching the current global `search_query`.
    #[must_use]
    pub fn matching_pages(&self) -> Vec<SettingsPage> {
        SettingsPage::ALL
            .into_iter()
            .filter(|&p| self.page_matches_search(p))
            .collect()
    }

    /// True when an active Omarchy theme is detected on disk.
    #[must_use]
    pub fn omarchy_available(&self) -> bool {
        self.omarchy_raw.is_some()
    }

    /// Active Omarchy theme slug if available.
    #[must_use]
    pub fn active_omarchy_slug(&self) -> Option<&str> {
        self.omarchy_raw.as_ref().map(|(slug, _)| slug.as_str())
    }

    /// Mutates launcher settings, normalizes, rebuilds the live [`Look`], persists to disk, and
    /// notifies the running launcher immediately.
    pub fn update_settings(&mut self, mutate: impl FnOnce(&mut LauncherSettings)) {
        mutate(&mut self.settings);
        self.settings = self.settings.clone().normalized();
        self.rebuild_look();
        self.sync_controls();
        self.persist();
        if let Some(hook) = &self.on_changed {
            hook(&self.settings);
        }
    }

    /// Toggles `"Follow theme atmosphere"`. Turning it OFF snapshots the currently resolved
    /// effective atmosphere into the flat [`LauncherSettings`] fields so there is zero visual jump.
    pub fn set_follow_theme_atmosphere(&mut self, enabled: bool) {
        if self.settings.theme_effect_presets == enabled {
            return;
        }
        if enabled {
            self.update_settings(|cfg| cfg.theme_effect_presets = true);
        } else {
            let fx = self.look.effects;
            let panel_border = self.look.panel_border;
            let hyprland_border = self.look.hyprland_border_enabled;
            let menu_backdrop_dim = self.look.menu_backdrop_dim;
            self.update_settings(|cfg| {
                cfg.element_glow = fx.glow_on;
                cfg.glow_blur = fx.glow_blur;
                cfg.glow_spread = fx.glow_spread;
                cfg.glow_offset_x = fx.glow_offset_x;
                cfg.glow_offset_y = fx.glow_offset_y;
                cfg.bar_glow = fx.bar_glow;
                cfg.element_shadow = fx.shadow_on;
                cfg.shadow_blur = fx.shadow_blur;
                cfg.shadow_spread = fx.shadow_spread;
                cfg.shadow_offset_x = fx.shadow_offset_x;
                cfg.shadow_offset_y = fx.shadow_offset_y;
                cfg.bar_shadow = fx.bar_shadow;
                cfg.panel_border = panel_border;
                cfg.hyprland_border = hyprland_border;
                cfg.bar_border = fx.bar_border;
                cfg.menu_backdrop_dim = menu_backdrop_dim;
                cfg.theme_effect_presets = false;
            });
        }
    }

    /// Clears all sparse atmosphere overrides so every surface follows the active theme's preset.
    pub fn reset_atmosphere_overrides(&mut self) {
        if self.settings.atmosphere_overrides.is_empty() {
            return;
        }
        self.update_settings(|cfg| cfg.atmosphere_overrides.clear());
    }

    /// Mutates one atmosphere setting: writes a sparse override when `theme_effect_presets` is
    /// active, or edits the flat [`LauncherSettings`] field in manual mode.
    pub fn update_atmosphere_setting(
        &mut self,
        apply_override: impl FnOnce(&mut AtmosphereOverrides, &ThemeAtmospherePreset),
        apply_flat: impl FnOnce(&mut LauncherSettings),
    ) {
        let preset = self.look.active_preset;
        self.update_settings(|cfg| {
            if cfg.theme_effect_presets {
                apply_override(&mut cfg.atmosphere_overrides, &preset);
            } else {
                apply_flat(cfg);
            }
        });
    }

    /// Mutates launcher settings and applies live Rune transaction updates such as font families.
    pub fn update_settings_tx(&mut self, tx: &mut Tx, mutate: impl FnOnce(&mut LauncherSettings)) {
        let prev_font = self.look.font.clone();
        self.update_settings(mutate);
        if self.look.font != prev_font {
            self.sync_font_families(tx);
        }
    }

    /// Updates `shell.toml` `[font] base-size` and persists via `self.host`.
    pub fn set_base_font_size(&mut self, base_size: f32) {
        let mut next = self.shell_style.clone();
        next.font.base_size = base_size.clamp(8.0, 28.0);
        self.commit_shell_style(next);
    }

    /// Updates a per-surface `shell.toml` border width and persists via `self.host`.
    pub fn set_surface_border_width(&mut self, surface: BorderSurface, width: Option<u32>) {
        let mut next = self.shell_style.clone();
        surface.set(&mut next, width);
        self.commit_shell_style(next);
    }

    /// Updates `bar.position` in `shell.json` and persists via `self.host`.
    pub fn set_bar_position(&mut self, pos: BarPosition) {
        let mut next = self.shell_config.clone();
        next.bar.position = pos;
        self.commit_shell_config(next);
    }

    /// Updates `bar.background` in `shell.json` and persists via `self.host`.
    pub fn set_bar_background(&mut self, bg: BarBackground) {
        let mut next = self.shell_config.clone();
        next.bar.background = bg;
        self.commit_shell_config(next);
    }

    /// Appends `widget_id` to `zone` in `bar.layout` and persists via `self.host`.
    ///
    /// Rejects blank/whitespace IDs and IDs already placed in any zone, returning `false` when
    /// skipped so the bar layout never accumulates duplicate or empty entries.
    pub fn add_widget_to_zone(&mut self, zone: BarZone, widget_id: &str) -> bool {
        let trimmed = widget_id.trim();
        if trimmed.is_empty() {
            return false;
        }
        if self.shell_config.bar.layout.find_entry(trimmed).is_some() {
            return false;
        }
        let mut next = self.shell_config.clone();
        next.bar
            .layout
            .zone_mut(zone)
            .push(WidgetEntry::new(trimmed));
        self.commit_shell_config(next);
        true
    }

    /// Removes the widget at `index` from `zone` in `bar.layout` and persists via `self.host`.
    pub fn remove_widget_from_zone(&mut self, zone: BarZone, index: usize) {
        let mut next = self.shell_config.clone();
        let list = next.bar.layout.zone_mut(zone);
        if index < list.len() {
            list.remove(index);
            self.commit_shell_config(next);
        }
    }

    /// Reorders the widget at `index` inside `zone` by `delta` (`-1` up, `+1` down).
    pub fn move_widget_in_zone(&mut self, zone: BarZone, index: usize, delta: isize) {
        let mut next = self.shell_config.clone();
        let list = next.bar.layout.zone_mut(zone);
        let Ok(target_isize) = isize::try_from(index) else {
            return;
        };
        let dest = target_isize + delta;
        if dest < 0 {
            return;
        }
        let Ok(dest_idx) = usize::try_from(dest) else {
            return;
        };
        if index < list.len() && dest_idx < list.len() && index != dest_idx {
            list.swap(index, dest_idx);
            self.commit_shell_config(next);
        }
    }

    /// Moves the widget at `index` from `from` zone to the end of `to` zone, preserving its inline
    /// settings map.
    pub fn move_widget_to_zone(&mut self, from: BarZone, index: usize, to: BarZone) {
        if from == to {
            return;
        }
        let mut next = self.shell_config.clone();
        let src = next.bar.layout.zone_mut(from);
        if index >= src.len() {
            return;
        }
        let entry = src.remove(index);
        next.bar.layout.zone_mut(to).push(entry);
        self.commit_shell_config(next);
    }

    /// Updates `idle.screensaver` and `idle.lock` in `shell.json`.
    pub fn set_idle_timeouts(&mut self, screensaver: u64, lock: u64) {
        let mut next = self.shell_config.clone();
        next.idle.screensaver = screensaver;
        next.idle.lock = lock;
        self.commit_shell_config(next);
    }

    /// Enables or disables a `.luau` extension via `self.host`.
    pub fn set_extension_enabled(&mut self, ext_id: &str, enabled: bool) {
        self.record_host_result(self.host.set_extension_enabled(ext_id, enabled), None);
        self.refresh_from_host();
    }

    /// Clears cached unfocused text inputs, draft inputs, and non-dragging sliders so reloads and
    /// resets immediately display fresh authoritative host values.
    pub fn clear_cached_editors(&mut self) {
        self.text_edits.retain(|_, ed| ed.focused);
        self.draft_edits.clear();
        self.slider_fields.retain(|_, sf| sf.slider.dragging());
    }

    /// Hot-reloads a single `.luau` extension via `self.host`.
    pub fn reload_extension(&mut self, ext_id: &str) {
        let msg = format!("Reloaded {ext_id}");
        self.record_host_result(self.host.reload_extension(ext_id), Some(msg));
        self.clear_cached_editors();
        self.refresh_from_host();
    }

    /// Updates one schema-driven setting value for `ext_id` via `self.host`.
    pub fn update_extension_setting(&mut self, ext_id: &str, key: &str, value: Value) {
        self.record_host_result(self.host.update_extension_setting(ext_id, key, value), None);
        self.refresh_from_host();
    }

    /// Toggles `bar-off` hidden state via `self.host`.
    pub fn set_bar_hidden(&mut self, hidden: bool) {
        self.record_host_result(self.host.set_bar_hidden(hidden), None);
        self.refresh_from_host();
    }

    /// Toggles floating bar mode & margins via `self.host`.
    pub fn set_floating_bar(&mut self, floating: bool, margin_x: f32, margin_y: f32) {
        self.record_host_result(
            self.host.set_floating_bar(floating, margin_x, margin_y),
            None,
        );
        self.refresh_from_host();
    }

    /// Toggles fullscreen click passthrough via `self.host`.
    pub fn set_fullscreen_passthrough(&mut self, enabled: bool) {
        self.record_host_result(self.host.set_fullscreen_passthrough(enabled), None);
        self.refresh_from_host();
    }

    /// Toggles display cutout adaptation via `self.host`.
    pub fn set_display_cutouts_enabled(&mut self, enabled: bool) {
        self.record_host_result(self.host.set_display_cutouts_enabled(enabled), None);
        self.refresh_from_host();
    }

    /// Persists updated native [`NotificationsConfig`] into `shell.json` via `self.host`.
    pub fn set_notifications_config(&mut self, next_notif: NotificationsConfig) {
        let mut next = self.shell_config.clone();
        next.notifications = Some(next_notif.clamped());
        self.record_host_result(self.host.update_shell_config(next), None);
        self.refresh_from_host();
    }

    /// Removes `app_name` (case-insensitively) from `notifications.muted_apps` and persists.
    pub fn remove_muted_notification_app(&mut self, app_name: &str) {
        let mut next_notif = self.shell_config.effective_notifications();
        let needle = app_name.trim();
        next_notif.muted_apps.retain(|a| {
            let trimmed = a.trim();
            !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case(needle)
        });
        self.set_notifications_config(next_notif);
    }

    /// Sends a sample test notification card via `self.host`.
    pub fn send_test_notification(&mut self) {
        let res = self.host.send_test_notification().map(|_| ());
        self.record_host_result(res, Some("Sent test notification".to_owned()));
        self.refresh_from_host();
    }

    /// Updates Hyprland geometry mirroring preferences via `self.host`.
    pub fn set_mirror_hyprland(&mut self, rounding: bool, animations: bool) {
        self.record_host_result(self.host.set_mirror_hyprland(rounding, animations), None);
        self.refresh_from_host();
    }

    /// Updates launcher top-inset mode (`auto` vs custom `px`) via `self.host`.
    pub fn set_launcher_top_inset(&mut self, auto: bool, px: f32) {
        self.record_host_result(self.host.set_launcher_top_inset(auto, px), None);
        self.refresh_from_host();
    }

    /// Toggles legacy startmenu compat socket preference via `self.host`.
    pub fn set_compat_startmenu_socket(&mut self, enabled: bool) {
        self.record_host_result(self.host.set_compat_startmenu_socket(enabled), None);
        self.refresh_from_host();
    }

    /// Unpins a launcher item from `pins.toml` via `self.host`.
    pub fn unpin_launcher_item(&mut self, id: &str) {
        self.record_host_result(self.host.unpin_launcher_item(id), None);
        self.refresh_from_host();
    }

    /// Reloads `omarchy-menu.jsonc` & launcher providers via `self.host`.
    pub fn reload_launcher_menu(&mut self) {
        self.record_host_result(
            self.host.reload_launcher_menu(),
            Some("Reloaded omarchy-menu.jsonc".to_owned()),
        );
        self.refresh_from_host();
    }

    /// Reloads all extensions, configs, and launcher sources via `self.host`.
    pub fn reload_all(&mut self) {
        self.record_host_result(
            self.host.reload_all(),
            Some("Reloaded all extensions & configuration".to_owned()),
        );
        self.clear_cached_editors();
        self.refresh_from_host();
    }

    /// Resets defaults globally or for a named page via `self.host`.
    pub fn reset_defaults(&mut self, page: Option<&str>) {
        if page.is_none() || page == Some("appearance") {
            self.update_settings(|cfg| *cfg = LauncherSettings::fresh_user_defaults());
        }
        self.record_host_result(
            self.host.reset_defaults(page),
            Some("Restored default settings".to_owned()),
        );
        self.clear_cached_editors();
        self.refresh_from_host();
    }

    fn commit_shell_config(&mut self, next: ShellConfig) {
        self.record_host_result(self.host.update_shell_config(next), None);
        self.refresh_from_host();
    }

    fn commit_shell_style(&mut self, next: ShellStyleConfig) {
        self.record_host_result(self.host.update_shell_style(next), None);
        self.refresh_from_host();
    }

    fn record_host_result(&mut self, result: Result<(), String>, ok_banner: Option<String>) {
        match result {
            Ok(()) => {
                self.save_error = None;
                self.status_banner = ok_banner;
            }
            Err(err) => {
                tracing::warn!(error = %err, "shell settings host mutation failed");
                self.save_error = Some(err);
                self.status_banner = None;
            }
        }
    }

    /// Applies the active [`Look`]'s font families to Rune (allowing an embedding shell host to
    /// preserve registered Nerd Font fallback families).
    pub fn sync_font_families(&self, tx: &mut Tx) {
        if let Some((sans, mono)) = self
            .host
            .resolve_font_families(self.settings.interface_font.as_deref())
        {
            tx.set_font_families(sans, mono);
        } else {
            let (sans, mono) = self.look.font_families();
            tx.set_font_families(sans, mono);
        }
    }

    /// Updates window activation state so the unfocused transparency multiplier applies live.
    pub fn set_window_active(&mut self, active: bool) {
        if self.window_active == active {
            return;
        }
        self.window_active = active;
        self.rebuild_look();
    }

    fn sync_controls(&mut self) {
        self.roundness_field
            .sync(f64::from(self.settings.corner_roundness.percent()));
        self.bg_transparency.sync(f64::from(
            self.settings.transparency.background_transparency,
        ));
        self.raised_transparency.sync(f64::from(
            self.settings.transparency.raised_surface_transparency,
        ));
        self.unfocused_multiplier
            .sync(self.settings.transparency.unfocused_multiplier);
        self.menu_backdrop_dim
            .sync(f64::from(self.look.menu_backdrop_dim));
        self.scrollbar_hover_width
            .sync(f64::from(self.settings.scrollbar_hover_width.get()));
        self.glow_blur.sync(f64::from(self.look.effects.glow_blur));
        self.glow_spread
            .sync(f64::from(self.look.effects.glow_spread));
        self.glow_offset_x
            .sync(f64::from(self.look.effects.glow_offset_x));
        self.glow_offset_y
            .sync(f64::from(self.look.effects.glow_offset_y));
        self.shadow_blur
            .sync(f64::from(self.look.effects.shadow_blur));
        self.shadow_spread
            .sync(f64::from(self.look.effects.shadow_spread));
        self.shadow_offset_x
            .sync(f64::from(self.look.effects.shadow_offset_x));
        self.shadow_offset_y
            .sync(f64::from(self.look.effects.shadow_offset_y));
    }

    fn rebuild_look(&mut self) {
        self.look = resolve_look(
            &self.settings,
            self.omarchy_raw.as_ref(),
            self.window_active,
        );
    }

    fn persist(&mut self) {
        let result = match &self.settings_path {
            Some(path) => self.settings.save_to(path),
            None => return,
        };
        match result {
            Ok(()) => {
                self.save_error = None;
            }
            Err(err) => {
                tracing::error!(error = %err, "failed to save launcher settings");
                self.save_error = Some(format!("Could not save settings: {err}"));
            }
        }
    }

    /// Closes only the Settings window (or exits the process in standalone mode).
    pub fn close(&mut self, tx: &mut Tx) {
        self.open_choice = None;
        self.font_picker.close();
        if self.standalone {
            tx.quit();
            return;
        }
        if let Some(slot) = &self.slot
            && let Ok(mut guard) = slot.lock()
        {
            *guard = None;
        }
        if let Some(handle) = self.window_handle.take() {
            handle.close();
        }
    }

    /// Commits numeric inputs when they lose focus and drains background font discovery.
    pub fn poll(&mut self, tx: &mut Tx) -> bool {
        let mut changed = font_picker::drain_loaded(self, tx);

        if let Some(moved) = self.roundness_field.poll_blur() {
            changed = true;
            if let Some(v) = moved {
                appearance::apply_corner_roundness(self, v, tx);
            }
        }
        if let Some(moved) = self.bg_transparency.field.poll_blur() {
            changed = true;
            if let Some(v) = moved {
                self.bg_transparency.set_from_field(v);
                appearance::apply_background_transparency(self, v, tx);
            }
        }
        if let Some(moved) = self.raised_transparency.field.poll_blur() {
            changed = true;
            if let Some(v) = moved {
                self.raised_transparency.set_from_field(v);
                appearance::apply_raised_transparency(self, v, tx);
            }
        }
        if let Some(moved) = self.unfocused_multiplier.field.poll_blur() {
            changed = true;
            if let Some(v) = moved {
                self.unfocused_multiplier.set_from_field(v);
                appearance::apply_unfocused_multiplier(self, v, tx);
            }
        }
        if let Some(moved) = self.menu_backdrop_dim.field.poll_blur() {
            changed = true;
            if let Some(v) = moved {
                self.menu_backdrop_dim.set_from_field(v);
                appearance::apply_menu_backdrop_dim(self, v, tx);
            }
        }
        if let Some(moved) = self.scrollbar_hover_width.field.poll_blur() {
            changed = true;
            if let Some(v) = moved {
                self.scrollbar_hover_width.set_from_field(v);
                appearance::apply_scrollbar_hover_width(self, v, tx);
            }
        }
        if let Some(moved) = self.glow_blur.field.poll_blur() {
            changed = true;
            if let Some(v) = moved {
                self.glow_blur.set_from_field(v);
                appearance::apply_glow_blur(self, v, tx);
            }
        }
        if let Some(moved) = self.glow_spread.field.poll_blur() {
            changed = true;
            if let Some(v) = moved {
                self.glow_spread.set_from_field(v);
                appearance::apply_glow_spread(self, v, tx);
            }
        }
        if let Some(moved) = self.glow_offset_x.field.poll_blur() {
            changed = true;
            if let Some(v) = moved {
                self.glow_offset_x.set_from_field(v);
                appearance::apply_glow_offset_x(self, v, tx);
            }
        }
        if let Some(moved) = self.glow_offset_y.field.poll_blur() {
            changed = true;
            if let Some(v) = moved {
                self.glow_offset_y.set_from_field(v);
                appearance::apply_glow_offset_y(self, v, tx);
            }
        }
        if let Some(moved) = self.shadow_blur.field.poll_blur() {
            changed = true;
            if let Some(v) = moved {
                self.shadow_blur.set_from_field(v);
                appearance::apply_shadow_blur(self, v, tx);
            }
        }
        if let Some(moved) = self.shadow_spread.field.poll_blur() {
            changed = true;
            if let Some(v) = moved {
                self.shadow_spread.set_from_field(v);
                appearance::apply_shadow_spread(self, v, tx);
            }
        }
        if let Some(moved) = self.shadow_offset_x.field.poll_blur() {
            changed = true;
            if let Some(v) = moved {
                self.shadow_offset_x.set_from_field(v);
                appearance::apply_shadow_offset_x(self, v, tx);
            }
        }
        if let Some(moved) = self.shadow_offset_y.field.poll_blur() {
            changed = true;
            if let Some(v) = moved {
                self.shadow_offset_y.set_from_field(v);
                appearance::apply_shadow_offset_y(self, v, tx);
            }
        }

        changed
    }

    /// Window-level key handler (`Esc` closes popovers or the Settings window).
    pub fn handle_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        if ev.key == Key::Escape && !tx.key_repeat() {
            if self.font_picker.close_open_popover(true, tx) {
                return true;
            }
            if self.open_choice.is_some() {
                self.open_choice = None;
                return true;
            }
            self.close(tx);
            return true;
        }
        false
    }
}

fn resolve_look(
    settings: &LauncherSettings,
    omarchy_raw: Option<&(String, String)>,
    window_active: bool,
) -> Look {
    let raw = omarchy_raw.map(|(slug, colors)| (slug.as_str(), colors.as_str()));
    Look::resolve(settings, raw, window_active)
}

/// Opens (or focuses if already open) the Settings window inside an active Rune loop using the
/// default [`StandaloneSettingsHost`].
pub fn open_settings_window(
    slot: &Arc<Mutex<Option<SettingsWindowHandle>>>,
    on_changed: SettingsChangedHook,
) {
    open_settings_window_with_host(
        slot,
        on_changed,
        Arc::new(StandaloneSettingsHost::new()),
        SettingsPage::Appearance,
    );
}

/// Opens (or focuses if already open) the Unified Shell Settings window inside an active Rune loop
/// wired to `host` and targeting `initial_page` (navigating live if already open).
///
/// Must be called on the Rune UI thread.
pub fn open_settings_window_with_host(
    slot: &Arc<Mutex<Option<SettingsWindowHandle>>>,
    on_changed: SettingsChangedHook,
    host: Arc<dyn ShellSettingsHost>,
    initial_page: SettingsPage,
) {
    if let Ok(mut guard) = slot.lock()
        && let Some(existing) = guard.as_ref()
    {
        if existing.is_ready() {
            existing.focus_page(initial_page);
            return;
        }
        *guard = None;
    }

    let mut state = SettingsState::load_live_with_host(false, Some(on_changed), host, initial_page);
    state.slot = Some(Arc::clone(slot));

    let app = App::new(AppSpec {
        fonts: startmenu_style::BUNDLED_FONTS,
        poll: Some(poll_settings),
        on_key: Some(on_settings_key),
        families: FAMILIES,
        ..AppSpec::new(
            "RuneShell Settings",
            (SETTINGS_WIDTH, SETTINGS_HEIGHT),
            unused_state,
            view,
        )
    })
    .window_options(WindowOptions {
        transparent: true,
        ..WindowOptions::default()
    })
    .on_close(on_window_closed)
    .args(std::iter::empty::<String>());

    let app_handle = app.handle();
    let app_for_slot = app_handle.clone();
    let app_for_created = app_handle.clone();
    state.app_handle = Some(app_handle.clone());
    let slot_for_created = Arc::clone(slot);
    let spec = WindowSpec::from_app("runeshell-settings", app)
        .state(state)
        .on_created(move |window: WindowHandle| {
            let win_for_state = window.clone();
            app_handle.update(move |s, tx| {
                s.window_handle = Some(win_for_state);
                s.sync_font_families(tx);
            });
            if let Ok(mut guard) = slot_for_created.lock() {
                *guard = Some(SettingsWindowHandle {
                    window,
                    app: app_for_created.clone(),
                });
            }
        });

    let handle = rune::open_window(spec);
    if let Ok(mut guard) = slot.lock() {
        *guard = Some(SettingsWindowHandle {
            window: handle,
            app: app_for_slot,
        });
    }
}

/// Runs the Unified Shell Settings window as a standalone process.
///
/// # Errors
/// Returns an error if the Rune event loop fails to start.
pub fn run_settings() -> Result<()> {
    rune::set_app_id(APP_ID);

    let app = App::new(AppSpec {
        fonts: startmenu_style::BUNDLED_FONTS,
        poll: Some(poll_settings),
        on_key: Some(on_settings_key),
        families: FAMILIES,
        ..AppSpec::new(
            "RuneShell Settings",
            (SETTINGS_WIDTH, SETTINGS_HEIGHT),
            unused_state,
            view,
        )
    })
    .window_options(WindowOptions {
        transparent: true,
        ..WindowOptions::default()
    })
    .args(std::iter::empty::<String>());

    let handle = app.handle();
    let handle_for_init = handle.clone();
    let app = app.init(move || {
        let mut state = SettingsState::load_live(true, None);
        state.app_handle = Some(handle_for_init);
        state
    });

    handle.update(|s, tx| s.sync_font_families(tx));

    app.try_run()
        .map_err(|err| anyhow!("settings window exited with error: {err}"))
}

fn unused_state() -> SettingsState {
    unreachable!("SettingsState is supplied via WindowSpec::state or App::init")
}

fn poll_settings(state: &mut SettingsState, _clock: f64, tx: &mut Tx) -> bool {
    state.poll(tx)
}

fn on_settings_key(state: &mut SettingsState, ev: &KeyEvent, tx: &mut Tx) -> bool {
    state.handle_key(ev, tx)
}

fn on_window_closed(state: &mut SettingsState, _tx: &mut Tx) {
    state.window_handle = None;
    if let Some(slot) = &state.slot
        && let Ok(mut guard) = slot.lock()
    {
        *guard = None;
    }
}

/// Renders the complete Strata-modeled Unified Shell Settings window view.
pub fn view(state: &SettingsState, _cx: &mut Cx<SettingsState>) -> El {
    let look = &state.look;
    let kit = &look.kit;
    let mut menu_layer = Vec::new();

    let rail = build_rail(state, look);
    let main_col = build_main_column(state, look, &mut menu_layer);

    let mut root = row()
        .key("startmenu-settings-root")
        .role("dialog")
        .label("RuneShell Settings")
        .w_full()
        .h_full()
        .fill(kit.c.bg_base)
        .on_window_focus(|s: &mut SettingsState, active: bool, _tx: &mut Tx| {
            s.set_window_active(active);
        })
        .child(rail)
        .child(main_col);

    if look.transparency.frosted_glass {
        root = root.backdrop_blur(look.transparency.backdrop_blur);
    }

    if menu_layer.is_empty() {
        root
    } else {
        el().w_full().h_full().child(root).children(menu_layer)
    }
}

fn build_rail(state: &SettingsState, look: &Look) -> El {
    let searching = !state.search_query.text.trim().is_empty();
    let mut nav_items = col()
        .w_full()
        .min_w(0.0)
        .px(look.space.lg)
        .pb(look.space.xl)
        .gap(look.space.xs);

    for entry in &NAV_ENTRIES {
        let matched = state.page_matches_search(entry.page);
        nav_items = nav_items.child(nav_button(state, look, entry, searching, matched));
    }

    let search = col().w_full().px(look.space.lg).pb(2.0).child(search_field(
        state,
        look,
        "settings-search",
        "Search all settings",
        |s| &s.search_query,
        |s| &mut s.search_query,
        None,
    ));

    col()
        .key("settings-rail")
        .w(RAIL_WIDTH)
        .h_full()
        .min_h(0.0)
        .pt(look.space.xl)
        .gap(look.space.lg)
        .fill(look.kit.c.layer_01)
        .border_sides([0.0, 1.0, 0.0, 0.0], panel_border(look))
        .child(
            text("SHELL SETTINGS")
                .font(controls::section_heading_font(look))
                .color(look.kit.c.text_muted)
                .px(look.space.lg + 10.0)
                .pt(2.0),
        )
        .child(search)
        .child(nav_items)
}

fn nav_button(
    state: &SettingsState,
    look: &Look,
    entry: &NavEntry,
    searching: bool,
    matched: bool,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let active = state.page == entry.page;
    let (fill, hover, icon_color, title_color, sub_color) = if active {
        (
            kit.alpha(c.bg_accent, 0.14),
            kit.alpha(c.bg_accent, 0.18),
            c.icon_accent,
            c.text_base,
            kit.alpha(c.text_base, 0.78),
        )
    } else {
        (
            Color::TRANSPARENT,
            c.hover,
            kit.alpha(c.icon_accent, 0.65),
            c.text_muted,
            c.text_muted,
        )
    };
    let page = entry.page;

    let mut btn = row()
        .key(format!("settings-nav-{}", entry.page.key()))
        .role("button")
        .label(entry.label.to_owned())
        .w_full()
        .min_h(46.0)
        .px(11.0)
        .py(7.0)
        .gap(10.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(fill)
        .hover(hover)
        .press(c.pressed)
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .cursor(Cursor::Pointer)
        .press_on_return()
        .on_press_tx(move |s: &mut SettingsState, _| {
            s.navigate_to(page);
        })
        .child(look.icon_el(entry.icon, 18.0, icon_color))
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text(entry.label.to_owned())
                        .font(controls::row_title_font(look))
                        .color(title_color)
                        .truncate()
                        .a11y_hidden(),
                )
                .child(
                    text(entry.subtitle.to_owned())
                        .font(controls::row_desc_font(look))
                        .color(sub_color)
                        .truncate()
                        .a11y_hidden(),
                ),
        );

    if searching && matched {
        btn = btn.child(badge_pill(look, "Match", BadgeTone::Accent));
    } else if searching && !matched {
        btn = btn.layer_opacity(0.45);
    }

    btn
}

fn build_main_column(state: &SettingsState, look: &Look, menu_layer: &mut Vec<El>) -> El {
    let kit = &look.kit;
    let c = &kit.c;

    let close_btn = el()
        .key("settings-close")
        .role("button")
        .label("Close settings")
        .size(28.0, 28.0)
        .center()
        .radius(kit.radius.sm)
        .fill(Color::TRANSPARENT)
        .hover(c.hover)
        .press(c.pressed)
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .cursor(Cursor::Pointer)
        .press_on_return()
        .on_press_tx(|s: &mut SettingsState, tx: &mut Tx| s.close(tx))
        .child(look.icon_el(IconName::Close, 18.0, kit.alpha(c.icon_accent, 0.65)));

    let topbar = row()
        .w_full()
        .pl(24.0)
        .pr(12.0)
        .py(12.0)
        .gap(look.space.md)
        .items_center()
        .border_sides([0.0, 0.0, 1.0, 0.0], panel_border(look))
        .child(
            text(state.page.title().to_owned())
                .font(controls::page_title_font(look))
                .color(c.text_base)
                .grow(1.0),
        )
        .child(close_btn);

    let mut content = match state.page {
        SettingsPage::Appearance => appearance::build(state, menu_layer),
        SettingsPage::Bar => bar::build(state, menu_layer),
        SettingsPage::Launcher => launcher::build(state),
        SettingsPage::Notifications => notifications::build(state, menu_layer),
        SettingsPage::WidgetsExtensions => extensions::build(state, menu_layer),
        SettingsPage::SystemIntegrations => system::build(state),
        SettingsPage::About => about::build(state),
    };

    if let Some(banner) = &state.status_banner {
        content.insert(
            0,
            row()
                .w_full()
                .mb(12.0)
                .px(14.0)
                .py(10.0)
                .radius(look.round(8.0))
                .fill(kit.alpha(c.bg_accent, 0.14))
                .border(1.0, kit.alpha(c.bg_accent, 0.45))
                .child(text(banner.clone()).font(kit.ty.small).color(c.text_accent)),
        );
    }

    if let Some(err) = &state.save_error {
        content.insert(
            0,
            row()
                .w_full()
                .mb(16.0)
                .px(14.0)
                .py(10.0)
                .radius(look.round(8.0))
                .fill(c.danger.bg)
                .border(1.0, c.danger.border)
                .child(text(err.clone()).font(kit.ty.small).color(c.danger.fg)),
        );
    }

    let body_inner = if content.is_empty() {
        let other_matches: Vec<SettingsPage> = state
            .matching_pages()
            .into_iter()
            .filter(|&p| p != state.page)
            .collect();
        let hint = if other_matches.is_empty() {
            "No settings match your search.".to_owned()
        } else {
            let names: Vec<&str> = other_matches.into_iter().map(SettingsPage::title).collect();
            format!(
                "No matches on this page. Matching sections found in: {}",
                names.join(", ")
            )
        };
        col()
            .w_full()
            .py(48.0)
            .px(24.0)
            .items_center()
            .child(text(hint).font(kit.ty.ui).color(c.text_muted).wrap())
    } else {
        col()
            .w_full()
            .min_w(0.0)
            .px(32.0)
            .pt(24.0)
            .pb(40.0)
            .children(content)
    };

    let viewport = col()
        .key("settings-page-scroll")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .on_scroll_offset(state.page_bar.watch())
        .child(body_inner);

    let scrolled = bounded_scroll_with_bar::<SettingsState>(
        viewport,
        &state.page_bar,
        "settings-page-scrollbar",
        "settings-page-scroll",
        controls::settings_bar_look(
            look,
            controls::SCROLLBAR_EDGE_INSET,
            controls::SCROLLBAR_END_INSET,
        ),
    )
    .grow(1.0);

    col()
        .w_full()
        .grow(1.0)
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .child(topbar)
        .child(scrolled)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use serde_json::{Map, json};
    use startmenu_style::{LauncherLayout, OmarchyVariant, PinnedLayout, ThemeMode};

    use super::extensions::{RenderedControlKind, control_kind_for_field};
    use super::*;

    #[test]
    fn settings_window_renders_updates_and_persists() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("settings.toml");
        let notified = Arc::new(AtomicUsize::new(0));
        let notified_hook = Arc::clone(&notified);

        let omarchy = Some((
            "mirai".to_owned(),
            "mode = \"dark\"\nbackground = \"#071114\"\nforeground = \"#cde3e0\"\naccent = \"#3ee0e8\"\n"
                .to_owned(),
        ));
        let state = SettingsState::new(
            LauncherSettings::default(),
            Some(path.clone()),
            omarchy,
            true,
            Some(Arc::new(move |_| {
                notified_hook.fetch_add(1, Ordering::Relaxed);
            })),
        );

        let mut rt = rune::Runtime::new(
            state,
            view,
            (SETTINGS_WIDTH, SETTINGS_HEIGHT),
            rune::Env::new(false, 1.0),
        );
        rt.frame(1.0 / 60.0);

        // Update corner roundness, pinned layout, transparency, and switch to a bundled Strata theme.
        rt.state.update_settings(|cfg| {
            cfg.mode = ThemeMode::Theme;
            cfg.theme = "tokyo-night".to_owned();
            cfg.pinned_layout = PinnedLayout::List;
            cfg.launcher_layout = LauncherLayout::Omacast;
            cfg.corner_roundness = CornerRoundness::new(100);
            cfg.transparency.enabled = true;
            cfg.transparency.background_transparency = 22;
            cfg.transparency.raised_surface_transparency = 14;
            cfg.transparency.frosted_glass = true;
            cfg.transparency.unfocused_multiplier = 1.4;
        });
        rt.frame(1.0 / 60.0);

        assert_eq!(notified.load(Ordering::Relaxed), 1);
        assert_eq!(rt.state.look.pinned_layout, PinnedLayout::List);
        assert_eq!(rt.state.look.launcher_layout, LauncherLayout::Omacast);
        assert!(rt.state.look.transparency.enabled);
        assert!(rt.state.look.transparency.frosted_glass);
        assert!((rt.state.look.roundness - 1.0).abs() < 0.001);

        // Verify persistence roundtrip.
        let persisted = LauncherSettings::load_from(&path);
        assert_eq!(persisted.mode, ThemeMode::Theme);
        assert_eq!(persisted.theme, "tokyo-night");
        assert_eq!(persisted.pinned_layout, PinnedLayout::List);
        assert_eq!(persisted.launcher_layout, LauncherLayout::Omacast);
        assert_eq!(persisted.corner_roundness.percent(), 100);
        assert!(persisted.transparency.enabled);
        assert_eq!(persisted.transparency.background_transparency, 22);
        assert_eq!(persisted.transparency.raised_surface_transparency, 14);

        // Switch back to Omarchy Contrast variant and render all 6 pages cleanly.
        rt.state.update_settings(|cfg| {
            cfg.mode = ThemeMode::Omarchy;
            cfg.set_omarchy_variant("mirai", OmarchyVariant::Contrast);
        });
        rt.state.set_window_active(false);
        for page in SettingsPage::ALL {
            rt.state.navigate_to(page);
            rt.frame(1.0 / 60.0);
        }
    }

    #[test]
    fn omacast_dialog_switch_toggles_launcher_layout_end_to_end() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("settings.toml");
        let state = SettingsState::new(
            LauncherSettings::default(),
            Some(path.clone()),
            None,
            true,
            None,
        );
        let mut rt = rune::Runtime::new(
            state,
            view,
            (SETTINGS_WIDTH, SETTINGS_HEIGHT),
            rune::Env::new(false, 1.0),
        );
        rt.state.search_query = TextEdit::new("omacast");
        rt.frame(1.0 / 60.0);

        let switch_rect = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("settings-switch-omacast-dialog"))
            .map(|e| e.rect)
            .expect("expected settings-switch-omacast-dialog");
        let cx = switch_rect[0] + switch_rect[2] * 0.5;
        let cy = switch_rect[1] + switch_rect[3] * 0.5;

        assert_eq!(rt.state.settings.launcher_layout, LauncherLayout::StartMenu);
        rt.pointer_down(cx, cy);
        rt.pointer_up(cx, cy);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.settings.launcher_layout, LauncherLayout::Omacast);
        assert_eq!(
            LauncherSettings::load_from(&path).launcher_layout,
            LauncherLayout::Omacast
        );

        rt.pointer_down(cx, cy);
        rt.pointer_up(cx, cy);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.settings.launcher_layout, LauncherLayout::StartMenu);
        assert_eq!(
            LauncherSettings::load_from(&path).launcher_layout,
            LauncherLayout::StartMenu
        );
    }

    #[test]
    fn hyprland_border_switch_toggles_and_persists() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("settings.toml");
        let state = SettingsState::new(
            LauncherSettings::default(),
            Some(path.clone()),
            None,
            true,
            None,
        );
        let mut rt = rune::Runtime::new(
            state,
            view,
            (SETTINGS_WIDTH, SETTINGS_HEIGHT),
            rune::Env::new(false, 1.0),
        );
        rt.state.search_query = TextEdit::new("hyprland border");
        rt.frame(1.0 / 60.0);

        let switch_rect = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("settings-switch-hyprland-border"))
            .map(|e| e.rect)
            .expect("expected settings-switch-hyprland-border");
        let cx = switch_rect[0] + switch_rect[2] * 0.5;
        let cy = switch_rect[1] + switch_rect[3] * 0.5;

        assert!(rt.state.settings.hyprland_border);
        assert!(rt.state.look.hyprland_border.is_some());
        rt.pointer_down(cx, cy);
        rt.pointer_up(cx, cy);
        rt.frame(1.0 / 60.0);
        assert!(!rt.state.settings.hyprland_border);
        assert!(rt.state.look.hyprland_border.is_none());
        assert!(!LauncherSettings::load_from(&path).hyprland_border);
    }

    #[test]
    fn font_picker_options_sort_dedup_preserve_custom_and_filter() {
        let installed = startmenu_style::font_choices(
            [
                "Noto Sans",
                "DejaVu Serif",
                "dejavu serif",
                "Fira Sans",
                "Cantarell",
                "IBM Plex Sans",
            ]
            .map(str::to_owned),
        );
        let with_missing = font_picker::build_options(&installed, Some("Legacy Custom Font"));
        assert_eq!(
            with_missing,
            vec![
                None,
                Some("Cantarell".into()),
                Some("DejaVu Serif".into()),
                Some("Fira Sans".into()),
                Some("IBM Plex Sans".into()),
                Some("Legacy Custom Font".into()),
                Some("Noto Sans".into()),
            ]
        );
        assert_eq!(
            font_picker::filter_options(&with_missing, "  SANS ", "Default"),
            vec![
                Some("Fira Sans".into()),
                Some("IBM Plex Sans".into()),
                Some("Noto Sans".into()),
            ]
        );
        assert_eq!(
            font_picker::filter_options(&with_missing, "def", "Default"),
            vec![None]
        );
        assert!(font_picker::filter_options(&with_missing, "zzznomatch", "Default").is_empty());
    }

    #[test]
    fn interface_font_picker_loads_filters_switches_and_persists_end_to_end() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("settings.toml");
        let calls = Arc::new(AtomicUsize::new(0));
        let loader_calls = Arc::clone(&calls);

        let mut state = SettingsState::new(
            LauncherSettings::default(),
            Some(path.clone()),
            None,
            true,
            None,
        );
        state.font_picker.set_loader(Arc::new(move || {
            loader_calls.fetch_add(1, Ordering::SeqCst);
            vec![
                "Noto Sans".to_owned(),
                "IBM Plex Sans".to_owned(),
                "Fira Sans".to_owned(),
            ]
        }));
        state.search_query = TextEdit::new("interface font");

        let mut rt = rune::Runtime::new(
            state,
            view,
            (SETTINGS_WIDTH, SETTINGS_HEIGHT),
            rune::Env::new(false, 1.0),
        );
        rt.poll = Some(poll_settings);
        rt.on_key = Some(on_settings_key);
        rt.frame(1.0 / 60.0);

        let click_key = |rt: &mut rune::Runtime<SettingsState>, key: &str| {
            let rect = rt
                .elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some(key))
                .map(|e| e.rect)
                .unwrap_or_else(|| panic!("expected element `{key}`"));
            let cx = rect[0] + rect[2] * 0.5;
            let cy = rect[1] + rect[3] * 0.5;
            rt.pointer_down(cx, cy);
            rt.pointer_up(cx, cy);
            rt.frame(1.0 / 60.0);
        };

        click_key(&mut rt, font_picker::TOGGLE_KEY);
        assert!(rt.state.font_picker.is_open());
        for _ in 0..100 {
            rt.frame(1.0 / 60.0);
            if rt.state.font_picker.is_loaded() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(rt.state.font_picker.is_loaded());
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let press_key = |rt: &mut rune::Runtime<SettingsState>, key: Key| {
            rt.key(KeyEvent {
                key,
                mods: rune::Mods::default(),
            });
            rt.frame(1.0 / 60.0);
        };

        press_key(&mut rt, Key::Escape);
        assert!(!rt.state.font_picker.is_open());

        click_key(&mut rt, font_picker::TOGGLE_KEY);
        assert!(rt.state.font_picker.is_open());
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        press_key(&mut rt, Key::Down);
        press_key(&mut rt, Key::Down);
        press_key(&mut rt, Key::Enter);

        assert!(!rt.state.font_picker.is_open());
        assert_eq!(
            rt.state.settings.interface_font.as_deref(),
            Some("IBM Plex Sans")
        );
        assert_eq!(
            rt.font_families(),
            (
                "\"IBM Plex Sans\", JetBrainsMono Nerd Font",
                "JetBrainsMono Nerd Font"
            )
        );
        let saved_raw = std::fs::read_to_string(&path).expect("read saved settings");
        assert!(saved_raw.contains("interface_font = \"IBM Plex Sans\""));

        click_key(&mut rt, font_picker::TOGGLE_KEY);
        click_key(&mut rt, &font_picker::option_key(0));
        assert_eq!(rt.state.settings.interface_font, None);
        assert_eq!(rt.font_families(), FAMILIES);
        let cleared_raw = std::fs::read_to_string(&path).expect("read cleared settings");
        assert!(!cleared_raw.contains("interface_font"));
    }

    #[test]
    fn unified_settings_navigates_all_six_pages_and_filters_global_search() {
        let host = Arc::new(StandaloneSettingsHost::new());
        let state = SettingsState::with_host(
            LauncherSettings::default(),
            None,
            None,
            true,
            None,
            host,
            SettingsPage::Appearance,
        );
        let mut rt = rune::Runtime::new(
            state,
            view,
            (SETTINGS_WIDTH, SETTINGS_HEIGHT),
            rune::Env::new(false, 1.0),
        );
        rt.frame(1.0 / 60.0);

        // Verify all 6 left-rail navigation buttons are rendered and clickable.
        for page in SettingsPage::ALL {
            let nav_key = format!("settings-nav-{}", page.key());
            let rect = rt
                .elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some(nav_key.as_str()))
                .map(|e| e.rect)
                .unwrap_or_else(|| panic!("expected nav button `{nav_key}`"));
            let cx = rect[0] + rect[2] * 0.5;
            let cy = rect[1] + rect[3] * 0.5;
            rt.pointer_down(cx, cy);
            rt.pointer_up(cx, cy);
            rt.frame(1.0 / 60.0);
            assert_eq!(rt.state.page, page);
        }

        // Verify SettingsPage::parse aliases.
        assert_eq!(
            SettingsPage::parse("appearance"),
            Some(SettingsPage::Appearance)
        );
        assert_eq!(SettingsPage::parse("bar"), Some(SettingsPage::Bar));
        assert_eq!(
            SettingsPage::parse("launcher"),
            Some(SettingsPage::Launcher)
        );
        assert_eq!(
            SettingsPage::parse("extensions"),
            Some(SettingsPage::WidgetsExtensions)
        );
        assert_eq!(
            SettingsPage::parse("system"),
            Some(SettingsPage::SystemIntegrations)
        );
        assert_eq!(SettingsPage::parse("about"), Some(SettingsPage::About));

        // Global search query matches across specific pages accurately.
        rt.state.search_query = TextEdit::new("memento");
        assert_eq!(
            rt.state.matching_pages(),
            vec![SettingsPage::WidgetsExtensions]
        );

        rt.state.search_query = TextEdit::new("screensaver");
        assert_eq!(
            rt.state.matching_pages(),
            vec![SettingsPage::SystemIntegrations]
        );

        rt.state.search_query = TextEdit::new("tray");
        let tray_pages = rt.state.matching_pages();
        assert!(tray_pages.contains(&SettingsPage::Bar));
        assert!(tray_pages.contains(&SettingsPage::WidgetsExtensions));

        rt.state.search_query = TextEdit::new("base size");
        assert!(
            rt.state
                .matching_pages()
                .contains(&SettingsPage::Appearance)
        );
    }

    #[test]
    fn bar_five_zone_layout_mutations_and_jump_to_widget_settings_work() {
        let host = Arc::new(StandaloneSettingsHost::new());
        let mut state = SettingsState::with_host(
            LauncherSettings::default(),
            None,
            None,
            true,
            None,
            Arc::clone(&host) as Arc<dyn ShellSettingsHost>,
            SettingsPage::Bar,
        );

        // Edge position, background, floating bar, base font size, and border widths.
        state.set_bar_position(BarPosition::Bottom);
        state.set_bar_background(BarBackground::Glassy);
        state.set_floating_bar(true, 16.0, 10.0);
        state.set_base_font_size(14.0);
        state.set_surface_border_width(BorderSurface::Popups, Some(2));

        let saved_cfg = host.shell_config();
        assert_eq!(saved_cfg.bar.position, BarPosition::Bottom);
        assert_eq!(saved_cfg.bar.background, BarBackground::Glassy);
        assert!(host.diagnostics().floating_bar);
        assert_eq!(host.diagnostics().floating_margin_x, 16.0);
        assert_eq!(host.shell_style().font.base_size, 14.0);
        assert_eq!(host.shell_style().popups.border_width, Some(2));

        // Add widget to Center, reorder in Right, move from Right to Tray, and remove.
        let initial_center_len = state.shell_config.bar.layout.center.len();
        assert!(state.add_widget_to_zone(BarZone::Center, "custom.widget"));
        assert_eq!(
            state.shell_config.bar.layout.center.len(),
            initial_center_len + 1
        );
        assert_eq!(
            state
                .shell_config
                .bar
                .layout
                .center
                .last()
                .map(|e| e.id.as_str()),
            Some("custom.widget")
        );

        // Duplicate IDs (same zone or another zone) and blank/whitespace IDs are rejected.
        assert!(!state.add_widget_to_zone(BarZone::Center, "custom.widget"));
        assert!(!state.add_widget_to_zone(BarZone::Left, "custom.widget"));
        assert!(!state.add_widget_to_zone(BarZone::Left, ""));
        assert!(!state.add_widget_to_zone(BarZone::Left, "   \t "));
        assert_eq!(
            state.shell_config.bar.layout.center.len(),
            initial_center_len + 1
        );

        // Empty-zone mutations are safe no-ops.
        assert!(state.shell_config.bar.layout.tray.is_empty());
        state.remove_widget_from_zone(BarZone::Tray, 0);
        state.move_widget_in_zone(BarZone::Tray, 0, -1);
        state.move_widget_in_zone(BarZone::Tray, 0, 1);
        state.move_widget_to_zone(BarZone::Tray, 0, BarZone::Right);
        assert!(state.shell_config.bar.layout.tray.is_empty());

        // Reorder within Left (`local.omarchy-startmenu`, `omarchy.workspaces` -> swapped).
        state.move_widget_in_zone(BarZone::Left, 0, 1);
        let left_ids: Vec<&str> = state
            .shell_config
            .bar
            .layout
            .left
            .iter()
            .map(|e| e.id.as_str())
            .collect();
        assert_eq!(
            left_ids,
            vec!["omarchy.workspaces", "local.omarchy-startmenu"]
        );

        // Move index 0 from Right (`omarchy.tray`) to Tray drawer.
        state.move_widget_to_zone(BarZone::Right, 0, BarZone::Tray);
        assert!(
            state
                .shell_config
                .bar
                .layout
                .tray
                .iter()
                .any(|e| e.id == "omarchy.tray")
        );
        assert!(
            !state
                .shell_config
                .bar
                .layout
                .right
                .iter()
                .any(|e| e.id == "omarchy.tray")
        );

        // Moving the last item out of Tray empties Tray cleanly.
        state.move_widget_to_zone(BarZone::Tray, 0, BarZone::CenterEnd);
        assert!(state.shell_config.bar.layout.tray.is_empty());
        assert!(
            state
                .shell_config
                .bar
                .layout
                .center_end
                .iter()
                .any(|e| e.id == "omarchy.tray")
        );

        // Remove added widget from Center.
        state.remove_widget_from_zone(BarZone::Center, initial_center_len);
        assert_eq!(
            state.shell_config.bar.layout.center.len(),
            initial_center_len
        );

        // Jump straight to widget settings.
        state.open_extension_settings("omarchy.clock");
        assert_eq!(state.page, SettingsPage::WidgetsExtensions);
        assert_eq!(
            state.selected_extension_id.as_deref(),
            Some("omarchy.clock")
        );
    }

    #[test]
    fn generic_schema_renderer_supports_all_seven_field_types_and_persists_live() {
        let mut initial_vals = Map::new();
        initial_vals.insert("enabled_flag".to_owned(), json!(true));
        initial_vals.insert("bounded_int".to_owned(), json!(42));
        initial_vals.insert("unbounded_int".to_owned(), json!(5000));
        initial_vals.insert("scale_float".to_owned(), json!(1.25));
        initial_vals.insert("small_enum".to_owned(), json!("metric"));
        initial_vals.insert("large_enum".to_owned(), json!("top-right"));
        initial_vals.insert("api_key".to_owned(), json!("demo-token"));
        initial_vals.insert("tags".to_owned(), json!(["alpha", "beta"]));
        initial_vals.insert(
            "cities".to_owned(),
            json!([{ "name": "London", "tz": "Europe/London" }]),
        );

        let schema = vec![
            SettingFieldDescriptor {
                key: "enabled_flag".to_owned(),
                label: "Enabled flag".to_owned(),
                description: Some("Boolean switch".to_owned()),
                section: None,
                kind: SettingFieldType::Bool,
            },
            SettingFieldDescriptor {
                key: "bounded_int".to_owned(),
                label: "Bounded int".to_owned(),
                description: Some("Slider control".to_owned()),
                section: None,
                kind: SettingFieldType::Int {
                    min: Some(0),
                    max: Some(100),
                    step: Some(5),
                    unit: Some("%".to_owned()),
                },
            },
            SettingFieldDescriptor {
                key: "unbounded_int".to_owned(),
                label: "Unbounded int".to_owned(),
                description: Some("Numeric stepper".to_owned()),
                section: None,
                kind: SettingFieldType::Int {
                    min: None,
                    max: None,
                    step: Some(100),
                    unit: Some("ms".to_owned()),
                },
            },
            SettingFieldDescriptor {
                key: "scale_float".to_owned(),
                label: "Scale float".to_owned(),
                description: Some("Float slider".to_owned()),
                section: None,
                kind: SettingFieldType::Float {
                    min: Some(0.5),
                    max: Some(2.0),
                    step: Some(0.25),
                    unit: Some("x".to_owned()),
                },
            },
            SettingFieldDescriptor {
                key: "small_enum".to_owned(),
                label: "Units".to_owned(),
                description: Some("Segmented picker".to_owned()),
                section: None,
                kind: SettingFieldType::Enum {
                    options: vec![
                        SettingEnumOption::new("auto", "Auto"),
                        SettingEnumOption::new("metric", "Metric"),
                        SettingEnumOption::new("imperial", "Imperial"),
                    ],
                },
            },
            SettingFieldDescriptor {
                key: "large_enum".to_owned(),
                label: "HUD Position".to_owned(),
                description: Some("Dropdown choice menu".to_owned()),
                section: None,
                kind: SettingFieldType::Enum {
                    options: vec![
                        SettingEnumOption::new("top-left", "Top Left"),
                        SettingEnumOption::new("top-right", "Top Right"),
                        SettingEnumOption::new("bottom-left", "Bottom Left"),
                        SettingEnumOption::new("bottom-right", "Bottom Right"),
                    ],
                },
            },
            SettingFieldDescriptor {
                key: "api_key".to_owned(),
                label: "API Key".to_owned(),
                description: Some("Text input".to_owned()),
                section: None,
                kind: SettingFieldType::String {
                    placeholder: Some("Secret key".to_owned()),
                    secret: true,
                },
            },
            SettingFieldDescriptor {
                key: "tags".to_owned(),
                label: "Tags".to_owned(),
                description: Some("Editable string list".to_owned()),
                section: None,
                kind: SettingFieldType::StringList,
            },
            SettingFieldDescriptor {
                key: "cities".to_owned(),
                label: "Cities".to_owned(),
                description: Some("Editable object list".to_owned()),
                section: None,
                kind: SettingFieldType::ObjectList {
                    item_fields: vec![
                        SettingFieldDescriptor {
                            key: "name".to_owned(),
                            label: "Name".to_owned(),
                            description: None,
                            section: None,
                            kind: SettingFieldType::String {
                                placeholder: None,
                                secret: false,
                            },
                        },
                        SettingFieldDescriptor {
                            key: "tz".to_owned(),
                            label: "Timezone".to_owned(),
                            description: None,
                            section: None,
                            kind: SettingFieldType::String {
                                placeholder: None,
                                secret: false,
                            },
                        },
                    ],
                },
            },
        ];

        assert_eq!(
            control_kind_for_field(&schema[0]),
            RenderedControlKind::Switch
        );
        assert_eq!(
            control_kind_for_field(&schema[1]),
            RenderedControlKind::Slider
        );
        assert_eq!(
            control_kind_for_field(&schema[2]),
            RenderedControlKind::NumberStepper
        );
        assert_eq!(
            control_kind_for_field(&schema[3]),
            RenderedControlKind::Slider
        );
        assert_eq!(
            control_kind_for_field(&schema[4]),
            RenderedControlKind::Segmented
        );
        assert_eq!(
            control_kind_for_field(&schema[5]),
            RenderedControlKind::ChoiceMenu
        );
        assert_eq!(
            control_kind_for_field(&schema[6]),
            RenderedControlKind::TextField
        );
        assert_eq!(
            control_kind_for_field(&schema[7]),
            RenderedControlKind::StringListEditor
        );
        assert_eq!(
            control_kind_for_field(&schema[8]),
            RenderedControlKind::ObjectListEditor
        );

        let all_types_ext = ExtensionSettingsDescriptor {
            id: "test.all-schema".to_owned(),
            name: "All Schema Types".to_owned(),
            version: "0.1.0".to_owned(),
            description: "Covers every schema control type".to_owned(),
            is_bar_widget: true,
            enabled: true,
            status: ExtensionHealth::Error("runtime error".to_owned()),
            error_traceback: Some("init.luau:12: attempt to index nil".to_owned()),
            schema,
            values: initial_vals,
        };

        let host = Arc::new(StandaloneSettingsHost::with_state(
            ShellConfig::default(),
            ShellStyleConfig::default(),
            vec![all_types_ext],
            ShellDiagnostics::default(),
        ));
        let mut state = SettingsState::with_host(
            LauncherSettings::default(),
            None,
            None,
            true,
            None,
            Arc::clone(&host) as Arc<dyn ShellSettingsHost>,
            SettingsPage::WidgetsExtensions,
        );
        state
            .expanded_tracebacks
            .insert("test.all-schema".to_owned());

        let mut rt = rune::Runtime::new(
            state,
            view,
            (SETTINGS_WIDTH, SETTINGS_HEIGHT),
            rune::Env::new(false, 1.0),
        );
        rt.frame(1.0 / 60.0);

        let keys: Vec<String> = rt.elements().into_iter().filter_map(|e| e.key).collect();
        assert!(
            keys.iter()
                .any(|k| k == "ext-traceback-body-test.all-schema")
        );
        assert!(
            keys.iter()
                .any(|k| k == "settings-switch-ext-test.all-schema-enabled_flag")
        );
        assert!(
            keys.iter()
                .any(|k| k == "ext-test.all-schema-bounded_int-slider")
        );
        assert!(
            keys.iter()
                .any(|k| k == "ext-test.all-schema-unbounded_int-stepper")
        );
        assert!(
            keys.iter()
                .any(|k| k == "ext-test.all-schema-scale_float-slider")
        );
        assert!(keys.iter().any(|k| k == "ext-test.all-schema-small_enum-0"));
        assert!(
            keys.iter()
                .any(|k| k == "settings-choice-ext-test.all-schema-large_enum-toggle")
        );
        assert!(
            keys.iter()
                .any(|k| k == "settings-text-ext-test.all-schema-api_key")
        );
        assert!(keys.iter().any(|k| k == "strlist-add-test.all-schema-tags"));
        assert!(
            keys.iter()
                .any(|k| k == "objlist-add-test.all-schema-cities")
        );

        // Verify live updates for all 7 types propagate to ShellSettingsHost.
        rt.state
            .update_extension_setting("test.all-schema", "enabled_flag", json!(false));
        rt.state
            .update_extension_setting("test.all-schema", "bounded_int", json!(75));
        rt.state
            .update_extension_setting("test.all-schema", "scale_float", json!(1.75));
        rt.state
            .update_extension_setting("test.all-schema", "small_enum", json!("imperial"));
        rt.state
            .update_extension_setting("test.all-schema", "api_key", json!("new-secret"));
        rt.state.update_extension_setting(
            "test.all-schema",
            "tags",
            json!(["alpha", "beta", "gamma"]),
        );
        rt.state.update_extension_setting(
            "test.all-schema",
            "cities",
            json!([{ "name": "Tokyo", "tz": "Asia/Tokyo" }]),
        );
        rt.state.set_extension_enabled("test.all-schema", false);
        rt.state.reload_extension("test.all-schema");

        let updated = &host.list_extensions()[0];
        assert!(!updated.enabled);
        assert_eq!(host.reload_count("test.all-schema"), 1);
        assert_eq!(updated.values.get("enabled_flag"), Some(&json!(false)));
        assert_eq!(updated.values.get("bounded_int"), Some(&json!(75)));
        assert_eq!(updated.values.get("scale_float"), Some(&json!(1.75)));
        assert_eq!(updated.values.get("small_enum"), Some(&json!("imperial")));
        assert_eq!(updated.values.get("api_key"), Some(&json!("new-secret")));
        assert_eq!(
            updated.values.get("tags"),
            Some(&json!(["alpha", "beta", "gamma"]))
        );
        assert_eq!(
            updated.values.get("cities"),
            Some(&json!([{ "name": "Tokyo", "tz": "Asia/Tokyo" }]))
        );
    }

    #[test]
    fn disabled_steppers_block_clicks_cached_editors_clear_on_reload_and_dynamic_search_aligns() {
        let diag = ShellDiagnostics {
            floating_bar: false,
            top_inset_auto: true,
            ipc_socket: "/run/user/1000/custom-runeshell-xyz.sock".to_owned(),
            notifications_dbus_owned: false,
            notifications_owner_name: Some("org.example.CustomDaemon".to_owned()),
            monitor_workspace_blocks: vec![("2".to_owned(), "HDMI-CUSTOM-9".to_owned())],
            version_info: "runeshell-custom-build-999".to_owned(),
            config_paths: vec![(
                "custom-file".to_owned(),
                "/etc/custom-runeshell/special.toml".to_owned(),
            )],
            ..ShellDiagnostics::default()
        };

        let ext = ExtensionSettingsDescriptor {
            id: "demo.ext".to_owned(),
            name: "Demo Ext".to_owned(),
            version: "1.0.0".to_owned(),
            description: "UniqueNebulaDescription".to_owned(),
            is_bar_widget: true,
            enabled: true,
            status: ExtensionHealth::Active,
            error_traceback: None,
            schema: vec![
                SettingFieldDescriptor {
                    key: "title".to_owned(),
                    label: "Title".to_owned(),
                    description: None,
                    section: None,
                    kind: SettingFieldType::String {
                        placeholder: None,
                        secret: false,
                    },
                },
                SettingFieldDescriptor {
                    key: "level".to_owned(),
                    label: "Level".to_owned(),
                    description: None,
                    section: None,
                    kind: SettingFieldType::Int {
                        min: Some(0),
                        max: Some(100),
                        step: Some(5),
                        unit: Some("%".to_owned()),
                    },
                },
            ],
            values: {
                let mut m = Map::new();
                m.insert("title".to_owned(), json!("Authoritative"));
                m.insert("level".to_owned(), json!(25));
                m
            },
        };

        let host = Arc::new(StandaloneSettingsHost::with_state(
            ShellConfig::default(),
            ShellStyleConfig::default(),
            vec![ext],
            diag,
        ));
        let mut state = SettingsState::with_host(
            LauncherSettings::default(),
            None,
            None,
            true,
            None,
            Arc::clone(&host) as Arc<dyn ShellSettingsHost>,
            SettingsPage::Bar,
        );

        // 1. Disabled stepper on Bar floating margin (`floating_bar == false`) does not mutate on click.
        let mut rt = rune::Runtime::new(
            state,
            view,
            (SETTINGS_WIDTH, SETTINGS_HEIGHT),
            rune::Env::new(false, 1.0),
        );
        rt.frame(1.0 / 60.0);
        let inc_rect = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("bar-floating-margin-x-inc"))
            .map(|e| e.rect)
            .expect("floating margin inc button");
        let before_mx = rt.state.diagnostics.floating_margin_x;
        rt.pointer_down(
            inc_rect[0] + inc_rect[2] * 0.5,
            inc_rect[1] + inc_rect[3] * 0.5,
        );
        rt.pointer_up(
            inc_rect[0] + inc_rect[2] * 0.5,
            inc_rect[1] + inc_rect[3] * 0.5,
        );
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.diagnostics.floating_margin_x, before_mx);

        // 2. Stale unfocused text_edits / non-dragging slider_fields are cleared on reload_all.
        rt.state
            .text_edits
            .insert("ext-demo.ext-title".to_owned(), TextEdit::new("StaleText"));
        rt.state.draft_edits.insert(
            "strlist-draft-demo.ext-tags".to_owned(),
            TextEdit::new("stale-draft"),
        );
        rt.state.slider_fields.insert(
            "ext-demo.ext-level".to_owned(),
            SliderFieldState::new(90.0, Range::new(0.0, 100.0, 5.0), "%"),
        );
        rt.state.reload_all();
        assert!(!rt.state.text_edits.contains_key("ext-demo.ext-title"));
        assert!(rt.state.draft_edits.is_empty());
        assert!(!rt.state.slider_fields.contains_key("ext-demo.ext-level"));

        // 3. Dynamic search alignment: every matching dynamic query renders non-empty page content!
        let checks = [
            (SettingsPage::SystemIntegrations, "custom-runeshell-xyz"),
            (SettingsPage::Notifications, "customdaemon"),
            (SettingsPage::SystemIntegrations, "hdmi-custom-9"),
            (SettingsPage::About, "custom-build-999"),
            (SettingsPage::About, "special.toml"),
            (SettingsPage::WidgetsExtensions, "uniquenebuladescription"),
        ];
        state = rt.state;
        for (page, query) in checks {
            state.navigate_to(page);
            state.search_query = TextEdit::new(query);
            assert!(
                state.page_matches_search(page),
                "expected {page:?} to match `{query}`"
            );
            let mut menu_layer = Vec::new();
            let built = match page {
                SettingsPage::Notifications => notifications::build(&state, &mut menu_layer),
                SettingsPage::SystemIntegrations => system::build(&state),
                SettingsPage::About => about::build(&state),
                SettingsPage::WidgetsExtensions => extensions::build(&state, &mut menu_layer),
                _ => Vec::new(),
            };
            assert!(
                !built.is_empty(),
                "page {page:?} matched search `{query}` but build() returned empty content"
            );
        }
    }

    #[test]
    fn embedded_host_resolve_font_families_preserves_nerd_fallback_across_picker_switches() {
        struct NerdFallbackHost {
            inner: StandaloneSettingsHost,
        }

        impl ShellSettingsHost for NerdFallbackHost {
            fn shell_config(&self) -> runeshell_services::ShellConfig {
                self.inner.shell_config()
            }
            fn update_shell_config(
                &self,
                next: runeshell_services::ShellConfig,
            ) -> Result<(), String> {
                self.inner.update_shell_config(next)
            }
            fn update_widget_inline(
                &self,
                widget_id: &str,
                patch: &serde_json::Map<String, serde_json::Value>,
            ) -> Result<bool, String> {
                self.inner.update_widget_inline(widget_id, patch)
            }
            fn shell_style(&self) -> runeshell_services::ShellStyleConfig {
                self.inner.shell_style()
            }
            fn update_shell_style(
                &self,
                next: runeshell_services::ShellStyleConfig,
            ) -> Result<(), String> {
                self.inner.update_shell_style(next)
            }
            fn list_extensions(&self) -> Vec<ExtensionSettingsDescriptor> {
                self.inner.list_extensions()
            }
            fn set_extension_enabled(&self, ext_id: &str, enabled: bool) -> Result<(), String> {
                self.inner.set_extension_enabled(ext_id, enabled)
            }
            fn reload_extension(&self, ext_id: &str) -> Result<(), String> {
                self.inner.reload_extension(ext_id)
            }
            fn reload_all(&self) -> Result<(), String> {
                self.inner.reload_all()
            }
            fn update_extension_setting(
                &self,
                ext_id: &str,
                key: &str,
                value: serde_json::Value,
            ) -> Result<(), String> {
                self.inner.update_extension_setting(ext_id, key, value)
            }
            fn resolve_font_families(
                &self,
                interface_font: Option<&str>,
            ) -> Option<(String, String)> {
                let mono = "\"JetBrains Mono\", \"FiraCode Nerd Font\"".to_owned();
                let sans = match interface_font {
                    Some(ui) if !ui.trim().is_empty() => format!("\"{}\", {mono}", ui.trim()),
                    _ => mono.clone(),
                };
                Some((sans, mono))
            }
            fn diagnostics(&self) -> ShellDiagnostics {
                self.inner.diagnostics()
            }
        }

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("settings.toml");
        let host: Arc<dyn ShellSettingsHost> = Arc::new(NerdFallbackHost {
            inner: StandaloneSettingsHost::new(),
        });

        let mut state = SettingsState::with_host(
            LauncherSettings::default(),
            Some(path),
            None,
            true,
            None,
            host,
            SettingsPage::Appearance,
        );
        state.font_picker.set_loader(Arc::new(|| {
            vec!["IBM Plex Sans".to_owned(), "Noto Sans".to_owned()]
        }));
        state.search_query = TextEdit::new("interface font");

        let mut rt = rune::Runtime::new(
            state,
            view,
            (SETTINGS_WIDTH, SETTINGS_HEIGHT),
            rune::Env::new(false, 1.0),
        );
        rt.poll = Some(poll_settings);
        rt.on_key = Some(on_settings_key);
        rt.frame(1.0 / 60.0);

        let click_key = |rt: &mut rune::Runtime<SettingsState>, key: &str| {
            let rect = rt
                .elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some(key))
                .map(|e| e.rect)
                .unwrap_or_else(|| panic!("expected element `{key}`"));
            let cx = rect[0] + rect[2] * 0.5;
            let cy = rect[1] + rect[3] * 0.5;
            rt.pointer_down(cx, cy);
            rt.pointer_up(cx, cy);
            rt.frame(1.0 / 60.0);
        };

        // Open picker, wait for choices, select "IBM Plex Sans".
        click_key(&mut rt, font_picker::TOGGLE_KEY);
        for _ in 0..100 {
            rt.frame(1.0 / 60.0);
            if rt.state.font_picker.is_loaded() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(rt.state.font_picker.is_loaded());
        click_key(&mut rt, &font_picker::option_key(1));
        assert_eq!(
            rt.state.settings.interface_font.as_deref(),
            Some("IBM Plex Sans")
        );
        assert_eq!(
            rt.font_families(),
            (
                "\"IBM Plex Sans\", \"JetBrains Mono\", \"FiraCode Nerd Font\"",
                "\"JetBrains Mono\", \"FiraCode Nerd Font\""
            )
        );

        // Reset back to Default (option 0) and confirm host Nerd Font fallback is preserved.
        click_key(&mut rt, font_picker::TOGGLE_KEY);
        click_key(&mut rt, &font_picker::option_key(0));
        assert_eq!(rt.state.settings.interface_font, None);
        assert_eq!(
            rt.font_families(),
            (
                "\"JetBrains Mono\", \"FiraCode Nerd Font\"",
                "\"JetBrains Mono\", \"FiraCode Nerd Font\""
            )
        );
    }

    #[test]
    fn effects_section_renders_glow_and_drop_shadow_controls_toggles_and_persists() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("settings.toml");
        let state = SettingsState::new(
            LauncherSettings::default(),
            Some(path.clone()),
            None,
            true,
            None,
        );
        let mut rt = rune::Runtime::new(
            state,
            view,
            (SETTINGS_WIDTH, SETTINGS_HEIGHT),
            rune::Env::new(false, 1.0),
        );
        rt.poll = Some(poll_settings);

        for query in [
            "element",
            "element glow",
            "drop shadow",
            "spread",
            "offset",
            "blur",
        ] {
            rt.state.search_query = TextEdit::new(query);
            assert!(
                rt.state
                    .matching_pages()
                    .contains(&SettingsPage::Appearance),
                "expected Appearance to match `{query}`"
            );
        }

        // Filter to effects so all glow & drop shadow controls sit in view.
        rt.state.search_query = TextEdit::new("effects");
        rt.frame(1.0 / 60.0);

        let keys: Vec<String> = rt.elements().into_iter().filter_map(|e| e.key).collect();
        for expected in [
            "settings-switch-glow",
            "settings-glow-blur",
            "settings-glow-spread",
            "settings-glow-offset-x",
            "settings-glow-offset-y",
            "settings-switch-drop-shadow",
            "settings-shadow-blur",
            "settings-shadow-spread",
            "settings-shadow-offset-x",
            "settings-shadow-offset-y",
        ] {
            assert!(
                keys.iter().any(|k| k == expected),
                "expected element `{expected}` in Effects & Motion"
            );
        }

        // Click Drop shadow switch -> enables element_shadow and persists.
        let switch_rect = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("settings-switch-drop-shadow"))
            .map(|e| e.rect)
            .expect("settings-switch-drop-shadow rect");
        let cx = switch_rect[0] + switch_rect[2] * 0.5;
        let cy = switch_rect[1] + switch_rect[3] * 0.5;
        assert!(!rt.state.settings.element_shadow);
        assert!(!rt.state.look.effects.shadow_on);
        rt.pointer_down(cx, cy);
        rt.pointer_up(cx, cy);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.settings.element_shadow);
        assert!(rt.state.look.effects.shadow_on);

        // Update glow & shadow geometry and confirm sliders sync + persist.
        rt.state.update_settings(|cfg| {
            cfg.glow_blur = 26.0;
            cfg.glow_spread = 4.0;
            cfg.glow_offset_x = -3.0;
            cfg.glow_offset_y = 2.0;
            cfg.shadow_blur = 30.0;
            cfg.shadow_spread = -4.0;
            cfg.shadow_offset_x = 3.0;
            cfg.shadow_offset_y = 12.0;
        });
        rt.frame(1.0 / 60.0);

        assert!((rt.state.glow_blur.slider.value() - 26.0).abs() < 0.01);
        assert!((rt.state.glow_spread.slider.value() - 4.0).abs() < 0.01);
        assert!((rt.state.glow_offset_x.slider.value() - (-3.0)).abs() < 0.01);
        assert!((rt.state.glow_offset_y.slider.value() - 2.0).abs() < 0.01);
        assert!((rt.state.shadow_blur.slider.value() - 30.0).abs() < 0.01);
        assert!((rt.state.shadow_spread.slider.value() - (-4.0)).abs() < 0.01);
        assert!((rt.state.shadow_offset_x.slider.value() - 3.0).abs() < 0.01);
        assert!((rt.state.shadow_offset_y.slider.value() - 12.0).abs() < 0.01);

        let persisted = LauncherSettings::load_from(&path);
        assert!(persisted.element_shadow);
        assert!((persisted.glow_blur - 26.0).abs() < f32::EPSILON);
        assert!((persisted.glow_spread - 4.0).abs() < f32::EPSILON);
        assert!((persisted.glow_offset_x - (-3.0)).abs() < f32::EPSILON);
        assert!((persisted.glow_offset_y - 2.0).abs() < f32::EPSILON);
        assert!((persisted.shadow_blur - 30.0).abs() < f32::EPSILON);
        assert!((persisted.shadow_spread - (-4.0)).abs() < f32::EPSILON);
        assert!((persisted.shadow_offset_x - 3.0).abs() < f32::EPSILON);
        assert!((persisted.shadow_offset_y - 12.0).abs() < f32::EPSILON);
    }

    #[test]
    fn bar_glow_shadow_and_border_switches_toggle_persist_and_propagate() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("settings.toml");
        let state = SettingsState::new(
            LauncherSettings::default(),
            Some(path.clone()),
            None,
            true,
            None,
        );
        let mut rt = rune::Runtime::new(
            state,
            view,
            (SETTINGS_WIDTH, SETTINGS_HEIGHT),
            rune::Env::new(false, 1.0),
        );

        // Global search finds Appearance for "bar glow"/"bar shadow" and Bar for "border"/"bar border".
        for (query, page) in [
            ("bar glow", SettingsPage::Appearance),
            ("bar shadow", SettingsPage::Appearance),
            ("border", SettingsPage::Bar),
            ("bar border", SettingsPage::Bar),
        ] {
            rt.state.search_query = TextEdit::new(query);
            assert!(
                rt.state.matching_pages().contains(&page),
                "expected `{page:?}` to match `{query}`"
            );
        }

        // Filter Appearance to "bar glow" -> click Apply to bar under Element glow.
        rt.state.navigate_to(SettingsPage::Appearance);
        rt.state.search_query = TextEdit::new("bar glow");
        rt.frame(1.0 / 60.0);

        let bar_glow_rect = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("settings-switch-bar-glow"))
            .map(|e| e.rect)
            .expect("settings-switch-bar-glow rect");
        assert!(!rt.state.settings.bar_glow);
        assert!(!rt.state.look.effects.for_bar().glow_on);

        let cx = bar_glow_rect[0] + bar_glow_rect[2] * 0.5;
        let cy = bar_glow_rect[1] + bar_glow_rect[3] * 0.5;
        rt.pointer_down(cx, cy);
        rt.pointer_up(cx, cy);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.settings.bar_glow);
        assert!(rt.state.look.effects.for_bar().glow_on);
        assert!(rt.state.look.effects.for_bar().max_bleed_px() > 0.0);

        // Drop shadow's Apply to bar is disabled while element_shadow is false.
        rt.update(|s, _| s.search_query = TextEdit::new("drop shadow"));
        rt.frame(1.0 / 60.0);
        let bar_shadow_rect = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("settings-switch-bar-shadow"))
            .map(|e| e.rect)
            .expect("settings-switch-bar-shadow rect");
        rt.pointer_down(
            bar_shadow_rect[0] + bar_shadow_rect[2] * 0.5,
            bar_shadow_rect[1] + bar_shadow_rect[3] * 0.5,
        );
        rt.pointer_up(
            bar_shadow_rect[0] + bar_shadow_rect[2] * 0.5,
            bar_shadow_rect[1] + bar_shadow_rect[3] * 0.5,
        );
        rt.frame(1.0 / 60.0);
        assert!(
            !rt.state.settings.bar_shadow,
            "Apply to bar under Drop shadow must stay disabled when Drop shadow is off"
        );

        // Enable Drop shadow first, then toggle its Apply to bar switch.
        let drop_shadow_rect = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("settings-switch-drop-shadow"))
            .map(|e| e.rect)
            .expect("settings-switch-drop-shadow rect");
        rt.pointer_down(
            drop_shadow_rect[0] + drop_shadow_rect[2] * 0.5,
            drop_shadow_rect[1] + drop_shadow_rect[3] * 0.5,
        );
        rt.pointer_up(
            drop_shadow_rect[0] + drop_shadow_rect[2] * 0.5,
            drop_shadow_rect[1] + drop_shadow_rect[3] * 0.5,
        );
        rt.frame(1.0 / 60.0);
        assert!(rt.state.settings.element_shadow);

        let bar_shadow_rect = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("settings-switch-bar-shadow"))
            .map(|e| e.rect)
            .expect("enabled settings-switch-bar-shadow rect");
        rt.pointer_down(
            bar_shadow_rect[0] + bar_shadow_rect[2] * 0.5,
            bar_shadow_rect[1] + bar_shadow_rect[3] * 0.5,
        );
        rt.pointer_up(
            bar_shadow_rect[0] + bar_shadow_rect[2] * 0.5,
            bar_shadow_rect[1] + bar_shadow_rect[3] * 0.5,
        );
        rt.frame(1.0 / 60.0);
        assert!(rt.state.settings.bar_shadow);
        assert!(rt.state.look.effects.for_bar().shadow_on);

        // Switch to Bar page and toggle Bar border (off by default).
        rt.update(|s, _| {
            s.navigate_to(SettingsPage::Bar);
            s.search_query = TextEdit::new("border");
        });
        rt.frame(1.0 / 60.0);
        assert!(!rt.state.settings.bar_border);
        assert!(!rt.state.look.effects.bar_border);

        let bar_border_rect = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("settings-switch-bar-border"))
            .map(|e| e.rect)
            .expect("settings-switch-bar-border rect");
        rt.pointer_down(
            bar_border_rect[0] + bar_border_rect[2] * 0.5,
            bar_border_rect[1] + bar_border_rect[3] * 0.5,
        );
        rt.pointer_up(
            bar_border_rect[0] + bar_border_rect[2] * 0.5,
            bar_border_rect[1] + bar_border_rect[3] * 0.5,
        );
        rt.frame(1.0 / 60.0);
        assert!(rt.state.settings.bar_border);
        assert!(rt.state.look.effects.bar_border);

        let persisted = LauncherSettings::load_from(&path);
        assert!(persisted.bar_glow);
        assert!(persisted.bar_shadow);
        assert!(persisted.bar_border);
    }

    #[test]
    fn strata_typography_weights_and_dark_card_contrast_match_expectations() {
        let everforest = (
            "everforest".to_owned(),
            r##"
mode = "dark"
background = "#2d353b"
dark_background = "#21272c"
lighter_background = "#3d484d"
foreground = "#d3c6aa"
accent = "#a7c080"
color1 = "#e67e80"
"##
            .to_owned(),
        );

        // Darker variant (bg_base == layer_01): opaque card should stay deeper than bg_base,
        // not wash lighter toward muted grey.
        let darker_look = resolve_look(&LauncherSettings::default(), Some(&everforest), true);
        let darker_bg = darker_look.kit.c.bg_base;
        let darker_card = controls::card_surface(&darker_look);
        assert!(
            darker_card.r <= darker_bg.r
                && darker_card.g <= darker_bg.g
                && darker_card.b <= darker_bg.b,
            "opaque dark card must not wash lighter toward grey: bg={darker_bg:?}, card={darker_card:?}"
        );
        assert!((darker_card.a - 1.0).abs() < 0.001);

        // Lighter variant (bg_base != layer_01): rail uses distinct layer_01 and opaque card
        // deepens toward layer_01.
        let mut lighter_cfg = LauncherSettings::default();
        lighter_cfg.set_omarchy_variant("everforest", OmarchyVariant::Lighter);
        let lighter_look = resolve_look(&lighter_cfg, Some(&everforest), true);
        assert_ne!(lighter_look.kit.c.bg_base, lighter_look.kit.c.layer_01);
        let lighter_card = controls::card_surface(&lighter_look);
        assert!(lighter_card.r < lighter_look.kit.c.bg_base.r);
        assert!(lighter_card.r > lighter_look.kit.c.layer_01.r);

        // Translucent mode preserves Strata's translucent card alpha.
        let mut trans_cfg = LauncherSettings::default();
        trans_cfg.transparency.enabled = true;
        let trans_look = resolve_look(&trans_cfg, Some(&everforest), true);
        let trans_card = controls::card_surface(&trans_look);
        assert!(trans_card.a >= 0.35 && trans_card.a <= 0.88);

        // Typography weights match Strata's Settings dialog (600 row titles, 700 headings & page title).
        assert!((controls::row_title_font(&darker_look).weight - 600.0).abs() < f32::EPSILON);
        assert!((controls::section_heading_font(&darker_look).weight - 700.0).abs() < f32::EPSILON);
        assert!((controls::page_title_font(&darker_look).weight - 700.0).abs() < f32::EPSILON);
    }

    #[test]
    fn panel_border_backdrop_dim_and_scrollbar_controls_toggle_slide_and_persist() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("settings.toml");
        let state = SettingsState::new(
            LauncherSettings::default(),
            Some(path.clone()),
            None,
            true,
            None,
        );
        let mut rt = rune::Runtime::new(
            state,
            view,
            (SETTINGS_WIDTH, SETTINGS_HEIGHT),
            rune::Env::new(false, 1.0),
        );
        rt.poll = Some(poll_settings);

        // Global search finds Appearance for all new keywords.
        for query in [
            "panel border",
            "menu border",
            "backdrop dim",
            "darken",
            "scrim",
            "scrollbar",
            "scrollbars",
        ] {
            rt.state.search_query = TextEdit::new(query);
            assert!(
                rt.state
                    .matching_pages()
                    .contains(&SettingsPage::Appearance),
                "expected Appearance to match `{query}`"
            );
        }

        // Full Appearance page renders both Strata expanding scrollbars (page + theme catalog).
        rt.state.search_query = TextEdit::new("");
        for _ in 0..3 {
            rt.frame(1.0 / 60.0);
        }
        let all_keys: Vec<String> = rt.elements().into_iter().filter_map(|e| e.key).collect();
        assert!(all_keys.iter().any(|k| k == "settings-page-scrollbar"));
        assert!(
            all_keys
                .iter()
                .any(|k| k == "settings-theme-catalog-scrollbar")
        );

        let click_key = |rt: &mut rune::Runtime<SettingsState>, key: &str| {
            let rect = rt
                .elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some(key))
                .map(|e| e.rect)
                .unwrap_or_else(|| panic!("expected element `{key}`"));
            let cx = rect[0] + rect[2] * 0.5;
            let cy = rect[1] + rect[3] * 0.5;
            rt.pointer_down(cx, cy);
            rt.pointer_up(cx, cy);
            rt.frame(1.0 / 60.0);
        };

        // 1. Panel & menu border toggles off, disables indented Hyprland border, and persists.
        rt.update(|s, _| s.search_query = TextEdit::new("panel border"));
        rt.frame(1.0 / 60.0);
        assert!(rt.state.settings.panel_border);
        assert!(rt.state.settings.hyprland_border);
        assert!(rt.state.look.panel_border);
        assert!(rt.state.look.hyprland_border.is_some());

        click_key(&mut rt, "settings-switch-panel-border");
        assert!(!rt.state.settings.panel_border);
        assert!(!rt.state.look.panel_border);
        assert!(rt.state.look.hyprland_border.is_none());
        assert!(!rt.state.look.effects.panel_border);

        // Clicking indented Hyprland border while panel_border is off must be ignored (disabled).
        click_key(&mut rt, "settings-switch-hyprland-border");
        assert!(
            rt.state.settings.hyprland_border,
            "Hyprland border must stay disabled when Panel & menu border is off"
        );

        // 2. Scrollbar expand toggle & width slider.
        rt.update(|s, _| s.search_query = TextEdit::new("scrollbar"));
        rt.frame(1.0 / 60.0);
        assert!(rt.state.settings.scrollbar_expand_on_hover);
        assert_eq!(rt.state.settings.scrollbar_hover_width.get(), 8);
        assert_eq!(rt.state.look.scrollbar_hover_width, Some(8.0));

        // Click near right end of Expanded scrollbar width slider -> increases width toward 24px.
        let width_rect = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("settings-scrollbar-hover-width"))
            .map(|e| e.rect)
            .expect("settings-scrollbar-hover-width slider");
        let wx = width_rect[0] + width_rect[2] - 4.0;
        let wy = width_rect[1] + width_rect[3] * 0.5;
        rt.pointer_down(wx, wy);
        rt.pointer_up(wx, wy);
        rt.frame(1.0 / 60.0);
        assert!(
            rt.state.settings.scrollbar_hover_width.get() >= 20,
            "expected slider click near max to raise width, got {}",
            rt.state.settings.scrollbar_hover_width.get()
        );
        assert_eq!(
            rt.state.look.scrollbar_hover_width,
            Some(rt.state.settings.scrollbar_hover_width.get() as f32)
        );

        // Toggle Expand scrollbars on hover off -> look.scrollbar_hover_width becomes None.
        click_key(&mut rt, "settings-switch-scrollbar-expand-on-hover");
        assert!(!rt.state.settings.scrollbar_expand_on_hover);
        assert_eq!(rt.state.look.scrollbar_hover_width, None);

        // 3. Menu backdrop dimming slider -> clicking left end sets 0% (disables dimming).
        rt.update(|s, _| s.search_query = TextEdit::new("backdrop dim"));
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.settings.menu_backdrop_dim, 36);
        assert!((rt.state.look.fill.panel_scrim.a - 0.36).abs() < 0.001);

        let dim_rect = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("settings-menu-backdrop-dim"))
            .map(|e| e.rect)
            .expect("settings-menu-backdrop-dim slider");
        let dx = dim_rect[0] + 2.0;
        let dy = dim_rect[1] + dim_rect[3] * 0.5;
        rt.pointer_down(dx, dy);
        rt.pointer_up(dx, dy);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.settings.menu_backdrop_dim, 0);
        assert_eq!(rt.state.look.fill.panel_scrim.a, 0.0);

        // Verify all updated fields persisted to settings.toml.
        let persisted = LauncherSettings::load_from(&path);
        assert!(!persisted.panel_border);
        assert_eq!(persisted.menu_backdrop_dim, 0);
        assert!(!persisted.scrollbar_expand_on_hover);
        assert!(persisted.scrollbar_hover_width.get() >= 20);
    }

    #[test]
    fn follow_theme_atmosphere_toggle_sparse_overrides_reset_and_snapshot_detach() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("settings.toml");
        let mirai_raw = Some((
            "mirai".to_owned(),
            "mode = \"dark\"\nbackground = \"#071114\"\ndark_background = \"#050c0f\"\nforeground = \"#cde3e0\"\naccent = \"#3ee0e8\"\n".to_owned(),
        ));

        let state = SettingsState::new(
            LauncherSettings::fresh_user_defaults(),
            Some(path.clone()),
            mirai_raw,
            true,
            None,
        );
        let mut rt = rune::Runtime::new(
            state,
            view,
            (SETTINGS_WIDTH, SETTINGS_HEIGHT),
            rune::Env::new(false, 1.0),
        );
        rt.poll = Some(poll_settings);

        // Search finds Appearance for preset/atmosphere keywords.
        for query in ["preset", "atmosphere", "reset"] {
            rt.state.search_query = TextEdit::new(query);
            assert!(
                rt.state
                    .matching_pages()
                    .contains(&SettingsPage::Appearance),
                "expected Appearance to match `{query}`"
            );
        }

        // Initial Mirai preset values reflected on sliders & look.
        assert!(rt.state.settings.theme_effect_presets);
        assert!(rt.state.settings.atmosphere_overrides.is_empty());
        assert_eq!(rt.state.look.menu_backdrop_dim, 42);
        assert!((rt.state.glow_blur.slider.value() - 22.0).abs() < 0.01);
        assert!((rt.state.menu_backdrop_dim.slider.value() - 42.0).abs() < 0.01);
        assert!(rt.state.look.effects.glow_on);
        assert!(rt.state.look.effects.bar_glow);
        assert!(rt.state.look.effects.shadow_on);

        let click_key = |rt: &mut rune::Runtime<SettingsState>, key: &str| {
            let rect = rt
                .elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some(key))
                .map(|e| e.rect)
                .unwrap_or_else(|| panic!("expected element `{key}`"));
            let cx = rect[0] + rect[2] * 0.5;
            let cy = rect[1] + rect[3] * 0.5;
            rt.pointer_down(cx, cy);
            rt.pointer_up(cx, cy);
            rt.frame(1.0 / 60.0);
        };

        // Status row is visible when Follow theme atmosphere is ON.
        rt.update(|s, _| s.search_query = TextEdit::new("atmosphere"));
        rt.frame(1.0 / 60.0);
        assert!(
            rt.elements()
                .iter()
                .any(|e| e.key.as_deref() == Some("settings-row-atmosphere-preset-status"))
        );

        // Tweaking Glow blur slider while presets are active writes a sparse override (NOT detaching).
        rt.update(|s, _| s.search_query = TextEdit::new("glow blur"));
        rt.frame(1.0 / 60.0);
        let blur_rect = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("settings-glow-blur"))
            .map(|e| e.rect)
            .expect("settings-glow-blur slider");
        let bx = blur_rect[0] + blur_rect[2] - 4.0;
        let by = blur_rect[1] + blur_rect[3] * 0.5;
        rt.pointer_down(bx, by);
        rt.pointer_up(bx, by);
        rt.frame(1.0 / 60.0);

        assert!(rt.state.settings.theme_effect_presets);
        assert_eq!(rt.state.settings.atmosphere_overrides.override_count(), 1);
        let overridden_blur = rt
            .state
            .settings
            .atmosphere_overrides
            .glow_blur
            .expect("glow_blur override set");
        assert!(overridden_blur >= 40.0);
        assert!((rt.state.look.effects.glow_blur - overridden_blur).abs() < f32::EPSILON);
        assert!(
            rt.elements()
                .iter()
                .any(|e| e.key.as_deref() == Some("settings-override-dot-glow-blur")),
            "overridden row must render subtle accent dot"
        );

        // Clicking "Reset to preset" clears overrides and restores Mirai's 22px glow blur.
        rt.update(|s, _| s.search_query = TextEdit::new("atmosphere"));
        rt.frame(1.0 / 60.0);
        let reset_rect = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("settings-reset-atmosphere-preset"))
            .map(|e| e.rect)
            .expect("settings-reset-atmosphere-preset");
        assert!(
            reset_rect[0] + reset_rect[2] <= SETTINGS_WIDTH,
            "Reset to preset button must stay within window bounds, got {reset_rect:?}"
        );
        click_key(&mut rt, "settings-reset-atmosphere-preset");
        assert!(rt.state.settings.theme_effect_presets);
        assert!(rt.state.settings.atmosphere_overrides.is_empty());
        assert!((rt.state.look.effects.glow_blur - 22.0).abs() < f32::EPSILON);
        assert!((rt.state.glow_blur.slider.value() - 22.0).abs() < 0.01);

        // Turning OFF "Follow theme atmosphere" snapshots Mirai's effective values into flat fields
        // with zero visual jump!
        let before_effects = rt.state.look.effects;
        let before_dim = rt.state.look.menu_backdrop_dim;
        click_key(&mut rt, "settings-switch-theme-effect-presets");
        assert!(!rt.state.settings.theme_effect_presets);
        assert!(rt.state.settings.element_glow);
        assert!(rt.state.settings.bar_glow);
        assert!((rt.state.settings.glow_blur - 22.0).abs() < f32::EPSILON);
        assert!(rt.state.settings.element_shadow);
        assert!((rt.state.settings.shadow_blur - 24.0).abs() < f32::EPSILON);
        assert!((rt.state.settings.shadow_offset_y - 8.0).abs() < f32::EPSILON);
        assert!(rt.state.settings.bar_border);
        assert_eq!(rt.state.settings.menu_backdrop_dim, before_dim);
        assert_eq!(rt.state.look.effects.glow_on, before_effects.glow_on);
        assert_eq!(rt.state.look.effects.glow_blur, before_effects.glow_blur);
        assert_eq!(rt.state.look.effects.shadow_on, before_effects.shadow_on);
        assert_eq!(
            rt.state.look.effects.shadow_blur,
            before_effects.shadow_blur
        );
        assert_eq!(rt.state.look.menu_backdrop_dim, before_dim);

        // Persisted settings.toml reflects detached manual mode with snapshotted values.
        let persisted = LauncherSettings::load_from(&path);
        assert!(!persisted.theme_effect_presets);
        assert_eq!(persisted.menu_backdrop_dim, 42);
        assert!((persisted.glow_blur - 22.0).abs() < f32::EPSILON);
    }

    #[test]
    fn long_preset_status_title_truncates_without_overlapping_trailing_controls() {
        let settings = LauncherSettings {
            mode: startmenu_style::ThemeMode::Theme,
            theme: "gruvbox-material-dark-medium".to_owned(),
            theme_effect_presets: true,
            atmosphere_overrides: AtmosphereOverrides {
                shadow_blur: Some(30.0),
                menu_backdrop_dim: Some(25),
                ..AtmosphereOverrides::default()
            },
            ..LauncherSettings::default()
        };
        let state = SettingsState::new(settings, None, None, true, None);
        let mut rt = rune::Runtime::new(
            state,
            view,
            (SETTINGS_WIDTH, SETTINGS_HEIGHT),
            rune::Env::new(false, 1.0),
        );
        rt.poll = Some(poll_settings);

        rt.update(|s, _| s.search_query = TextEdit::new("atmosphere"));
        rt.frame(1.0 / 60.0);

        assert_eq!(rt.state.look.theme_name, "Gruvbox Material Dark, Medium");

        let title_rect = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("settings-row-title-atmosphere-preset-status"))
            .map(|e| e.rect)
            .expect("status title rect");
        let controls_rect = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("settings-atmosphere-status-controls-2"))
            .map(|e| e.rect)
            .expect("trailing status controls rect");
        let reset_rect = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("settings-reset-atmosphere-preset"))
            .map(|e| e.rect)
            .expect("reset button rect");

        assert!(
            reset_rect[0] + reset_rect[2] <= SETTINGS_WIDTH,
            "Reset to preset button must stay strictly inside SETTINGS_WIDTH ({SETTINGS_WIDTH}), got {reset_rect:?}"
        );
        assert!(
            title_rect[0] + title_rect[2] <= controls_rect[0],
            "Long preset status title {title_rect:?} must not overlap trailing controls {controls_rect:?}"
        );
    }

    #[test]
    fn notifications_settings_page_renders_mutates_persists_and_unmutes_apps() {
        use runeshell_services::{NotificationAnchor, NotificationsConfig};

        assert_eq!(
            SettingsPage::parse("notifications"),
            Some(SettingsPage::Notifications)
        );
        assert_eq!(
            SettingsPage::parse("dnd"),
            Some(SettingsPage::Notifications)
        );

        let cfg = ShellConfig {
            notifications: Some(NotificationsConfig {
                muted_apps: vec![
                    "Slack".to_owned(),
                    "slack".to_owned(),
                    "SLACK".to_owned(),
                    "  ".to_owned(),
                    "Discord".to_owned(),
                ],
                ..NotificationsConfig::default()
            }),
            ..ShellConfig::default()
        };
        let diag = ShellDiagnostics {
            notifications_dbus_owned: true,
            notifications_dnd: false,
            ..ShellDiagnostics::default()
        };
        let host = Arc::new(StandaloneSettingsHost::with_state(
            cfg,
            ShellStyleConfig::default(),
            Vec::new(),
            diag,
        ));

        let state = SettingsState::with_host(
            LauncherSettings::default(),
            None,
            None,
            true,
            None,
            Arc::clone(&host) as Arc<dyn ShellSettingsHost>,
            SettingsPage::Notifications,
        );

        let mut rt = rune::Runtime::new(
            state,
            view,
            (SETTINGS_WIDTH, SETTINGS_HEIGHT),
            rune::Env::new(false, 1.0),
        );
        rt.frame(1.0 / 60.0);

        let keys: Vec<String> = rt.elements().into_iter().filter_map(|e| e.key).collect();
        assert!(keys.iter().any(|k| k == "notifications-send-test-btn"));
        assert!(
            keys.iter()
                .any(|k| k == "settings-choice-notifications-anchor-toggle")
        );
        assert_eq!(
            keys.iter()
                .filter(|k| k.as_str() == "notifications-unmute-slack")
                .count(),
            1,
            "case-variant mutedApps must deduplicate to a single unique pill key"
        );
        assert_eq!(
            keys.iter()
                .filter(|k| k.as_str() == "notifications-unmute-discord")
                .count(),
            1
        );

        // Mutate anchor, stack layout, width, max_visible, timeouts, sound, and unmute app.
        let mut next = rt.state.shell_config.effective_notifications();
        next.anchor = NotificationAnchor::BottomLeft;
        next.group_by_app = false;
        next.width = 400;
        next.max_visible = 6;
        next.default_timeout_ms = 12_000;
        next.low_timeout_ms = 3_000;
        next.pause_on_hover = false;
        next.quiet_on_fullscreen = false;
        next.critical_bypasses_dnd = false;
        next.sound_enabled = true;
        next.persist_history = false;
        rt.state.set_notifications_config(next.clone());
        rt.state.remove_muted_notification_app("slack");
        rt.state.send_test_notification();
        rt.frame(1.0 / 60.0);

        let persisted = host.shell_config().effective_notifications();
        assert_eq!(persisted.anchor, NotificationAnchor::BottomLeft);
        assert!(!persisted.group_by_app);
        assert_eq!(persisted.width, 400);
        assert_eq!(persisted.max_visible, 6);
        assert_eq!(persisted.default_timeout_ms, 12_000);
        assert_eq!(persisted.low_timeout_ms, 3_000);
        assert!(!persisted.pause_on_hover);
        assert!(!persisted.quiet_on_fullscreen);
        assert!(!persisted.critical_bypasses_dnd);
        assert!(persisted.sound_enabled);
        assert!(!persisted.persist_history);
        assert_eq!(persisted.muted_apps, vec!["Discord".to_owned()]);
        assert_eq!(
            rt.state.status_banner.as_deref(),
            Some("Sent test notification")
        );

        // Reset restores defaults cleanly.
        rt.state.reset_defaults(Some("notifications"));
        let reset_cfg = host.shell_config().effective_notifications();
        assert_eq!(reset_cfg, NotificationsConfig::default());
    }
}
