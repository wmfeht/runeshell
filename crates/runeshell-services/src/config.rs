//! Omarchy & RuneShell configuration (`shell.json`, `shell.toml`) and Hyprland geometry sync.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use tempfile::NamedTempFile;

use crate::ServiceError;

#[cfg(test)]
mod tests;

const DEFAULT_BASE_FONT_SIZE: f32 = 12.0;
const DEFAULT_IDLE_SCREENSAVER_SECS: u64 = 150;
const DEFAULT_IDLE_LOCK_SECS: u64 = 300;
const DEFAULT_GAPS_OUT: f32 = 8.0;

pub const DEFAULT_NOTIFICATION_WIDTH: u32 = 344;
pub const MIN_NOTIFICATION_WIDTH: u32 = 300;
pub const MAX_NOTIFICATION_WIDTH: u32 = 440;
pub const DEFAULT_NOTIFICATION_MAX_VISIBLE: usize = 4;
pub const MIN_NOTIFICATION_MAX_VISIBLE: usize = 1;
pub const MAX_NOTIFICATION_MAX_VISIBLE: usize = 8;
pub const DEFAULT_NOTIFICATION_TIMEOUT_MS: u32 = 8_000;
pub const DEFAULT_NOTIFICATION_LOW_TIMEOUT_MS: u32 = 5_000;
pub const DEFAULT_NOTIFICATION_CRITICAL_TIMEOUT_MS: u32 = 0;
pub const MIN_NOTIFICATION_TIMEOUT_MS: u32 = 1_000;
pub const MAX_NOTIFICATION_TIMEOUT_MS: u32 = 30_000;
pub const DEFAULT_NOTIFICATION_HISTORY_LIMIT: usize = 100;
pub const MIN_NOTIFICATION_HISTORY_LIMIT: usize = 20;
pub const MAX_NOTIFICATION_HISTORY_LIMIT: usize = 500;

/// Quickshell no-op bar placeholder ID selected in `shell.json` (`bar.id`) when RuneShell owns
/// the bar.
pub const RUNESHELL_QUICKSHELL_BAR_ID: &str = "local.runeshell-bar";

/// Non-bar Quickshell plugins (panel/service kinds) that RuneShell natively replaces and keeps
/// suppressed in `disabledPlugins` alongside `runeshellOwnedPlugins` while RuneShell owns the bar.
pub const QUICKSHELL_DEDUPED_PLUGINS: &[&str] =
    &["felixzsh.key-visualizer", "io.github.ilkaydnc.omargb"];

/// Screen edge where the shell bar is anchored (`bar.position`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BarPosition {
    #[default]
    Top,
    Bottom,
    Left,
    Right,
}

impl BarPosition {
    /// Returns `true` when the bar runs vertically along the left or right edge.
    #[must_use]
    pub const fn is_vertical(self) -> bool {
        matches!(self, Self::Left | Self::Right)
    }

    /// Returns `true` when the bar runs horizontally along the top or bottom edge.
    #[must_use]
    pub const fn is_horizontal(self) -> bool {
        matches!(self, Self::Top | Self::Bottom)
    }
}

/// Visual backdrop mode for the shell bar (`bar.background`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BarBackground {
    #[default]
    Opaque,
    Glassy,
    None,
}

/// Logical slot container inside [`BarLayout`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BarZone {
    Left,
    CenterBegin,
    Center,
    CenterEnd,
    Right,
    Tray,
}

impl BarZone {
    /// All six layout containers in declaration order.
    pub const ALL: [Self; 6] = [
        Self::Left,
        Self::CenterBegin,
        Self::Center,
        Self::CenterEnd,
        Self::Right,
        Self::Tray,
    ];
}

/// A single bar widget placement in `bar.layout.*` with inline extension settings.
///
/// Preserves declaration order and arbitrary unknown inline settings across round-trips.
#[derive(Clone, Debug, PartialEq)]
pub struct WidgetEntry {
    pub id: String,
    pub settings: serde_json::Map<String, serde_json::Value>,
}

impl WidgetEntry {
    /// Creates a new widget entry with empty inline settings.
    #[must_use]
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            settings: serde_json::Map::new(),
        }
    }

    /// Looks up an inline setting value by key.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&serde_json::Value> {
        self.settings.get(key)
    }

    /// Applies a JSON merge patch to this entry's inline settings.
    ///
    /// Keys named `"id"` are ignored to protect widget identity. `null` values remove the key
    /// while preserving the insertion order of remaining settings; non-null values insert or
    /// overwrite in place.
    pub fn apply_patch(&mut self, patch: &serde_json::Map<String, serde_json::Value>) {
        for (key, value) in patch {
            if key == "id" {
                continue;
            }
            if value.is_null() {
                self.settings.shift_remove(key);
            } else {
                self.settings.insert(key.clone(), value.clone());
            }
        }
    }
}

impl Serialize for WidgetEntry {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;

        let mut map = serializer.serialize_map(Some(1 + self.settings.len()))?;
        map.serialize_entry("id", &self.id)?;
        for (key, value) in &self.settings {
            if key == "id" {
                continue;
            }
            map.serialize_entry(key, value)?;
        }
        map.end()
    }
}

impl<'de> Deserialize<'de> for WidgetEntry {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error;

        let raw = serde_json::Value::deserialize(deserializer)?;
        match raw {
            serde_json::Value::String(id) => Ok(Self::new(id)),
            serde_json::Value::Object(mut obj) => {
                let id_val = obj
                    .shift_remove("id")
                    .ok_or_else(|| D::Error::missing_field("id"))?;
                let id = id_val
                    .as_str()
                    .ok_or_else(|| D::Error::custom("widget entry `id` must be a string"))?
                    .to_owned();
                Ok(Self { id, settings: obj })
            }
            other => Err(D::Error::custom(format!(
                "expected widget entry object or string, found {other}"
            ))),
        }
    }
}

/// 5-zone bar layout plus the collapsible `tray` drawer section (`bar.layout`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BarLayout {
    #[serde(default)]
    pub left: Vec<WidgetEntry>,
    #[serde(default)]
    pub center_begin: Vec<WidgetEntry>,
    #[serde(default)]
    pub center: Vec<WidgetEntry>,
    #[serde(default)]
    pub center_end: Vec<WidgetEntry>,
    #[serde(default)]
    pub right: Vec<WidgetEntry>,
    #[serde(default)]
    pub tray: Vec<WidgetEntry>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

impl BarLayout {
    /// Returns the widget list for `zone`.
    #[must_use]
    pub fn zone(&self, zone: BarZone) -> &[WidgetEntry] {
        match zone {
            BarZone::Left => &self.left,
            BarZone::CenterBegin => &self.center_begin,
            BarZone::Center => &self.center,
            BarZone::CenterEnd => &self.center_end,
            BarZone::Right => &self.right,
            BarZone::Tray => &self.tray,
        }
    }

    /// Returns a mutable reference to the widget list for `zone`.
    pub fn zone_mut(&mut self, zone: BarZone) -> &mut Vec<WidgetEntry> {
        match zone {
            BarZone::Left => &mut self.left,
            BarZone::CenterBegin => &mut self.center_begin,
            BarZone::Center => &mut self.center,
            BarZone::CenterEnd => &mut self.center_end,
            BarZone::Right => &mut self.right,
            BarZone::Tray => &mut self.tray,
        }
    }

    /// Finds the first [`WidgetEntry`] with `id` across all five zones and the tray drawer.
    #[must_use]
    pub fn find_entry(&self, id: &str) -> Option<(BarZone, &WidgetEntry)> {
        for zone in BarZone::ALL {
            if let Some(entry) = self.zone(zone).iter().find(|e| e.id == id) {
                return Some((zone, entry));
            }
        }
        None
    }

    /// Finds a mutable reference to the first [`WidgetEntry`] with `id`.
    pub fn find_entry_mut(&mut self, id: &str) -> Option<&mut WidgetEntry> {
        self.left
            .iter_mut()
            .chain(self.center_begin.iter_mut())
            .chain(self.center.iter_mut())
            .chain(self.center_end.iter_mut())
            .chain(self.right.iter_mut())
            .chain(self.tray.iter_mut())
            .find(|e| e.id == id)
    }
}

/// Top-level `bar` section of `shell.json`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BarConfig {
    #[serde(default)]
    pub position: BarPosition,
    #[serde(default)]
    pub background: BarBackground,
    #[serde(default)]
    pub layout: BarLayout,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

impl BarConfig {
    /// Returns the configured Quickshell bar plugin ID (`bar.id`), if present.
    #[must_use]
    pub fn id(&self) -> Option<&str> {
        self.extra.get("id").and_then(serde_json::Value::as_str)
    }
}

/// Idle / screensaver / lock timeout configuration (`idle` section of `shell.json`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IdleConfig {
    #[serde(default = "default_idle_screensaver")]
    pub screensaver: u64,
    #[serde(default = "default_idle_lock")]
    pub lock: u64,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

impl Default for IdleConfig {
    fn default() -> Self {
        Self {
            screensaver: DEFAULT_IDLE_SCREENSAVER_SECS,
            lock: DEFAULT_IDLE_LOCK_SECS,
            extra: serde_json::Map::new(),
        }
    }
}

const fn default_idle_screensaver() -> u64 {
    DEFAULT_IDLE_SCREENSAVER_SECS
}

const fn default_idle_lock() -> u64 {
    DEFAULT_IDLE_LOCK_SECS
}

const fn default_true() -> bool {
    true
}

const fn default_notif_width() -> u32 {
    DEFAULT_NOTIFICATION_WIDTH
}

const fn default_notif_max_visible() -> usize {
    DEFAULT_NOTIFICATION_MAX_VISIBLE
}

const fn default_notif_timeout_ms() -> u32 {
    DEFAULT_NOTIFICATION_TIMEOUT_MS
}

const fn default_notif_low_timeout_ms() -> u32 {
    DEFAULT_NOTIFICATION_LOW_TIMEOUT_MS
}

const fn default_notif_critical_timeout_ms() -> u32 {
    DEFAULT_NOTIFICATION_CRITICAL_TIMEOUT_MS
}

const fn default_notif_history_limit() -> usize {
    DEFAULT_NOTIFICATION_HISTORY_LIMIT
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde skip_serializing_if requires &T"
)]
const fn is_false(value: &bool) -> bool {
    !*value
}

/// Screen corner or edge where notification toast cards are anchored (`notifications.anchor`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NotificationAnchor {
    #[default]
    TopRight,
    TopCenter,
    TopLeft,
    BottomRight,
    BottomCenter,
    BottomLeft,
}

impl NotificationAnchor {
    /// All six supported toast anchor positions.
    pub const ALL: [Self; 6] = [
        Self::TopRight,
        Self::TopCenter,
        Self::TopLeft,
        Self::BottomRight,
        Self::BottomCenter,
        Self::BottomLeft,
    ];

    /// Returns `true` when toasts stack downward from the top edge.
    #[must_use]
    pub const fn is_top(self) -> bool {
        matches!(self, Self::TopRight | Self::TopCenter | Self::TopLeft)
    }

    /// Returns `true` when toasts stack upward from the bottom edge.
    #[must_use]
    pub const fn is_bottom(self) -> bool {
        !self.is_top()
    }
}

/// Freedesktop notification urgency level (`0 = low`, `1 = normal`, `2 = critical`).
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "kebab-case")]
pub enum NotificationUrgency {
    Low,
    #[default]
    Normal,
    Critical,
}

impl NotificationUrgency {
    /// Converts a Freedesktop D-Bus `urgency` byte (`0`, `1`, `2`) into [`Self`].
    #[must_use]
    pub const fn from_dbus_byte(raw: u8) -> Self {
        match raw {
            0 => Self::Low,
            2 => Self::Critical,
            _ => Self::Normal,
        }
    }

    /// Converts [`Self`] into its Freedesktop D-Bus `urgency` byte (`0`, `1`, `2`).
    #[must_use]
    pub const fn as_dbus_byte(self) -> u8 {
        match self {
            Self::Low => 0,
            Self::Normal => 1,
            Self::Critical => 2,
        }
    }
}

/// Ordered per-app / pattern notification matching rule (`notifications.rules[*]`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationRule {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop_entry: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub urgency: Option<NotificationUrgency>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary_contains: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub mute: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub ignore: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub bypass_dnd: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub urgency_override: Option<NotificationUrgency>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

/// Native notification daemon & toast overlay configuration (`notifications` section of `shell.json`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationsConfig {
    #[serde(default)]
    pub anchor: NotificationAnchor,
    #[serde(default = "default_notif_width")]
    pub width: u32,
    #[serde(default = "default_notif_max_visible")]
    pub max_visible: usize,
    #[serde(default = "default_notif_timeout_ms")]
    pub default_timeout_ms: u32,
    #[serde(default = "default_notif_low_timeout_ms")]
    pub low_timeout_ms: u32,
    #[serde(default = "default_notif_critical_timeout_ms")]
    pub critical_timeout_ms: u32,
    #[serde(default = "default_true")]
    pub pause_on_hover: bool,
    #[serde(default = "default_true")]
    pub quiet_on_fullscreen: bool,
    #[serde(default = "default_true")]
    pub critical_bypasses_dnd: bool,
    #[serde(default = "default_true")]
    pub group_by_app: bool,
    #[serde(default)]
    pub sound_enabled: bool,
    #[serde(default = "default_notif_history_limit")]
    pub history_limit: usize,
    #[serde(default = "default_true")]
    pub persist_history: bool,
    #[serde(default)]
    pub muted_apps: Vec<String>,
    #[serde(default)]
    pub rules: Vec<NotificationRule>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

impl Default for NotificationsConfig {
    fn default() -> Self {
        Self {
            anchor: NotificationAnchor::TopRight,
            width: DEFAULT_NOTIFICATION_WIDTH,
            max_visible: DEFAULT_NOTIFICATION_MAX_VISIBLE,
            default_timeout_ms: DEFAULT_NOTIFICATION_TIMEOUT_MS,
            low_timeout_ms: DEFAULT_NOTIFICATION_LOW_TIMEOUT_MS,
            critical_timeout_ms: DEFAULT_NOTIFICATION_CRITICAL_TIMEOUT_MS,
            pause_on_hover: true,
            quiet_on_fullscreen: true,
            critical_bypasses_dnd: true,
            group_by_app: true,
            sound_enabled: false,
            history_limit: DEFAULT_NOTIFICATION_HISTORY_LIMIT,
            persist_history: true,
            muted_apps: Vec::new(),
            rules: Vec::new(),
            extra: serde_json::Map::new(),
        }
    }
}

impl NotificationsConfig {
    /// Returns a copy with all numeric knobs clamped to their approved safe bounds.
    #[must_use]
    pub fn clamped(&self) -> Self {
        let mut out = self.clone();
        out.width = out
            .width
            .clamp(MIN_NOTIFICATION_WIDTH, MAX_NOTIFICATION_WIDTH);
        out.max_visible = out
            .max_visible
            .clamp(MIN_NOTIFICATION_MAX_VISIBLE, MAX_NOTIFICATION_MAX_VISIBLE);
        out.default_timeout_ms = out
            .default_timeout_ms
            .clamp(MIN_NOTIFICATION_TIMEOUT_MS, MAX_NOTIFICATION_TIMEOUT_MS);
        out.low_timeout_ms = out
            .low_timeout_ms
            .clamp(MIN_NOTIFICATION_TIMEOUT_MS, MAX_NOTIFICATION_TIMEOUT_MS);
        out.critical_timeout_ms = if out.critical_timeout_ms == 0 {
            0
        } else {
            out.critical_timeout_ms
                .clamp(MIN_NOTIFICATION_TIMEOUT_MS, MAX_NOTIFICATION_TIMEOUT_MS)
        };
        out.history_limit = out.history_limit.clamp(
            MIN_NOTIFICATION_HISTORY_LIMIT,
            MAX_NOTIFICATION_HISTORY_LIMIT,
        );
        out
    }
}

/// Alias matching design documentation referring to the `shell.json` root schema.
pub type ShellJsonConfig = ShellConfig;

/// Omarchy / RuneShell `shell.json` schema with lossless round-trip preservation of unknown fields.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShellConfig {
    #[serde(default)]
    pub bar: BarConfig,
    #[serde(default)]
    pub idle: IdleConfig,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notifications: Option<NotificationsConfig>,
    #[serde(default)]
    pub disabled_plugins: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub runeshell_owned_plugins: Vec<String>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

impl ShellConfig {
    /// Parses a [`ShellConfig`] from a JSON string.
    ///
    /// # Errors
    /// Returns [`ServiceError::Json`] if the JSON is malformed or violates the schema.
    pub fn from_json_str(raw: &str) -> Result<Self, ServiceError> {
        Ok(serde_json::from_str(raw)?)
    }

    /// Serializes this config to pretty-printed JSON with a trailing newline.
    ///
    /// # Errors
    /// Returns [`ServiceError::Json`] if serialization fails.
    pub fn to_json_string_pretty(&self) -> Result<String, ServiceError> {
        let mut text = serde_json::to_string_pretty(self)?;
        text.push('\n');
        Ok(text)
    }

    /// Loads `shell.json` from `path`, returning `Ok(ShellConfig::default())` if the file does
    /// not exist yet.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if reading or parsing an existing file fails.
    pub fn load_from_path(path: &Path) -> Result<Self, ServiceError> {
        if !path.is_file() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)?;
        Self::from_json_str(&raw)
    }

    /// Loads `shell.json` from the active config location (`~/.config/runeshell/shell.json`
    /// override if present, otherwise `~/.config/omarchy/shell.json`), falling back to defaults
    /// when absent or unreadable.
    #[must_use]
    pub fn load_default() -> Self {
        let path = resolve_shell_json_path();
        match Self::load_from_path(&path) {
            Ok(cfg) => cfg,
            Err(err) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %err,
                    "failed to parse shell.json; falling back to defaults"
                );
                Self::default()
            }
        }
    }

    /// Returns the effective clamped [`NotificationsConfig`], falling back to approved defaults
    /// when the optional `"notifications"` object is absent from `shell.json`.
    #[must_use]
    pub fn effective_notifications(&self) -> NotificationsConfig {
        self.notifications
            .as_ref()
            .map_or_else(NotificationsConfig::default, NotificationsConfig::clamped)
    }

    /// Returns `true` if `plugin_id` is disabled for RuneShell.
    ///
    /// Plugins listed in `runeshellOwnedPlugins` are always considered enabled in RuneShell even
    /// when also listed in `disabledPlugins` (which suppresses Quickshell's duplicate panel or
    /// background service while RuneShell natively renders the extension).
    #[must_use]
    pub fn is_plugin_disabled(&self, plugin_id: &str) -> bool {
        if self
            .runeshell_owned_plugins
            .iter()
            .any(|id| id == plugin_id)
        {
            return false;
        }
        self.disabled_plugins.iter().any(|id| id == plugin_id)
    }

    /// Marks `plugin_id` as disabled or enabled in `shell.json`.
    ///
    /// - When disabling a plugin, any matching entry in `runeshellOwnedPlugins` is removed and
    ///   `plugin_id` is added to `disabledPlugins` so both RuneShell and Quickshell disable it.
    /// - When enabling a Quickshell-deduped plugin (`felixzsh.key-visualizer` or
    ///   `io.github.ilkaydnc.omargb`) while RuneShell owns the Quickshell bar
    ///   (`bar.id == "local.runeshell-bar"`), `plugin_id` is recorded in `runeshellOwnedPlugins`
    ///   and kept in `disabledPlugins` so Quickshell stays suppressed and `uninstall-local.sh`
    ///   still restores it cleanly.
    /// - When enabling any other plugin that is already owned by RuneShell
    ///   (`runeshellOwnedPlugins`), `disabledPlugins` is left intact; otherwise `plugin_id` is
    ///   removed from `disabledPlugins`.
    pub fn set_plugin_disabled(&mut self, plugin_id: &str, disabled: bool) {
        if disabled {
            self.runeshell_owned_plugins.retain(|id| id != plugin_id);
            if !self.disabled_plugins.iter().any(|id| id == plugin_id) {
                self.disabled_plugins.push(plugin_id.to_owned());
            }
            return;
        }

        let is_quickshell_deduped = QUICKSHELL_DEDUPED_PLUGINS.contains(&plugin_id);
        let runeshell_owns_bar = self.bar.id() == Some(RUNESHELL_QUICKSHELL_BAR_ID);

        if is_quickshell_deduped && runeshell_owns_bar {
            if !self
                .runeshell_owned_plugins
                .iter()
                .any(|id| id == plugin_id)
            {
                self.runeshell_owned_plugins.push(plugin_id.to_owned());
            }
            if !self.disabled_plugins.iter().any(|id| id == plugin_id) {
                self.disabled_plugins.push(plugin_id.to_owned());
            }
        } else if !self
            .runeshell_owned_plugins
            .iter()
            .any(|id| id == plugin_id)
        {
            self.disabled_plugins.retain(|id| id != plugin_id);
        }
    }

    /// Applies an inline settings patch to the widget matching `widget_id` across all bar zones
    /// and the tray drawer.
    ///
    /// Returns `true` if a matching widget entry was found and updated, or `false` if `widget_id`
    /// is not currently placed in `bar.layout`. Unrelated entries, settings, and top-level keys
    /// are preserved verbatim.
    pub fn update_entry_inline(
        &mut self,
        widget_id: &str,
        patch: &serde_json::Map<String, serde_json::Value>,
    ) -> bool {
        let Some(entry) = self.bar.layout.find_entry_mut(widget_id) else {
            return false;
        };
        entry.apply_patch(patch);
        true
    }

    /// Persists `self` atomically to `path` via a sibling temporary file + POSIX rename so
    /// readers never observe a half-written `shell.json`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if serialization, temp-file creation, sync, or rename fails.
    pub fn save_atomic(&self, path: &Path) -> Result<(), ServiceError> {
        let json = self.to_json_string_pretty()?;
        write_file_atomic(path, json.as_bytes())
    }
}

/// `[font]` section of `shell.toml`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct FontStyleConfig {
    pub base_size: f32,
}

impl Default for FontStyleConfig {
    fn default() -> Self {
        Self {
            base_size: DEFAULT_BASE_FONT_SIZE,
        }
    }
}

/// `[hyprland]` section of `shell.toml`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct HyprlandStyleConfig {
    pub active_border_width: Option<u32>,
}

/// Border-only visual override sections (`[popups]`, `[tooltip]`, `[notifications]`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct SurfaceBorderConfig {
    pub border_width: Option<u32>,
}

/// Border width + color override sections (`[launcher]`, `[menu]`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct BorderedSurfaceConfig {
    pub border_width: Option<u32>,
    pub border: Option<String>,
}

/// Omarchy / RuneShell visual style overrides parsed from `shell.toml`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct ShellStyleConfig {
    pub font: FontStyleConfig,
    pub hyprland: HyprlandStyleConfig,
    pub popups: SurfaceBorderConfig,
    pub tooltip: SurfaceBorderConfig,
    pub launcher: BorderedSurfaceConfig,
    pub menu: BorderedSurfaceConfig,
    pub notifications: SurfaceBorderConfig,
}

impl ShellStyleConfig {
    /// Returns the proportional UI scale factor (`base_size / 12.0`).
    #[must_use]
    pub fn font_scale(&self) -> f32 {
        if self.font.base_size.is_finite() && self.font.base_size > 0.0 {
            self.font.base_size / DEFAULT_BASE_FONT_SIZE
        } else {
            1.0
        }
    }

    /// Parses a [`ShellStyleConfig`] from a TOML string.
    ///
    /// # Errors
    /// Returns [`ServiceError::Toml`] if the TOML is malformed.
    pub fn from_toml_str(raw: &str) -> Result<Self, ServiceError> {
        Ok(toml::from_str(raw)?)
    }

    /// Loads `shell.toml` from `path`, returning defaults if the file does not exist.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if reading or parsing an existing file fails.
    pub fn load_from_path(path: &Path) -> Result<Self, ServiceError> {
        if !path.is_file() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)?;
        Self::from_toml_str(&raw)
    }

    /// Loads `shell.toml` from the active config location (`~/.config/runeshell/shell.toml`
    /// override if present, otherwise `~/.config/omarchy/shell.toml`), falling back to defaults.
    #[must_use]
    pub fn load_default() -> Self {
        let path = resolve_shell_toml_path();
        match Self::load_from_path(&path) {
            Ok(style) => style,
            Err(err) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %err,
                    "failed to parse shell.toml; falling back to defaults"
                );
                Self::default()
            }
        }
    }

    /// Persists `self` atomically to `path` via a sibling temp file + rename.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if serialization or atomic persistence fails.
    pub fn save_atomic(&self, path: &Path) -> Result<(), ServiceError> {
        let rendered = toml::to_string_pretty(self)?;
        write_file_atomic(path, rendered.as_bytes())
    }
}

/// Live Hyprland visual geometry synced via `j/getoption` on startup and `configreloaded`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HyprlandGeometry {
    pub corner_radius: f32,
    pub gaps_out: f32,
    pub animations_enabled: bool,
    pub active_border: Option<String>,
    pub active_border_size: Option<u32>,
}

impl Default for HyprlandGeometry {
    fn default() -> Self {
        Self {
            corner_radius: 0.0,
            gaps_out: DEFAULT_GAPS_OUT,
            animations_enabled: true,
            active_border: None,
            active_border_size: None,
        }
    }
}

impl HyprlandGeometry {
    /// Builds [`HyprlandGeometry`] from optional raw `j/getoption` JSON values.
    #[must_use]
    pub fn from_options(
        rounding: Option<&serde_json::Value>,
        gaps_out: Option<&serde_json::Value>,
        animations_enabled: Option<&serde_json::Value>,
        active_border: Option<&serde_json::Value>,
        active_border_size: Option<&serde_json::Value>,
    ) -> Self {
        let defaults = Self::default();
        Self {
            corner_radius: rounding
                .and_then(parse_option_f32)
                .map(|v| v.max(0.0))
                .unwrap_or(defaults.corner_radius),
            gaps_out: gaps_out
                .and_then(parse_gaps_out_option)
                .map(|v| v.max(0.0))
                .unwrap_or(defaults.gaps_out),
            animations_enabled: animations_enabled
                .and_then(parse_option_bool)
                .unwrap_or(defaults.animations_enabled),
            active_border: active_border.and_then(parse_option_string),
            active_border_size: active_border_size.and_then(parse_option_u32),
        }
    }
}

/// Extracts a numeric `f32` value from a Hyprland `j/getoption` JSON object.
#[must_use]
pub fn parse_option_f32(value: &serde_json::Value) -> Option<f32> {
    if let Some(f) = value.get("float").and_then(serde_json::Value::as_f64) {
        return Some(f as f32);
    }
    if let Some(i) = value.get("int").and_then(serde_json::Value::as_i64) {
        return Some(i as f32);
    }
    if let Some(raw) = value
        .get("custom")
        .or_else(|| value.get("str"))
        .and_then(serde_json::Value::as_str)
    {
        return raw.split_whitespace().next()?.parse::<f32>().ok();
    }
    None
}

/// Extracts an unsigned integer value from a Hyprland `j/getoption` JSON object.
#[must_use]
pub fn parse_option_u32(value: &serde_json::Value) -> Option<u32> {
    if let Some(i) = value.get("int").and_then(serde_json::Value::as_i64) {
        return u32::try_from(i).ok();
    }
    if let Some(f) = value.get("float").and_then(serde_json::Value::as_f64)
        && f.is_finite()
        && f >= 0.0
    {
        return Some(f.round() as u32);
    }
    if let Some(raw) = value
        .get("custom")
        .or_else(|| value.get("str"))
        .and_then(serde_json::Value::as_str)
    {
        return raw.split_whitespace().next()?.parse::<u32>().ok();
    }
    None
}

/// Extracts a boolean value from a Hyprland `j/getoption` JSON object (`int != 0` or `"true"`).
#[must_use]
pub fn parse_option_bool(value: &serde_json::Value) -> Option<bool> {
    if let Some(b) = value.get("int").and_then(serde_json::Value::as_i64) {
        return Some(b != 0);
    }
    if let Some(b) = value.get("bool").and_then(serde_json::Value::as_bool) {
        return Some(b);
    }
    if let Some(raw) = value
        .get("str")
        .or_else(|| value.get("custom"))
        .and_then(serde_json::Value::as_str)
    {
        return match raw.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => Some(true),
            "0" | "false" | "no" | "off" => Some(false),
            _ => None,
        };
    }
    None
}

/// Extracts a non-empty string value from a Hyprland `j/getoption` JSON object (`custom` or `str`).
#[must_use]
pub fn parse_option_string(value: &serde_json::Value) -> Option<String> {
    let raw = value
        .get("custom")
        .or_else(|| value.get("str"))
        .and_then(serde_json::Value::as_str)?
        .trim();
    (!raw.is_empty()).then(|| raw.to_owned())
}

/// Parses Hyprland's `general:gaps_out` response, which may be an integer or a CSS-like
/// `"top right bottom left"` custom spacing string.
#[must_use]
pub fn parse_gaps_out_option(value: &serde_json::Value) -> Option<f32> {
    if let Some(raw) = value
        .get("custom")
        .or_else(|| value.get("str"))
        .and_then(serde_json::Value::as_str)
        && let Some(token) = raw
            .split(|c: char| c.is_whitespace() || c == ',')
            .find(|s| !s.is_empty())
        && let Ok(parsed) = token.parse::<f32>()
    {
        return Some(parsed);
    }
    parse_option_f32(value)
}

/// Writes `bytes` atomically to `path` using a temporary file in the same parent directory.
///
/// # Errors
/// Returns [`ServiceError::Io`] on directory creation, write, sync, or rename failures.
pub fn write_file_atomic(path: &Path, bytes: &[u8]) -> Result<(), ServiceError> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;

    let mut tmp = NamedTempFile::new_in(parent)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)
        .map_err(|err| ServiceError::Io(err.error))?;
    Ok(())
}

/// Returns `$XDG_CONFIG_HOME` or `~/.config`.
#[must_use]
pub fn xdg_config_home() -> PathBuf {
    if let Some(cfg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(cfg);
    }
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map_or_else(|| PathBuf::from("/"), PathBuf::from);
    home.join(".config")
}

/// Returns `~/.config/omarchy` (respecting `XDG_CONFIG_HOME`).
#[must_use]
pub fn omarchy_config_dir() -> PathBuf {
    xdg_config_home().join("omarchy")
}

/// Returns `~/.config/runeshell` (respecting `XDG_CONFIG_HOME`).
#[must_use]
pub fn runeshell_config_dir() -> PathBuf {
    xdg_config_home().join("runeshell")
}

/// Resolves the active `shell.json` path: `~/.config/runeshell/shell.json` if it exists,
/// otherwise `~/.config/omarchy/shell.json`.
#[must_use]
pub fn resolve_shell_json_path() -> PathBuf {
    resolve_override_path(&runeshell_config_dir(), &omarchy_config_dir(), "shell.json")
}

/// Resolves the active `shell.toml` path: `~/.config/runeshell/shell.toml` if it exists,
/// otherwise `~/.config/omarchy/shell.toml`.
#[must_use]
pub fn resolve_shell_toml_path() -> PathBuf {
    resolve_override_path(&runeshell_config_dir(), &omarchy_config_dir(), "shell.toml")
}

/// Resolves `override_dir/file_name` if it is a file, otherwise `base_dir/file_name`.
#[must_use]
pub fn resolve_override_path(override_dir: &Path, base_dir: &Path, file_name: &str) -> PathBuf {
    let candidate = override_dir.join(file_name);
    if candidate.is_file() {
        candidate
    } else {
        base_dir.join(file_name)
    }
}

/// Returns all candidate configuration file paths watched for live reload.
#[must_use]
pub fn watched_config_paths() -> Vec<PathBuf> {
    let omarchy = omarchy_config_dir();
    let runeshell = runeshell_config_dir();
    vec![
        omarchy.join("shell.json"),
        omarchy.join("shell.toml"),
        runeshell.join("shell.json"),
        runeshell.join("shell.toml"),
    ]
}
