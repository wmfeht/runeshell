//! Decoupled host bridge trait ([`ShellSettingsHost`]) and DTOs connecting the Unified Interactive
//! Shell Settings Window (`WI-08`) to either live [`runeshell_core::ShellController`] or a
//! standalone/headless [`StandaloneSettingsHost`] fallback.

use std::collections::BTreeMap;
use std::sync::Mutex;

use runeshell_services::{
    BarBackground, BarLayout, BarPosition, BarZone, ShellConfig, ShellStyleConfig, WidgetEntry,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

/// Discrete `shell.toml` `[font] base-size` presets matching `omarchy-display-text-size`.
pub const BASE_FONT_SIZE_STOPS: [u32; 7] = [9, 10, 11, 12, 14, 16, 20];

/// Surface border override targets stored in `shell.toml`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BorderSurface {
    Hyprland,
    Popups,
    Tooltip,
    Launcher,
    Menu,
    Notifications,
}

impl BorderSurface {
    /// All configurable `shell.toml` border surfaces in UI order.
    pub const ALL: [Self; 6] = [
        Self::Hyprland,
        Self::Popups,
        Self::Tooltip,
        Self::Launcher,
        Self::Menu,
        Self::Notifications,
    ];

    /// Short stable identifier used for control keys.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Hyprland => "hyprland",
            Self::Popups => "popups",
            Self::Tooltip => "tooltip",
            Self::Launcher => "launcher",
            Self::Menu => "menu",
            Self::Notifications => "notifications",
        }
    }

    /// Human-readable label shown in the Appearance → Shape & Borders section.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Hyprland => "Hyprland active border",
            Self::Popups => "Popup cards",
            Self::Tooltip => "Bar tooltips",
            Self::Launcher => "Start Menu & launcher",
            Self::Menu => "Context menus",
            Self::Notifications => "Notifications",
        }
    }

    /// Reads this surface's optional border width from [`ShellStyleConfig`].
    #[must_use]
    pub const fn get(self, style: &ShellStyleConfig) -> Option<u32> {
        match self {
            Self::Hyprland => style.hyprland.active_border_width,
            Self::Popups => style.popups.border_width,
            Self::Tooltip => style.tooltip.border_width,
            Self::Launcher => style.launcher.border_width,
            Self::Menu => style.menu.border_width,
            Self::Notifications => style.notifications.border_width,
        }
    }

    /// Updates this surface's optional border width on [`ShellStyleConfig`].
    pub const fn set(self, style: &mut ShellStyleConfig, width: Option<u32>) {
        match self {
            Self::Hyprland => style.hyprland.active_border_width = width,
            Self::Popups => style.popups.border_width = width,
            Self::Tooltip => style.tooltip.border_width = width,
            Self::Launcher => style.launcher.border_width = width,
            Self::Menu => style.menu.border_width = width,
            Self::Notifications => style.notifications.border_width = width,
        }
    }
}

/// Option entry for [`SettingFieldType::Enum`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingEnumOption {
    pub value: String,
    pub label: String,
    #[serde(default)]
    pub description: Option<String>,
}

impl SettingEnumOption {
    /// Creates a new enum option with `value` and display `label`.
    #[must_use]
    pub fn new(value: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            value: value.into(),
            label: label.into(),
            description: None,
        }
    }
}

/// Typed field schema rendered automatically by the generic extension settings engine (`WI-08`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SettingFieldType {
    Bool,
    Int {
        #[serde(default)]
        min: Option<i64>,
        #[serde(default)]
        max: Option<i64>,
        #[serde(default)]
        step: Option<i64>,
        #[serde(default)]
        unit: Option<String>,
    },
    Float {
        #[serde(default)]
        min: Option<f64>,
        #[serde(default)]
        max: Option<f64>,
        #[serde(default)]
        step: Option<f64>,
        #[serde(default)]
        unit: Option<String>,
    },
    Enum {
        options: Vec<SettingEnumOption>,
    },
    String {
        #[serde(default)]
        placeholder: Option<String>,
        #[serde(default)]
        secret: bool,
    },
    StringList,
    ObjectList {
        item_fields: Vec<SettingFieldDescriptor>,
    },
}

/// Declarative descriptor for a single `.luau` extension setting field.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SettingFieldDescriptor {
    pub key: String,
    pub label: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub section: Option<String>,
    #[serde(flatten)]
    pub kind: SettingFieldType,
}

/// Runtime lifecycle badge of an installed `.luau` extension.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExtensionHealth {
    Active,
    Disabled,
    Error(String),
}

impl ExtensionHealth {
    /// Short badge label for the UI.
    #[must_use]
    pub const fn badge_label(&self) -> &'static str {
        match self {
            Self::Active => "Active",
            Self::Disabled => "Disabled",
            Self::Error(_) => "Error",
        }
    }
}

/// Metadata, health, schema, and live inline values for one installed `.luau` extension.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExtensionSettingsDescriptor {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    #[serde(default = "default_true")]
    pub is_bar_widget: bool,
    pub enabled: bool,
    pub status: ExtensionHealth,
    pub error_traceback: Option<String>,
    pub schema: Vec<SettingFieldDescriptor>,
    pub values: Map<String, Value>,
}

const fn default_true() -> bool {
    true
}

/// Summary of a pinned Start Menu entry shown on the Launcher settings page.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinnedItemSummary {
    pub id: String,
    pub label: String,
}

/// Live shell runtime diagnostics and toggle state exposed to Settings pages.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ShellDiagnostics {
    pub version_info: String,
    pub config_paths: Vec<(String, String)>,
    pub ipc_socket: String,
    pub compat_startmenu_socket: bool,
    pub notifications_dbus_owned: bool,
    pub notifications_owner_name: Option<String>,
    pub notifications_dnd: bool,
    pub monitor_workspace_blocks: Vec<(String, String)>,
    pub bar_hidden: bool,
    pub fullscreen_passthrough: bool,
    pub display_cutouts_enabled: bool,
    pub floating_bar: bool,
    pub floating_margin_x: f32,
    pub floating_margin_y: f32,
    pub top_inset_auto: bool,
    pub top_inset_px: f32,
    pub mirror_hyprland_rounding: bool,
    pub mirror_hyprland_animations: bool,
    pub hyprland_rounding: f32,
    pub hyprland_animations_enabled: bool,
}

impl Default for ShellDiagnostics {
    fn default() -> Self {
        Self {
            version_info: format!(
                "runeshell {} · startmenu-app {}",
                env!("CARGO_PKG_VERSION"),
                env!("CARGO_PKG_VERSION")
            ),
            config_paths: vec![
                (
                    "shell.json".to_owned(),
                    "~/.config/omarchy/shell.json".to_owned(),
                ),
                (
                    "shell.toml".to_owned(),
                    "~/.config/omarchy/shell.toml".to_owned(),
                ),
                (
                    "settings.toml".to_owned(),
                    "~/.config/omarchy-startmenu/settings.toml".to_owned(),
                ),
                (
                    "pins.toml".to_owned(),
                    "~/.config/omarchy-startmenu/pins.toml".to_owned(),
                ),
                (
                    "extensions".to_owned(),
                    "~/.config/runeshell/extensions".to_owned(),
                ),
            ],
            ipc_socket: "runeshell.sock".to_owned(),
            compat_startmenu_socket: false,
            notifications_dbus_owned: false,
            notifications_owner_name: None,
            notifications_dnd: false,
            monitor_workspace_blocks: Vec::new(),
            bar_hidden: false,
            fullscreen_passthrough: true,
            display_cutouts_enabled: true,
            floating_bar: false,
            floating_margin_x: 10.0,
            floating_margin_y: 8.0,
            top_inset_auto: true,
            top_inset_px: 31.0,
            mirror_hyprland_rounding: true,
            mirror_hyprland_animations: true,
            hyprland_rounding: 0.0,
            hyprland_animations_enabled: true,
        }
    }
}

/// Decoupled host interface used by [`super::SettingsState`] to inspect and mutate shell-wide
/// configuration, visual style overrides, `.luau` extensions, and live runtime diagnostics.
pub trait ShellSettingsHost: Send + Sync {
    /// Reads the current `shell.json` [`ShellConfig`].
    fn shell_config(&self) -> ShellConfig;

    /// Persists and applies an updated [`ShellConfig`] (`bar.position`, `bar.background`,
    /// `bar.layout`, `idle`, `disabledPlugins`).
    ///
    /// # Errors
    /// Returns a human-readable error message if persistence or reload fails.
    fn update_shell_config(&self, next: ShellConfig) -> Result<(), String>;

    /// Patches inline settings for `widget_id` in `bar.layout` via `update_entry_inline`.
    ///
    /// # Errors
    /// Returns an error if saving `shell.json` fails.
    fn update_widget_inline(
        &self,
        widget_id: &str,
        patch: &Map<String, Value>,
    ) -> Result<bool, String>;

    /// Reads the current `shell.toml` [`ShellStyleConfig`].
    fn shell_style(&self) -> ShellStyleConfig;

    /// Persists and applies an updated [`ShellStyleConfig`].
    ///
    /// # Errors
    /// Returns an error if saving `shell.toml` fails.
    fn update_shell_style(&self, next: ShellStyleConfig) -> Result<(), String>;

    /// Lists all discovered bundled and user `.luau` extensions with their schemas & health.
    fn list_extensions(&self) -> Vec<ExtensionSettingsDescriptor>;

    /// Enables or disables a `.luau` extension by `ext_id`.
    ///
    /// # Errors
    /// Returns an error if the extension cannot be toggled or persisted.
    fn set_extension_enabled(&self, ext_id: &str, enabled: bool) -> Result<(), String>;

    /// Hot-reloads a single `.luau` extension from disk.
    ///
    /// # Errors
    /// Returns an error if reloading fails.
    fn reload_extension(&self, ext_id: &str) -> Result<(), String>;

    /// Reloads all `.luau` extensions, `shell.json`, `shell.toml`, and launcher menu sources.
    ///
    /// # Errors
    /// Returns an error if reload fails.
    fn reload_all(&self) -> Result<(), String>;

    /// Persists a single schema-driven setting value for `ext_id` and notifies the extension.
    ///
    /// # Errors
    /// Returns an error if the update fails.
    fn update_extension_setting(&self, ext_id: &str, key: &str, value: Value)
    -> Result<(), String>;

    /// Resolves `(sans, mono)` CSS font family lists for Rune's `Tx::set_font_families` when the
    /// host needs to preserve additional fallback families (e.g. a registered system Nerd Font for
    /// Private Use Area glyphs). Returning `None` uses `Look::font_families()`.
    fn resolve_font_families(&self, _interface_font: Option<&str>) -> Option<(String, String)> {
        None
    }

    /// Reads live runtime diagnostics, paths, toggles, and monitor workspace assignments.
    fn diagnostics(&self) -> ShellDiagnostics;

    /// Sets `bar-off` hidden state.
    ///
    /// # Errors
    /// Returns an error if toggling fails.
    fn set_bar_hidden(&self, hidden: bool) -> Result<(), String> {
        let _ = hidden;
        Ok(())
    }

    /// Sets floating bar mode and X/Y margins.
    ///
    /// # Errors
    /// Returns an error if updating fails.
    fn set_floating_bar(&self, floating: bool, margin_x: f32, margin_y: f32) -> Result<(), String> {
        let _ = (floating, margin_x, margin_y);
        Ok(())
    }

    /// Sets fullscreen click-passthrough toggle.
    ///
    /// # Errors
    /// Returns an error if updating fails.
    fn set_fullscreen_passthrough(&self, enabled: bool) -> Result<(), String> {
        let _ = enabled;
        Ok(())
    }

    /// Sets display cutout/notch adaptation toggle.
    ///
    /// # Errors
    /// Returns an error if updating fails.
    fn set_display_cutouts_enabled(&self, enabled: bool) -> Result<(), String> {
        let _ = enabled;
        Ok(())
    }

    /// Emits a sample test notification card and returns its assigned notification ID.
    ///
    /// # Errors
    /// Returns an error if the notification service cannot emit a test card.
    fn send_test_notification(&self) -> Result<u32, String> {
        Ok(0)
    }

    /// Updates Hyprland geometry mirroring preferences (rounding & animations).
    ///
    /// # Errors
    /// Returns an error if updating fails.
    fn set_mirror_hyprland(&self, rounding: bool, animations: bool) -> Result<(), String> {
        let _ = (rounding, animations);
        Ok(())
    }

    /// Updates Start Menu top inset auto vs custom pixel value.
    ///
    /// # Errors
    /// Returns an error if updating fails.
    fn set_launcher_top_inset(&self, auto: bool, px: f32) -> Result<(), String> {
        let _ = (auto, px);
        Ok(())
    }

    /// Toggles `--compat-startmenu-socket` compatibility preference.
    ///
    /// # Errors
    /// Returns an error if updating fails.
    fn set_compat_startmenu_socket(&self, enabled: bool) -> Result<(), String> {
        let _ = enabled;
        Ok(())
    }

    /// Lists pinned Start Menu items (`pins.toml`).
    fn pinned_items(&self) -> Vec<PinnedItemSummary> {
        Vec::new()
    }

    /// Unpins a Start Menu item by `id`.
    ///
    /// # Errors
    /// Returns an error if unpinning fails.
    fn unpin_launcher_item(&self, id: &str) -> Result<(), String> {
        let _ = id;
        Ok(())
    }

    /// Reloads `omarchy-menu.jsonc` and launcher providers.
    ///
    /// # Errors
    /// Returns an error if reload fails.
    fn reload_launcher_menu(&self) -> Result<(), String> {
        Ok(())
    }

    /// Resets configuration to factory defaults (either globally or for a named page).
    ///
    /// # Errors
    /// Returns an error if reset fails.
    fn reset_defaults(&self, page: Option<&str>) -> Result<(), String> {
        let _ = page;
        Ok(())
    }
}

struct StandaloneInner {
    config: ShellConfig,
    style: ShellStyleConfig,
    extensions: Vec<ExtensionSettingsDescriptor>,
    diagnostics: ShellDiagnostics,
    pinned: Vec<PinnedItemSummary>,
    reload_counts: BTreeMap<String, u32>,
    reload_all_count: u32,
}

/// In-memory [`ShellSettingsHost`] used for standalone settings preview and headless unit tests.
pub struct StandaloneSettingsHost {
    inner: Mutex<StandaloneInner>,
}

impl Default for StandaloneSettingsHost {
    fn default() -> Self {
        Self::new()
    }
}

impl StandaloneSettingsHost {
    /// Creates a pre-populated standalone host with representative bar layout & `.luau` extension
    /// descriptors covering every schema control type.
    #[must_use]
    pub fn new() -> Self {
        let mut config = ShellConfig::default();
        config.bar.position = BarPosition::Top;
        config.bar.background = BarBackground::Opaque;
        config.bar.layout = default_sample_bar_layout();

        let extensions = default_sample_extensions();
        let pinned = vec![
            PinnedItemSummary {
                id: "apps.ghostty".to_owned(),
                label: "Ghostty".to_owned(),
            },
            PinnedItemSummary {
                id: "apps.chromium".to_owned(),
                label: "Chromium".to_owned(),
            },
        ];

        Self {
            inner: Mutex::new(StandaloneInner {
                config,
                style: ShellStyleConfig::default(),
                extensions,
                diagnostics: ShellDiagnostics::default(),
                pinned,
                reload_counts: BTreeMap::new(),
                reload_all_count: 0,
            }),
        }
    }

    /// Creates a standalone host with custom initial state (ideal for unit tests).
    #[must_use]
    pub fn with_state(
        config: ShellConfig,
        style: ShellStyleConfig,
        extensions: Vec<ExtensionSettingsDescriptor>,
        diagnostics: ShellDiagnostics,
    ) -> Self {
        Self {
            inner: Mutex::new(StandaloneInner {
                config,
                style,
                extensions,
                diagnostics,
                pinned: Vec::new(),
                reload_counts: BTreeMap::new(),
                reload_all_count: 0,
            }),
        }
    }

    /// Returns how many times `reload_extension` was called for `ext_id`.
    #[must_use]
    pub fn reload_count(&self, ext_id: &str) -> u32 {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .reload_counts
            .get(ext_id)
            .copied()
            .unwrap_or(0)
    }

    /// Returns how many times `reload_all` was invoked.
    #[must_use]
    pub fn reload_all_count(&self) -> u32 {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .reload_all_count
    }
}

impl ShellSettingsHost for StandaloneSettingsHost {
    fn shell_config(&self) -> ShellConfig {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .config
            .clone()
    }

    fn update_shell_config(&self, next: ShellConfig) -> Result<(), String> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.config = next;
        Ok(())
    }

    fn update_widget_inline(
        &self,
        widget_id: &str,
        patch: &Map<String, Value>,
    ) -> Result<bool, String> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let updated = guard.config.update_entry_inline(widget_id, patch);
        if let Some(ext) = guard.extensions.iter_mut().find(|e| e.id == widget_id) {
            for (k, v) in patch {
                if v.is_null() {
                    ext.values.shift_remove(k);
                } else {
                    ext.values.insert(k.clone(), v.clone());
                }
            }
        }
        Ok(updated)
    }

    fn shell_style(&self) -> ShellStyleConfig {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .style
            .clone()
    }

    fn update_shell_style(&self, next: ShellStyleConfig) -> Result<(), String> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.style = next;
        Ok(())
    }

    fn list_extensions(&self) -> Vec<ExtensionSettingsDescriptor> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .extensions
            .clone()
    }

    fn set_extension_enabled(&self, ext_id: &str, enabled: bool) -> Result<(), String> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.config.set_plugin_disabled(ext_id, !enabled);
        let Some(ext) = guard.extensions.iter_mut().find(|e| e.id == ext_id) else {
            return Err(format!("unknown extension `{ext_id}`"));
        };
        ext.enabled = enabled;
        if !matches!(ext.status, ExtensionHealth::Error(_)) {
            ext.status = if enabled {
                ExtensionHealth::Active
            } else {
                ExtensionHealth::Disabled
            };
        }
        Ok(())
    }

    fn reload_extension(&self, ext_id: &str) -> Result<(), String> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !guard.extensions.iter().any(|e| e.id == ext_id) {
            return Err(format!("unknown extension `{ext_id}`"));
        }
        *guard.reload_counts.entry(ext_id.to_owned()).or_insert(0) += 1;
        Ok(())
    }

    fn reload_all(&self) -> Result<(), String> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.reload_all_count = guard.reload_all_count.saturating_add(1);
        Ok(())
    }

    fn update_extension_setting(
        &self,
        ext_id: &str,
        key: &str,
        value: Value,
    ) -> Result<(), String> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(ext) = guard.extensions.iter_mut().find(|e| e.id == ext_id) else {
            return Err(format!("unknown extension `{ext_id}`"));
        };
        ext.values.insert(key.to_owned(), value.clone());
        let mut patch = Map::new();
        patch.insert(key.to_owned(), value);
        let _ = guard.config.update_entry_inline(ext_id, &patch);
        Ok(())
    }

    fn diagnostics(&self) -> ShellDiagnostics {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .diagnostics
            .clone()
    }

    fn set_bar_hidden(&self, hidden: bool) -> Result<(), String> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.diagnostics.bar_hidden = hidden;
        Ok(())
    }

    fn set_floating_bar(&self, floating: bool, margin_x: f32, margin_y: f32) -> Result<(), String> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.diagnostics.floating_bar = floating;
        guard.diagnostics.floating_margin_x = margin_x.max(0.0);
        guard.diagnostics.floating_margin_y = margin_y.max(0.0);
        Ok(())
    }

    fn set_fullscreen_passthrough(&self, enabled: bool) -> Result<(), String> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.diagnostics.fullscreen_passthrough = enabled;
        Ok(())
    }

    fn set_display_cutouts_enabled(&self, enabled: bool) -> Result<(), String> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.diagnostics.display_cutouts_enabled = enabled;
        Ok(())
    }

    fn send_test_notification(&self) -> Result<u32, String> {
        Ok(1)
    }

    fn set_mirror_hyprland(&self, rounding: bool, animations: bool) -> Result<(), String> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.diagnostics.mirror_hyprland_rounding = rounding;
        guard.diagnostics.mirror_hyprland_animations = animations;
        Ok(())
    }

    fn set_launcher_top_inset(&self, auto: bool, px: f32) -> Result<(), String> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.diagnostics.top_inset_auto = auto;
        if px.is_finite() {
            guard.diagnostics.top_inset_px = px.max(0.0);
        }
        Ok(())
    }

    fn set_compat_startmenu_socket(&self, enabled: bool) -> Result<(), String> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.diagnostics.compat_startmenu_socket = enabled;
        Ok(())
    }

    fn pinned_items(&self) -> Vec<PinnedItemSummary> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pinned
            .clone()
    }

    fn unpin_launcher_item(&self, id: &str) -> Result<(), String> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.pinned.retain(|item| item.id != id);
        Ok(())
    }

    fn reload_launcher_menu(&self) -> Result<(), String> {
        self.reload_all()
    }

    fn reset_defaults(&self, page: Option<&str>) -> Result<(), String> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match page {
            Some("bar") => {
                guard.config.bar.position = BarPosition::Top;
                guard.config.bar.background = BarBackground::Opaque;
                guard.config.bar.layout = default_sample_bar_layout();
                guard.diagnostics.floating_bar = false;
                guard.diagnostics.bar_hidden = false;
            }
            Some("appearance") => {
                guard.style = ShellStyleConfig::default();
            }
            Some("system") => {
                guard.config.idle = runeshell_services::IdleConfig::default();
            }
            Some("notifications") => {
                guard.config.notifications =
                    Some(runeshell_services::NotificationsConfig::default());
            }
            _ => {
                guard.config = ShellConfig::default();
                guard.config.bar.layout = default_sample_bar_layout();
                guard.style = ShellStyleConfig::default();
                guard.diagnostics = ShellDiagnostics::default();
            }
        }
        Ok(())
    }
}

/// Default bar layout mirroring Omarchy's reference 5-zone configuration.
#[must_use]
pub fn default_sample_bar_layout() -> BarLayout {
    BarLayout {
        left: vec![
            WidgetEntry::new("local.omarchy-startmenu"),
            WidgetEntry::new("omarchy.workspaces"),
        ],
        center_begin: vec![
            WidgetEntry::new("omarchy.indicators"),
            WidgetEntry::new("omarchy.weather"),
        ],
        center: vec![WidgetEntry::new("omarchy.clock")],
        center_end: vec![WidgetEntry::new("omarchy.elsewhen")],
        right: vec![
            WidgetEntry::new("omarchy.tray"),
            WidgetEntry::new("omarchy.media"),
            WidgetEntry::new("omarchy.network"),
            WidgetEntry::new("omarchy.power"),
        ],
        tray: Vec::new(),
        extra: Map::new(),
    }
}

/// Sample extension descriptors used by [`StandaloneSettingsHost`] when no live `ExtensionManager`
/// is attached yet.
#[must_use]
pub fn default_sample_extensions() -> Vec<ExtensionSettingsDescriptor> {
    let mut clock_values = Map::new();
    clock_values.insert("format".to_owned(), json!("dddd HH:mm"));
    clock_values.insert("weekStartDay".to_owned(), json!("monday"));
    clock_values.insert("birthYear".to_owned(), json!(1992));

    let mut tray_values = Map::new();
    tray_values.insert("pinned".to_owned(), json!([]));
    tray_values.insert("filterDuplicates".to_owned(), json!(true));

    let mut elsewhen_values = Map::new();
    elsewhen_values.insert("hour24".to_owned(), json!(true));
    elsewhen_values.insert("globeScale".to_owned(), json!(1.0));
    elsewhen_values.insert(
        "cities".to_owned(),
        json!([
            { "name": "San Francisco", "tz": "America/Los_Angeles" },
            { "name": "Tokyo", "tz": "Asia/Tokyo" }
        ]),
    );

    vec![
        ExtensionSettingsDescriptor {
            id: "omarchy.clock".to_owned(),
            name: "Clock & Calendar".to_owned(),
            version: "1.0.0".to_owned(),
            description: "Localized clock chip with Memento Mori & ISO week calendar panel."
                .to_owned(),
            is_bar_widget: true,
            enabled: true,
            status: ExtensionHealth::Active,
            error_traceback: None,
            schema: vec![
                SettingFieldDescriptor {
                    key: "format".to_owned(),
                    label: "Clock format".to_owned(),
                    description: Some("Primary horizontal bar date/time format.".to_owned()),
                    section: Some("Format".to_owned()),
                    kind: SettingFieldType::String {
                        placeholder: Some("dddd HH:mm".to_owned()),
                        secret: false,
                    },
                },
                SettingFieldDescriptor {
                    key: "weekStartDay".to_owned(),
                    label: "Week start day".to_owned(),
                    description: Some("First column in the calendar grid.".to_owned()),
                    section: Some("Calendar".to_owned()),
                    kind: SettingFieldType::Enum {
                        options: vec![
                            SettingEnumOption::new("monday", "Monday"),
                            SettingEnumOption::new("sunday", "Sunday"),
                        ],
                    },
                },
                SettingFieldDescriptor {
                    key: "birthYear".to_owned(),
                    label: "Memento Mori birth year".to_owned(),
                    description: Some("Year used to compute life progress bar.".to_owned()),
                    section: Some("Memento Mori".to_owned()),
                    kind: SettingFieldType::Int {
                        min: Some(1920),
                        max: Some(2026),
                        step: Some(1),
                        unit: Some("yr".to_owned()),
                    },
                },
            ],
            values: clock_values,
        },
        ExtensionSettingsDescriptor {
            id: "omarchy.tray".to_owned(),
            name: "System Tray".to_owned(),
            version: "1.0.0".to_owned(),
            description: "Collapsible SNI tray drawer with pinned icons & DBusMenu.".to_owned(),
            is_bar_widget: true,
            enabled: true,
            status: ExtensionHealth::Active,
            error_traceback: None,
            schema: vec![
                SettingFieldDescriptor {
                    key: "filterDuplicates".to_owned(),
                    label: "Hide duplicate system icons".to_owned(),
                    description: Some(
                        "Filter Omarchy-owned tray entries already represented on the bar."
                            .to_owned(),
                    ),
                    section: Some("Tray".to_owned()),
                    kind: SettingFieldType::Bool,
                },
                SettingFieldDescriptor {
                    key: "pinned".to_owned(),
                    label: "Pinned tray apps".to_owned(),
                    description: Some(
                        "SNI app IDs kept outside the collapsible drawer.".to_owned(),
                    ),
                    section: Some("Tray".to_owned()),
                    kind: SettingFieldType::StringList,
                },
            ],
            values: tray_values,
        },
        ExtensionSettingsDescriptor {
            id: "omarchy.elsewhen".to_owned(),
            name: "Elsewhen World Clock".to_owned(),
            version: "1.0.0".to_owned(),
            description: "World clock panel with interactive 3D globe and timezone cities."
                .to_owned(),
            is_bar_widget: true,
            enabled: true,
            status: ExtensionHealth::Active,
            error_traceback: None,
            schema: vec![
                SettingFieldDescriptor {
                    key: "hour24".to_owned(),
                    label: "24-hour clock".to_owned(),
                    description: Some("Display city clocks in 24-hour notation.".to_owned()),
                    section: Some("Display".to_owned()),
                    kind: SettingFieldType::Bool,
                },
                SettingFieldDescriptor {
                    key: "globeScale".to_owned(),
                    label: "Globe zoom scale".to_owned(),
                    description: Some("Visual scale multiplier for the daylight globe.".to_owned()),
                    section: Some("Display".to_owned()),
                    kind: SettingFieldType::Float {
                        min: Some(0.5),
                        max: Some(2.0),
                        step: Some(0.1),
                        unit: Some("x".to_owned()),
                    },
                },
                SettingFieldDescriptor {
                    key: "cities".to_owned(),
                    label: "World clock cities".to_owned(),
                    description: Some("Ordered cities shown in the Elsewhen panel.".to_owned()),
                    section: Some("Cities".to_owned()),
                    kind: SettingFieldType::ObjectList {
                        item_fields: vec![
                            SettingFieldDescriptor {
                                key: "name".to_owned(),
                                label: "City".to_owned(),
                                description: None,
                                section: None,
                                kind: SettingFieldType::String {
                                    placeholder: Some("City name".to_owned()),
                                    secret: false,
                                },
                            },
                            SettingFieldDescriptor {
                                key: "tz".to_owned(),
                                label: "IANA Timezone".to_owned(),
                                description: None,
                                section: None,
                                kind: SettingFieldType::String {
                                    placeholder: Some("America/New_York".to_owned()),
                                    secret: false,
                                },
                            },
                        ],
                    },
                },
            ],
            values: elsewhen_values,
        },
    ]
}

/// Human-readable display label for a [`BarZone`].
#[must_use]
pub const fn bar_zone_label(zone: BarZone) -> &'static str {
    match zone {
        BarZone::Left => "Left",
        BarZone::CenterBegin => "Center Begin",
        BarZone::Center => "Center",
        BarZone::CenterEnd => "Center End",
        BarZone::Right => "Right",
        BarZone::Tray => "Tray Drawer",
    }
}

/// Short stable key for a [`BarZone`].
#[must_use]
pub const fn bar_zone_key(zone: BarZone) -> &'static str {
    match zone {
        BarZone::Left => "left",
        BarZone::CenterBegin => "center-begin",
        BarZone::Center => "center",
        BarZone::CenterEnd => "center-end",
        BarZone::Right => "right",
        BarZone::Tray => "tray",
    }
}
