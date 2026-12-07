//! Live [`ShellSettingsHost`] bridge connecting the Unified Interactive Shell Settings Window
//! (`WI-08`) directly to [`ShellController`], [`ServiceHub`], [`ExtensionManager`], and the
//! embedded Start Menu [`startmenu_app::LauncherOverlayHandle`].

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};

use runeshell_luau::{
    EnumOption as LuauEnumOption, ExtensionManager, ExtensionStatus as LuauExtensionStatus,
    ExtensionSummary, SettingFieldKind as LuauFieldKind, SettingFieldSchema as LuauFieldSchema,
};
use runeshell_services::{
    ServiceHub, ShellConfig, ShellStyleConfig,
    config::{resolve_shell_json_path, resolve_shell_toml_path},
};
use serde_json::{Map, Value};
use startmenu_app::settings::{
    ExtensionHealth, ExtensionSettingsDescriptor, PinnedItemSummary, SettingEnumOption,
    SettingFieldDescriptor, SettingFieldType, ShellDiagnostics, ShellSettingsHost,
};
use startmenu_omarchy::{OmarchyPaths, PinEntry, PinStore};
use startmenu_style::LauncherSettings;

use crate::host::ShellController;

/// Top-level `shell.json` extra object key storing inline settings for extensions not currently
/// placed in `bar.layout` so edits in Settings → Widgets & Extensions persist losslessly.
pub const EXTENSION_SETTINGS_EXTRA_KEY: &str = "extensionSettings";

/// Live runtime toggles shared between [`ShellController`] and [`ShellControllerSettingsHost`].
#[derive(Clone, Debug, PartialEq)]
pub struct RuntimeShellSettings {
    pub fullscreen_passthrough: bool,
    pub display_cutouts_enabled: bool,
    pub mirror_hyprland_rounding: bool,
    pub mirror_hyprland_animations: bool,
    pub top_inset_auto: bool,
    pub top_inset_px: f32,
    pub floating_margin_x: f32,
    pub floating_margin_y: f32,
    pub compat_startmenu_socket: bool,
}

impl Default for RuntimeShellSettings {
    fn default() -> Self {
        Self {
            fullscreen_passthrough: true,
            display_cutouts_enabled: true,
            mirror_hyprland_rounding: true,
            mirror_hyprland_animations: true,
            top_inset_auto: true,
            top_inset_px: startmenu_app::state::DEFAULT_TOP_INSET,
            floating_margin_x: 10.0,
            floating_margin_y: 8.0,
            compat_startmenu_socket: false,
        }
    }
}

/// Live [`ShellSettingsHost`] backed by [`ShellController`] and [`ServiceHub`].
pub struct ShellControllerSettingsHost {
    controller: Weak<ShellController>,
    hub: ServiceHub,
    extensions: Option<Arc<Mutex<ExtensionManager>>>,
    runtime_settings: Arc<Mutex<RuntimeShellSettings>>,
    socket_path_display: String,
    omarchy_paths: OmarchyPaths,
    shell_json_path: PathBuf,
    shell_toml_path: PathBuf,
}

impl ShellControllerSettingsHost {
    /// Creates a live settings bridge bound to `controller` using default resolved Omarchy/RuneShell
    /// `shell.json` and `shell.toml` paths.
    #[must_use]
    pub fn new(
        controller: Weak<ShellController>,
        hub: ServiceHub,
        extensions: Option<Arc<Mutex<ExtensionManager>>>,
        runtime_settings: Arc<Mutex<RuntimeShellSettings>>,
        socket_path_display: String,
    ) -> Self {
        Self {
            controller,
            hub,
            extensions,
            runtime_settings,
            socket_path_display,
            omarchy_paths: OmarchyPaths::discover(),
            shell_json_path: resolve_shell_json_path(),
            shell_toml_path: resolve_shell_toml_path(),
        }
    }

    /// Overrides the target `shell.json` and `shell.toml` persistence paths (ideal for isolated
    /// configs and deterministic headless integration tests).
    #[must_use]
    pub fn with_config_paths(mut self, shell_json: PathBuf, shell_toml: PathBuf) -> Self {
        self.shell_json_path = shell_json;
        self.shell_toml_path = shell_toml;
        self
    }

    /// Overrides `OmarchyPaths` (e.g. `pins.toml` location) for deterministic tests.
    #[must_use]
    pub fn with_omarchy_paths(mut self, paths: OmarchyPaths) -> Self {
        self.omarchy_paths = paths;
        self
    }

    fn controller(&self) -> Option<Arc<ShellController>> {
        self.controller.upgrade()
    }
}

fn apply_extra_extension_patch(
    cfg: &mut ShellConfig,
    widget_id: &str,
    patch: &Map<String, Value>,
) -> Map<String, Value> {
    let root = cfg
        .extra
        .entry(EXTENSION_SETTINGS_EXTRA_KEY.to_owned())
        .or_insert_with(|| Value::Object(Map::new()));
    if !root.is_object() {
        *root = Value::Object(Map::new());
    }
    let Some(root_map) = root.as_object_mut() else {
        return Map::new();
    };
    let entry = root_map
        .entry(widget_id.to_owned())
        .or_insert_with(|| Value::Object(Map::new()));
    if !entry.is_object() {
        *entry = Value::Object(Map::new());
    }
    let Some(entry_map) = entry.as_object_mut() else {
        return Map::new();
    };
    for (k, v) in patch {
        if k == "id" {
            continue;
        }
        if v.is_null() {
            entry_map.shift_remove(k);
        } else {
            entry_map.insert(k.clone(), v.clone());
        }
    }
    entry_map.clone()
}

fn read_extra_extension_settings<'a>(
    cfg: &'a ShellConfig,
    widget_id: &str,
) -> Option<&'a Map<String, Value>> {
    cfg.extra
        .get(EXTENSION_SETTINGS_EXTRA_KEY)?
        .as_object()?
        .get(widget_id)?
        .as_object()
}

impl ShellSettingsHost for ShellControllerSettingsHost {
    fn resolve_font_families(&self, interface_font: Option<&str>) -> Option<(String, String)> {
        Some(crate::fonts::shell_fonts().families_with_custom_ui(interface_font))
    }

    fn shell_config(&self) -> ShellConfig {
        let snap = self.hub.snapshot();
        let mut cfg = snap.config;
        let mut effective_notif = cfg.effective_notifications();
        // Surface any runtime-muted apps (e.g. muted via Notification Center or toast card).
        for app in &snap.notifications.muted_apps {
            if !effective_notif
                .muted_apps
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(app))
            {
                effective_notif.muted_apps.push(app.clone());
            }
        }
        if !effective_notif.muted_apps.is_empty() || cfg.notifications.is_some() {
            cfg.notifications = Some(effective_notif);
        }
        cfg
    }

    fn update_shell_config(&self, next: ShellConfig) -> Result<(), String> {
        let effective_notif = next.effective_notifications();
        next.save_atomic(&self.shell_json_path)
            .map_err(|err| format!("failed to save {}: {err}", self.shell_json_path.display()))?;
        self.hub.reload_config();
        // Ensure live NotificationService picks up config/unmute edits even if disk config matched.
        self.hub.notifications().update_config(effective_notif);
        if let Some(ctrl) = self.controller() {
            let snap = self.hub.snapshot();
            ctrl.sync_after_settings_change(&snap);
        }
        Ok(())
    }

    fn update_widget_inline(
        &self,
        widget_id: &str,
        patch: &Map<String, Value>,
    ) -> Result<bool, String> {
        let mut next = self.hub.snapshot().config;
        let merged_map = if next.update_entry_inline(widget_id, patch) {
            next.bar
                .layout
                .find_entry(widget_id)
                .map_or_else(|| patch.clone(), |(_, e)| e.settings.clone())
        } else {
            apply_extra_extension_patch(&mut next, widget_id, patch)
        };

        next.save_atomic(&self.shell_json_path)
            .map_err(|err| format!("failed to save {}: {err}", self.shell_json_path.display()))?;
        self.hub.reload_config();

        if let Some(ext_mgr) = &self.extensions
            && let Ok(mut mgr) = ext_mgr.lock()
        {
            let _ = mgr.on_config_changed(widget_id, Value::Object(merged_map));
        }
        if let Some(ctrl) = self.controller() {
            let snap = self.hub.snapshot();
            ctrl.sync_after_settings_change(&snap);
        }
        Ok(true)
    }

    fn shell_style(&self) -> ShellStyleConfig {
        self.hub.snapshot().style
    }

    fn update_shell_style(&self, next: ShellStyleConfig) -> Result<(), String> {
        next.save_atomic(&self.shell_toml_path)
            .map_err(|err| format!("failed to save {}: {err}", self.shell_toml_path.display()))?;
        self.hub.reload_config();
        if let Some(ctrl) = self.controller() {
            let snap = self.hub.snapshot();
            ctrl.sync_after_settings_change(&snap);
        }
        Ok(())
    }

    fn list_extensions(&self) -> Vec<ExtensionSettingsDescriptor> {
        let cfg = self.hub.snapshot().config;
        if let Some(ext_mgr) = &self.extensions
            && let Ok(mgr) = ext_mgr.lock()
        {
            let summaries = mgr.list_extensions();
            if !summaries.is_empty() {
                return summaries
                    .iter()
                    .map(|summary| convert_luau_extension_summary(summary, &cfg))
                    .collect();
            }
        }
        let mut samples = startmenu_app::settings::bridge::default_sample_extensions();
        for ext in &mut samples {
            if let Some(extra_vals) = read_extra_extension_settings(&cfg, &ext.id) {
                for (k, v) in extra_vals {
                    ext.values.insert(k.clone(), v.clone());
                }
            }
            if let Some((_, entry)) = cfg.bar.layout.find_entry(&ext.id) {
                for (k, v) in &entry.settings {
                    ext.values.insert(k.clone(), v.clone());
                }
            }
            if cfg.is_plugin_disabled(&ext.id) {
                ext.enabled = false;
                ext.status = ExtensionHealth::Disabled;
            }
        }
        samples
    }

    fn set_extension_enabled(&self, ext_id: &str, enabled: bool) -> Result<(), String> {
        let mut cfg = self.hub.snapshot().config;
        cfg.set_plugin_disabled(ext_id, !enabled);
        cfg.save_atomic(&self.shell_json_path)
            .map_err(|err| format!("failed to persist disabledPlugins: {err}"))?;
        self.hub.reload_config();

        if let Some(ext_mgr) = &self.extensions
            && let Ok(mut mgr) = ext_mgr.lock()
            && mgr.extension_status(ext_id).is_some()
        {
            mgr.set_enabled(ext_id, enabled)
                .map_err(|err| err.to_string())?;
        }
        Ok(())
    }

    fn reload_extension(&self, ext_id: &str) -> Result<(), String> {
        if let Some(ext_mgr) = &self.extensions
            && let Ok(mut mgr) = ext_mgr.lock()
            && mgr.extension_status(ext_id).is_some()
        {
            mgr.reload_extension(ext_id)
                .map_err(|err| err.to_string())?;
        }
        Ok(())
    }

    fn reload_all(&self) -> Result<(), String> {
        self.hub.reload_config();
        self.hub.reload_theme();
        self.hub.refresh_hyprland();
        self.hub.refresh_geometry();
        if let Some(ext_mgr) = &self.extensions
            && let Ok(mut mgr) = ext_mgr.lock()
        {
            let errors = mgr.reload_all();
            if let Some(first) = errors.first() {
                tracing::warn!(error = %first, count = errors.len(), "some extensions failed reload");
            }
        }
        if let Some(ctrl) = self.controller() {
            ctrl.refresh_embedded_launcher();
            let snap = self.hub.snapshot();
            ctrl.sync_after_settings_change(&snap);
        }
        Ok(())
    }

    fn update_extension_setting(
        &self,
        ext_id: &str,
        key: &str,
        value: Value,
    ) -> Result<(), String> {
        let mut patch = Map::new();
        patch.insert(key.to_owned(), value);
        let _ = self.update_widget_inline(ext_id, &patch)?;
        Ok(())
    }

    fn diagnostics(&self) -> ShellDiagnostics {
        let snap = self.hub.snapshot();
        let rt = self
            .runtime_settings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let (bar_hidden, floating_bar) = self.controller().map_or((false, false), |ctrl| {
            (ctrl.is_bar_hidden(), ctrl.is_bar_floating())
        });

        let mut config_paths = vec![
            (
                "shell.json".to_owned(),
                self.shell_json_path.display().to_string(),
            ),
            (
                "shell.toml".to_owned(),
                self.shell_toml_path.display().to_string(),
            ),
            (
                "pins.toml".to_owned(),
                self.omarchy_paths.pins_file.display().to_string(),
            ),
        ];
        if let Some(settings_path) = LauncherSettings::default_path() {
            config_paths.push((
                "settings.toml".to_owned(),
                settings_path.display().to_string(),
            ));
        }
        config_paths.push((
            "extensions".to_owned(),
            runeshell_services::config::runeshell_config_dir()
                .join("extensions")
                .display()
                .to_string(),
        ));

        ShellDiagnostics {
            version_info: format!(
                "runeshell {} · Rune (wgpu 30) · Strata Kit · Luau VM",
                env!("CARGO_PKG_VERSION")
            ),
            config_paths,
            ipc_socket: self.socket_path_display.clone(),
            compat_startmenu_socket: rt.compat_startmenu_socket,
            notifications_dbus_owned: snap.notifications.dbus_owned,
            notifications_owner_name: snap.notifications.owner_name,
            notifications_dnd: snap.notifications.dnd,
            monitor_workspace_blocks: load_monitor_workspace_blocks(&monitor_workspaces_path()),
            bar_hidden,
            fullscreen_passthrough: rt.fullscreen_passthrough,
            display_cutouts_enabled: rt.display_cutouts_enabled,
            floating_bar,
            floating_margin_x: rt.floating_margin_x,
            floating_margin_y: rt.floating_margin_y,
            top_inset_auto: rt.top_inset_auto,
            top_inset_px: rt.top_inset_px,
            mirror_hyprland_rounding: rt.mirror_hyprland_rounding,
            mirror_hyprland_animations: rt.mirror_hyprland_animations,
            hyprland_rounding: snap.geometry.corner_radius,
            hyprland_animations_enabled: snap.geometry.animations_enabled,
        }
    }

    fn set_bar_hidden(&self, hidden: bool) -> Result<(), String> {
        if let Some(ctrl) = self.controller() {
            ctrl.set_bar_hidden(hidden, true);
        }
        Ok(())
    }

    fn set_floating_bar(&self, floating: bool, margin_x: f32, margin_y: f32) -> Result<(), String> {
        {
            let mut rt = self
                .runtime_settings
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            rt.floating_margin_x = margin_x.max(0.0);
            rt.floating_margin_y = margin_y.max(0.0);
        }
        if let Some(ctrl) = self.controller() {
            ctrl.set_bar_floating(floating);
        }
        Ok(())
    }

    fn set_fullscreen_passthrough(&self, enabled: bool) -> Result<(), String> {
        {
            let mut rt = self
                .runtime_settings
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            rt.fullscreen_passthrough = enabled;
        }
        if let Some(ctrl) = self.controller() {
            let snap = self.hub.snapshot();
            ctrl.sync_after_settings_change(&snap);
        }
        Ok(())
    }

    fn set_display_cutouts_enabled(&self, enabled: bool) -> Result<(), String> {
        {
            let mut rt = self
                .runtime_settings
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            rt.display_cutouts_enabled = enabled;
        }
        if let Some(ctrl) = self.controller() {
            let snap = self.hub.snapshot();
            ctrl.sync_after_settings_change(&snap);
        }
        Ok(())
    }

    fn send_test_notification(&self) -> Result<u32, String> {
        Ok(self.hub.notifications().send_test())
    }

    fn set_mirror_hyprland(&self, rounding: bool, animations: bool) -> Result<(), String> {
        let mut rt = self
            .runtime_settings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        rt.mirror_hyprland_rounding = rounding;
        rt.mirror_hyprland_animations = animations;
        Ok(())
    }

    fn set_launcher_top_inset(&self, auto: bool, px: f32) -> Result<(), String> {
        {
            let mut rt = self
                .runtime_settings
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            rt.top_inset_auto = auto;
            if px.is_finite() {
                rt.top_inset_px = px.max(0.0);
            }
        }
        if let Some(ctrl) = self.controller() {
            let snap = self.hub.snapshot();
            ctrl.sync_after_settings_change(&snap);
        }
        Ok(())
    }

    fn set_compat_startmenu_socket(&self, enabled: bool) -> Result<(), String> {
        self.runtime_settings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .compat_startmenu_socket = enabled;
        Ok(())
    }

    fn pinned_items(&self) -> Vec<PinnedItemSummary> {
        let Ok(store) = PinStore::load(&self.omarchy_paths.pins_file) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for entry in store.entries() {
            match entry {
                PinEntry::Item { id, label } => {
                    out.push(PinnedItemSummary {
                        id: id.clone(),
                        label: label.clone().unwrap_or_else(|| id.clone()),
                    });
                }
                PinEntry::Folder { name, items, .. } => {
                    for child in items {
                        let base_label = child.label.clone().unwrap_or_else(|| child.id.clone());
                        out.push(PinnedItemSummary {
                            id: child.id.clone(),
                            label: format!("{name} / {base_label}"),
                        });
                    }
                }
            }
        }
        out
    }

    fn unpin_launcher_item(&self, id: &str) -> Result<(), String> {
        if let Some(ctrl) = self.controller()
            && ctrl.unpin_embedded_launcher_item(id)
        {
            return Ok(());
        }
        let mut store = PinStore::load(&self.omarchy_paths.pins_file).unwrap_or_default();
        if store.unpin(id) {
            store
                .save(&self.omarchy_paths.pins_file)
                .map_err(|err| format!("failed to save pins.toml: {err}"))?;
        }
        Ok(())
    }

    fn reload_launcher_menu(&self) -> Result<(), String> {
        if let Some(ctrl) = self.controller() {
            ctrl.refresh_embedded_launcher();
        }
        Ok(())
    }

    fn reset_defaults(&self, page: Option<&str>) -> Result<(), String> {
        match page {
            Some("bar") => {
                let mut cfg = self.hub.snapshot().config;
                cfg.bar = runeshell_services::BarConfig::default();
                self.update_shell_config(cfg)?;
                self.set_bar_hidden(false)?;
                self.set_floating_bar(false, 10.0, 8.0)?;
            }
            Some("appearance") => {
                self.update_shell_style(ShellStyleConfig::default())?;
                self.hub.reload_theme();
            }
            Some("system") => {
                let mut cfg = self.hub.snapshot().config;
                cfg.idle = runeshell_services::IdleConfig::default();
                self.update_shell_config(cfg)?;
            }
            Some("notifications") => {
                let mut cfg = self.hub.snapshot().config;
                cfg.notifications = Some(runeshell_services::NotificationsConfig::default());
                self.update_shell_config(cfg)?;
            }
            _ => {
                self.update_shell_config(ShellConfig::default())?;
                self.update_shell_style(ShellStyleConfig::default())?;
                *self
                    .runtime_settings
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) =
                    RuntimeShellSettings::default();
                self.hub.reload_theme();
            }
        }
        Ok(())
    }
}

/// Converts a live `runeshell-luau` [`ExtensionSummary`] plus `shell.json` inline overrides into
/// a UI-ready [`ExtensionSettingsDescriptor`].
#[must_use]
pub fn convert_luau_extension_summary(
    summary: &ExtensionSummary,
    shell_config: &ShellConfig,
) -> ExtensionSettingsDescriptor {
    let mut values = summary.manifest.defaults.clone();
    if let Some(extra_vals) = read_extra_extension_settings(shell_config, &summary.id) {
        for (k, v) in extra_vals {
            values.insert(k.clone(), v.clone());
        }
    }
    if let Some((_, entry)) = shell_config.bar.layout.find_entry(&summary.id) {
        for (k, v) in &entry.settings {
            values.insert(k.clone(), v.clone());
        }
    }

    let (enabled, status, error_traceback) = match &summary.status {
        LuauExtensionStatus::Active => (
            !shell_config.is_plugin_disabled(&summary.id),
            ExtensionHealth::Active,
            None,
        ),
        LuauExtensionStatus::Disabled => (false, ExtensionHealth::Disabled, None),
        LuauExtensionStatus::Error { message, traceback } => (
            !shell_config.is_plugin_disabled(&summary.id),
            ExtensionHealth::Error(message.clone()),
            (!traceback.is_empty()).then(|| traceback.clone()),
        ),
    };

    ExtensionSettingsDescriptor {
        id: summary.id.clone(),
        name: summary.manifest.name.clone(),
        version: summary.manifest.version.clone(),
        description: summary.manifest.description.clone(),
        is_bar_widget: summary
            .manifest
            .has_kind(runeshell_luau::ExtensionKind::BarWidget),
        enabled,
        status,
        error_traceback,
        schema: summary
            .manifest
            .settings_schema
            .iter()
            .map(convert_luau_field_schema)
            .collect(),
        values,
    }
}

fn convert_luau_field_schema(field: &LuauFieldSchema) -> SettingFieldDescriptor {
    SettingFieldDescriptor {
        key: field.key.clone(),
        label: field.label.clone(),
        description: field.description.clone(),
        section: field.section.clone(),
        kind: convert_luau_field_kind(&field.kind),
    }
}

fn convert_luau_field_kind(kind: &LuauFieldKind) -> SettingFieldType {
    match kind {
        LuauFieldKind::Bool => SettingFieldType::Bool,
        LuauFieldKind::Int {
            min,
            max,
            step,
            unit,
        } => SettingFieldType::Int {
            min: *min,
            max: *max,
            step: *step,
            unit: unit.clone(),
        },
        LuauFieldKind::Float {
            min,
            max,
            step,
            unit,
        } => SettingFieldType::Float {
            min: *min,
            max: *max,
            step: *step,
            unit: unit.clone(),
        },
        LuauFieldKind::Enum { options } => SettingFieldType::Enum {
            options: options.iter().map(convert_luau_enum_option).collect(),
        },
        LuauFieldKind::String {
            placeholder,
            secret,
        } => SettingFieldType::String {
            placeholder: placeholder.clone(),
            secret: *secret,
        },
        LuauFieldKind::StringList => SettingFieldType::StringList,
        LuauFieldKind::ObjectList { item_fields } => SettingFieldType::ObjectList {
            item_fields: item_fields.iter().map(convert_luau_field_schema).collect(),
        },
    }
}

fn convert_luau_enum_option(opt: &LuauEnumOption) -> SettingEnumOption {
    SettingEnumOption {
        value: opt.value.clone(),
        label: opt.label.clone(),
        description: opt.description.clone(),
    }
}

fn monitor_workspaces_path() -> PathBuf {
    let base = env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|home| PathBuf::from(home).join(".local/state"))
        })
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    base.join("omarchy/monitors/workspaces")
}

/// Parses Omarchy's tab-delimited `<block>\t<connector>` monitor workspace assignment file.
#[must_use]
pub fn load_monitor_workspace_blocks(path: &Path) -> Vec<(String, String)> {
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    parse_monitor_workspace_blocks(&raw)
}

/// Parses tab-delimited `<block>\t<connector>` lines into `(block, connector)` pairs.
#[must_use]
pub fn parse_monitor_workspace_blocks(raw: &str) -> Vec<(String, String)> {
    raw.lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                return None;
            }
            let mut parts = trimmed.split('\t');
            let block = parts.next()?.trim();
            let connector = parts.next()?.trim();
            if block.is_empty() || connector.is_empty() {
                return None;
            }
            Some((block.to_owned(), connector.to_owned()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::{Arc, Mutex, Weak};

    use runeshell_services::{ServiceHub, ShellConfig, ThemeSource};
    use startmenu_app::settings::ShellSettingsHost;

    use super::{RuntimeShellSettings, ShellControllerSettingsHost};

    #[test]
    fn set_extension_enabled_toggles_owned_plugin_off_and_back_on_preserving_quickshell_dedup() {
        let dir = tempfile::tempdir().expect("tempdir");
        let shell_json = dir.path().join("shell.json");
        let shell_toml = dir.path().join("shell.toml");
        let theme_dir = dir.path().join("theme");
        fs::write(
            &shell_json,
            r#"{
  "bar": { "id": "local.runeshell-bar" },
  "disabledPlugins": ["omarchy.notifications", "felixzsh.key-visualizer", "io.github.ilkaydnc.omargb"],
  "runeshellOwnedPlugins": ["felixzsh.key-visualizer", "io.github.ilkaydnc.omargb"]
}
"#,
        )
        .expect("write initial shell.json");

        let hub = ServiceHub::with_explicit_paths(
            ThemeSource::Bundled {
                id: "tokyo-night".to_owned(),
            },
            false,
            shell_json.clone(),
            shell_toml.clone(),
            theme_dir,
        );
        let host = ShellControllerSettingsHost::new(
            Weak::new(),
            hub.clone(),
            None,
            Arc::new(Mutex::new(RuntimeShellSettings::default())),
            "test.sock".to_owned(),
        )
        .with_config_paths(shell_json.clone(), shell_toml);

        // Disable owned plugin -> removed from runeshellOwnedPlugins, kept in disabledPlugins.
        host.set_extension_enabled("felixzsh.key-visualizer", false)
            .expect("disable owned plugin");
        let disabled_cfg = ShellConfig::load_from_path(&shell_json).expect("reload disabled");
        assert!(disabled_cfg.is_plugin_disabled("felixzsh.key-visualizer"));
        assert!(
            !disabled_cfg
                .runeshell_owned_plugins
                .iter()
                .any(|id| id == "felixzsh.key-visualizer")
        );
        assert!(
            disabled_cfg
                .disabled_plugins
                .iter()
                .any(|id| id == "felixzsh.key-visualizer")
        );
        assert!(
            !disabled_cfg.is_plugin_disabled("io.github.ilkaydnc.omargb"),
            "sibling owned plugin must remain enabled"
        );

        // Re-enable owned plugin under local.runeshell-bar -> re-owned in runeshellOwnedPlugins
        // while staying in disabledPlugins so Quickshell does not mount a duplicate overlay.
        host.set_extension_enabled("felixzsh.key-visualizer", true)
            .expect("re-enable owned plugin");
        let reenabled_cfg = ShellConfig::load_from_path(&shell_json).expect("reload re-enabled");
        assert!(!reenabled_cfg.is_plugin_disabled("felixzsh.key-visualizer"));
        assert!(
            reenabled_cfg
                .runeshell_owned_plugins
                .iter()
                .any(|id| id == "felixzsh.key-visualizer")
        );
        assert!(
            reenabled_cfg
                .disabled_plugins
                .iter()
                .any(|id| id == "felixzsh.key-visualizer")
        );
        assert!(reenabled_cfg.is_plugin_disabled("omarchy.notifications"));

        hub.stop();
    }

    #[test]
    fn notifications_settings_persist_test_and_reset_via_settings_host() {
        let dir = tempfile::tempdir().expect("tempdir");
        let shell_json = dir.path().join("shell.json");
        let shell_toml = dir.path().join("shell.toml");
        let theme_dir = dir.path().join("theme");

        let hub = ServiceHub::with_explicit_paths(
            ThemeSource::Bundled {
                id: "tokyo-night".to_owned(),
            },
            false,
            shell_json.clone(),
            shell_toml.clone(),
            theme_dir,
        );
        let host = ShellControllerSettingsHost::new(
            Weak::new(),
            hub.clone(),
            None,
            Arc::new(Mutex::new(RuntimeShellSettings::default())),
            "test.sock".to_owned(),
        )
        .with_config_paths(shell_json, shell_toml);

        let diag = host.diagnostics();
        assert!(!diag.notifications_dbus_owned);
        assert!(!diag.notifications_dnd);

        let sent_id = host
            .send_test_notification()
            .expect("send test notification via settings host");
        assert_eq!(sent_id, 1);
        assert_eq!(hub.snapshot().notifications.active_toasts.len(), 1);

        let mut cfg = host.shell_config();
        let mut notif = cfg.effective_notifications();
        notif.width = 400;
        notif.max_visible = 6;
        notif.group_by_app = false;
        notif.muted_apps = vec!["Slack".to_owned()];
        cfg.notifications = Some(notif);
        host.update_shell_config(cfg)
            .expect("persist notification settings");
        assert_eq!(hub.snapshot().notifications.config.width, 400);
        assert_eq!(hub.snapshot().notifications.config.max_visible, 6);
        assert!(!hub.snapshot().notifications.config.group_by_app);
        assert_eq!(
            hub.snapshot().notifications.muted_apps,
            vec!["Slack".to_owned()]
        );

        host.reset_defaults(Some("notifications"))
            .expect("reset notifications defaults");
        assert_eq!(
            hub.snapshot().notifications.config,
            runeshell_services::NotificationsConfig::default()
        );

        hub.stop();
    }
}
