use std::collections::HashSet;
use std::fmt;
use std::path::{Component, Path};

use serde::{Deserialize, Serialize};

use crate::error::LuauError;

/// Origin of a discovered extension manifest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ManifestSource {
    /// Shipped with `runeshell` in its bundled extensions directory.
    Bundled,
    /// Installed or overridden by the user in `~/.config/runeshell/extensions/`.
    User,
}

/// Surface roles an extension can participate in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ExtensionKind {
    /// Renders an item inside one of the 5 bar zones or tray drawer.
    #[serde(alias = "bar_widget", alias = "BarWidget")]
    BarWidget,
    /// Renders an anchored `PopupCard` or `KeyboardPanel`.
    #[serde(alias = "Panel")]
    Panel,
    /// Renders a fullscreen HUD overlay.
    #[serde(alias = "Overlay")]
    Overlay,
    /// Renders a standalone, bar-independent command/picker modal surface.
    #[serde(
        alias = "Modal",
        alias = "picker",
        alias = "command_surface",
        alias = "command-surface"
    )]
    Modal,
}

/// Host capabilities declared in `manifest.toml` and enforced at runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Capability {
    #[serde(rename = "hyprland", alias = "Hyprland")]
    Hyprland,
    #[serde(rename = "tray", alias = "Tray")]
    Tray,
    #[serde(rename = "mpris", alias = "Mpris")]
    Mpris,
    #[serde(rename = "network", alias = "Network")]
    Network,
    #[serde(rename = "upower", alias = "UPower", alias = "u_power")]
    UPower,
    #[serde(
        rename = "power_profiles",
        alias = "power-profiles",
        alias = "power.profiles",
        alias = "PowerProfiles"
    )]
    PowerProfiles,
    #[serde(rename = "pipewire", alias = "PipeWire", alias = "pipe_wire")]
    PipeWire,
    #[serde(rename = "hokum", alias = "Hokum")]
    Hokum,
    #[serde(rename = "notifications", alias = "Notifications")]
    Notifications,
    #[serde(rename = "idle", alias = "Idle")]
    Idle,
    #[serde(rename = "fcitx5", alias = "Fcitx5")]
    Fcitx5,
    #[serde(rename = "launcher", alias = "Launcher")]
    Launcher,
    #[serde(rename = "http", alias = "Http")]
    Http,
    #[serde(rename = "process", alias = "Process")]
    Process,
    #[serde(rename = "fs", alias = "Fs")]
    Fs,
    #[serde(
        rename = "socket.tcp",
        alias = "socket_tcp",
        alias = "socket-tcp",
        alias = "SocketTcp"
    )]
    SocketTcp,
    #[serde(
        rename = "socket.unix",
        alias = "socket_unix",
        alias = "socket-unix",
        alias = "SocketUnix"
    )]
    SocketUnix,
    #[serde(rename = "clipboard", alias = "Clipboard")]
    Clipboard,
    #[serde(rename = "bluetooth", alias = "Bluetooth")]
    Bluetooth,
    #[serde(rename = "polkit", alias = "Polkit")]
    Polkit,
    #[serde(rename = "background", alias = "Background")]
    Background,
    #[serde(rename = "lock", alias = "Lock")]
    Lock,
    #[serde(rename = "tz", alias = "Tz")]
    Tz,
    #[serde(rename = "ipc", alias = "Ipc")]
    Ipc,
    #[serde(rename = "timer", alias = "Timer")]
    Timer,
    #[serde(rename = "ui", alias = "Ui")]
    Ui,
    #[serde(rename = "theme", alias = "Theme")]
    Theme,
}

impl Capability {
    /// Canonical string name for diagnostics and error messages.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hyprland => "hyprland",
            Self::Tray => "tray",
            Self::Mpris => "mpris",
            Self::Network => "network",
            Self::UPower => "upower",
            Self::PowerProfiles => "power_profiles",
            Self::PipeWire => "pipewire",
            Self::Hokum => "hokum",
            Self::Notifications => "notifications",
            Self::Idle => "idle",
            Self::Fcitx5 => "fcitx5",
            Self::Launcher => "launcher",
            Self::Http => "http",
            Self::Process => "process",
            Self::Fs => "fs",
            Self::SocketTcp => "socket.tcp",
            Self::SocketUnix => "socket.unix",
            Self::Clipboard => "clipboard",
            Self::Bluetooth => "bluetooth",
            Self::Polkit => "polkit",
            Self::Background => "background",
            Self::Lock => "lock",
            Self::Tz => "tz",
            Self::Ipc => "ipc",
            Self::Timer => "timer",
            Self::Ui => "ui",
            Self::Theme => "theme",
        }
    }
}

impl fmt::Display for Capability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Option entry for [`SettingFieldKind::Enum`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnumOption {
    /// Wire/config value stored in `shell.json` or extension settings.
    pub value: String,
    /// Human-readable label rendered in the Settings UI.
    pub label: String,
    /// Optional explanatory subtitle.
    #[serde(default)]
    pub description: Option<String>,
}

/// Typed field definition for a declarative extension setting (`WI-08` Unified Settings).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SettingFieldKind {
    /// Boolean toggle switch.
    Bool,
    /// Integer slider or numeric field.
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
    /// Floating-point slider or numeric field.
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
    /// Choice menu or segmented picker.
    Enum { options: Vec<EnumOption> },
    /// Single-line text or secret input.
    String {
        #[serde(default)]
        placeholder: Option<String>,
        #[serde(default)]
        secret: bool,
    },
    /// Editable ordered list of strings.
    StringList,
    /// Editable list of structured objects whose columns/fields are defined recursively.
    ObjectList {
        item_fields: Vec<SettingFieldSchema>,
    },
}

/// Declarative schema for one configurable setting exposed by an extension in `manifest.toml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SettingFieldSchema {
    /// Config key inside the extension's inline settings object.
    pub key: String,
    /// Human-readable field title in Settings → Widgets & Extensions.
    pub label: String,
    /// Optional helper text shown below the control.
    #[serde(default)]
    pub description: Option<String>,
    /// Optional section header grouping related controls.
    #[serde(default)]
    pub section: Option<String>,
    /// Typed control specification.
    #[serde(flatten)]
    pub kind: SettingFieldKind,
}

/// Placement strategy for a standalone [`ExtensionKind::Modal`] surface.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ModalPlacement {
    #[default]
    Center,
    #[serde(alias = "bottom_dock")]
    BottomDock,
    #[serde(alias = "top_dock")]
    TopDock,
    Fullscreen,
}

/// Keyboard grab policy for a standalone [`ExtensionKind::Modal`] surface.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ModalKeyPolicy {
    #[default]
    Exclusive,
    #[serde(alias = "on_demand")]
    OnDemand,
    None,
}

/// Outer chrome styling applied by the host around a [`ExtensionKind::Modal`] surface.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ModalChrome {
    #[default]
    Frameless,
    Card,
}

/// Optional `[modal]` table in `manifest.toml` configuring [`ExtensionKind::Modal`] surfaces.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModalSpec {
    pub placement: ModalPlacement,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<f32>,
    pub max_width_fraction: f32,
    pub max_height_fraction: f32,
    pub keys: ModalKeyPolicy,
    pub backdrop_dim: bool,
    pub dismiss_on_outside_click: bool,
    pub dismiss_on_escape: bool,
    pub chrome: ModalChrome,
    pub preload_on_start: bool,
    /// IPC/CLI command aliases resolving to this modal extension (must be non-empty and unique).
    pub commands: Vec<String>,
}

impl Default for ModalSpec {
    fn default() -> Self {
        Self {
            placement: ModalPlacement::Center,
            width: None,
            height: None,
            max_width_fraction: 0.92,
            max_height_fraction: 0.85,
            keys: ModalKeyPolicy::Exclusive,
            backdrop_dim: true,
            dismiss_on_outside_click: true,
            dismiss_on_escape: true,
            chrome: ModalChrome::Frameless,
            preload_on_start: false,
            commands: Vec::new(),
        }
    }
}

fn default_entry() -> String {
    "init.luau".to_owned()
}

/// Parsed `manifest.toml` describing a `.luau` extension.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExtensionManifest {
    /// Globally unique extension identifier (e.g. `"omarchy.clock"`, `"io.github.ilkaydnc.omargb"`).
    pub id: String,
    /// Display name shown in Settings and diagnostics.
    pub name: String,
    /// Semantic or calendar version string.
    pub version: String,
    /// Short summary of what the extension provides.
    #[serde(default)]
    pub description: String,
    /// Entry-point `.luau` script relative to the extension directory.
    #[serde(default = "default_entry")]
    pub entry: String,
    /// Surface kinds implemented by this extension.
    #[serde(default)]
    pub kinds: Vec<ExtensionKind>,
    /// Host capabilities requested by this extension.
    #[serde(default)]
    pub capabilities: Vec<Capability>,
    /// Default inline configuration values merged under user overrides.
    #[serde(default)]
    pub defaults: serde_json::Map<String, serde_json::Value>,
    /// Declarative schema used by the Unified Settings UI (`WI-08`) to render native controls.
    #[serde(default)]
    pub settings_schema: Vec<SettingFieldSchema>,
    /// Optional modal surface configuration for [`ExtensionKind::Modal`] extensions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modal: Option<ModalSpec>,
}

impl ExtensionManifest {
    /// Parses and validates an `ExtensionManifest` from TOML source text.
    pub fn from_toml_str(source: &str, path: &Path) -> Result<Self, LuauError> {
        let manifest: Self = toml::from_str(source).map_err(|err| LuauError::ManifestParse {
            path: path.to_path_buf(),
            message: err.to_string(),
        })?;
        manifest.validate()?;
        Ok(manifest)
    }

    /// Reads, parses, and validates a `manifest.toml` file from disk.
    pub fn from_file(path: &Path) -> Result<Self, LuauError> {
        let raw = std::fs::read_to_string(path).map_err(|source| LuauError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        Self::from_toml_str(&raw, path)
    }

    /// Returns `true` if this manifest declares `capability`.
    #[must_use]
    pub fn has_capability(&self, capability: Capability) -> bool {
        self.capabilities.contains(&capability)
    }

    /// Returns `true` if this manifest participates in `kind`.
    #[must_use]
    pub fn has_kind(&self, kind: ExtensionKind) -> bool {
        self.kinds.contains(&kind)
    }

    /// Returns the effective [`ModalSpec`] when this manifest declares [`ExtensionKind::Modal`],
    /// falling back to [`ModalSpec::default()`] when `[modal]` is omitted.
    #[must_use]
    pub fn effective_modal_spec(&self) -> Option<ModalSpec> {
        if self.has_kind(ExtensionKind::Modal) {
            Some(self.modal.clone().unwrap_or_default())
        } else {
            None
        }
    }

    /// Validates structural invariants of the manifest.
    pub fn validate(&self) -> Result<(), LuauError> {
        let id = self.id.trim();
        if id.is_empty() {
            return Err(LuauError::ManifestValidation {
                extension_id: self.id.clone(),
                message: "manifest 'id' must not be empty".to_owned(),
            });
        }
        if !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        {
            return Err(LuauError::ManifestValidation {
                extension_id: self.id.clone(),
                message: "manifest 'id' may only contain ASCII letters, digits, '.', '-', and '_'"
                    .to_owned(),
            });
        }

        if self.name.trim().is_empty() {
            return Err(LuauError::ManifestValidation {
                extension_id: self.id.clone(),
                message: "manifest 'name' must not be empty".to_owned(),
            });
        }

        if self.version.trim().is_empty() {
            return Err(LuauError::ManifestValidation {
                extension_id: self.id.clone(),
                message: "manifest 'version' must not be empty".to_owned(),
            });
        }

        validate_entry_path(&self.id, &self.entry)?;
        validate_schema_fields(&self.id, &self.settings_schema)?;
        if let Some(modal) = &self.modal {
            validate_modal_spec(&self.id, modal)?;
        }

        Ok(())
    }
}

fn validate_entry_path(extension_id: &str, entry: &str) -> Result<(), LuauError> {
    if entry.trim().is_empty() {
        return Err(LuauError::ManifestValidation {
            extension_id: extension_id.to_owned(),
            message: "manifest 'entry' must not be empty".to_owned(),
        });
    }
    let path = Path::new(entry);
    if path.is_absolute() {
        return Err(LuauError::ManifestValidation {
            extension_id: extension_id.to_owned(),
            message: format!("manifest 'entry' must be a relative path, got '{entry}'"),
        });
    }
    for component in path.components() {
        if matches!(
            component,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        ) {
            return Err(LuauError::ManifestValidation {
                extension_id: extension_id.to_owned(),
                message: format!("manifest 'entry' must not escape extension dir: '{entry}'"),
            });
        }
    }
    Ok(())
}

fn validate_schema_fields(
    extension_id: &str,
    fields: &[SettingFieldSchema],
) -> Result<(), LuauError> {
    let mut seen_keys = HashSet::new();
    for field in fields {
        if field.key.trim().is_empty() {
            return Err(LuauError::ManifestValidation {
                extension_id: extension_id.to_owned(),
                message: "settings_schema field 'key' must not be empty".to_owned(),
            });
        }
        if !seen_keys.insert(field.key.as_str()) {
            return Err(LuauError::ManifestValidation {
                extension_id: extension_id.to_owned(),
                message: format!("duplicate settings_schema key '{}'", field.key),
            });
        }
        if field.label.trim().is_empty() {
            return Err(LuauError::ManifestValidation {
                extension_id: extension_id.to_owned(),
                message: format!(
                    "settings_schema field '{}' must have a non-empty 'label'",
                    field.key
                ),
            });
        }

        match &field.kind {
            SettingFieldKind::Int { min, max, step, .. } => {
                if let (Some(min_val), Some(max_val)) = (min, max)
                    && min_val > max_val
                {
                    return Err(LuauError::ManifestValidation {
                        extension_id: extension_id.to_owned(),
                        message: format!(
                            "settings_schema field '{}' has min ({min_val}) > max ({max_val})",
                            field.key
                        ),
                    });
                }
                if let Some(step_val) = step
                    && *step_val <= 0
                {
                    return Err(LuauError::ManifestValidation {
                        extension_id: extension_id.to_owned(),
                        message: format!(
                            "settings_schema field '{}' has non-positive step ({step_val})",
                            field.key
                        ),
                    });
                }
            }
            SettingFieldKind::Float { min, max, step, .. } => {
                for (name, val) in [("min", min), ("max", max), ("step", step)] {
                    if let Some(v) = val
                        && !v.is_finite()
                    {
                        return Err(LuauError::ManifestValidation {
                            extension_id: extension_id.to_owned(),
                            message: format!(
                                "settings_schema field '{}' has non-finite {name} ({v})",
                                field.key
                            ),
                        });
                    }
                }
                if let (Some(min_val), Some(max_val)) = (min, max)
                    && min_val > max_val
                {
                    return Err(LuauError::ManifestValidation {
                        extension_id: extension_id.to_owned(),
                        message: format!(
                            "settings_schema field '{}' has min ({min_val}) > max ({max_val})",
                            field.key
                        ),
                    });
                }
                if let Some(step_val) = step
                    && *step_val <= 0.0
                {
                    return Err(LuauError::ManifestValidation {
                        extension_id: extension_id.to_owned(),
                        message: format!(
                            "settings_schema field '{}' has non-positive step ({step_val})",
                            field.key
                        ),
                    });
                }
            }
            SettingFieldKind::Enum { options } if options.is_empty() => {
                return Err(LuauError::ManifestValidation {
                    extension_id: extension_id.to_owned(),
                    message: format!(
                        "settings_schema enum field '{}' must define at least one option",
                        field.key
                    ),
                });
            }
            SettingFieldKind::ObjectList { item_fields } => {
                if item_fields.is_empty() {
                    return Err(LuauError::ManifestValidation {
                        extension_id: extension_id.to_owned(),
                        message: format!(
                            "settings_schema object_list field '{}' must define at least one item_field",
                            field.key
                        ),
                    });
                }
                validate_schema_fields(extension_id, item_fields)?;
            }
            _ => {}
        }
    }
    Ok(())
}

fn validate_modal_spec(extension_id: &str, spec: &ModalSpec) -> Result<(), LuauError> {
    if let Some(width) = spec.width
        && (!width.is_finite() || width <= 0.0)
    {
        return Err(LuauError::ManifestValidation {
            extension_id: extension_id.to_owned(),
            message: format!("modal 'width' must be finite and > 0.0, got {width}"),
        });
    }
    if let Some(height) = spec.height
        && (!height.is_finite() || height <= 0.0)
    {
        return Err(LuauError::ManifestValidation {
            extension_id: extension_id.to_owned(),
            message: format!("modal 'height' must be finite and > 0.0, got {height}"),
        });
    }
    if !spec.max_width_fraction.is_finite()
        || spec.max_width_fraction <= 0.0
        || spec.max_width_fraction > 1.0
    {
        return Err(LuauError::ManifestValidation {
            extension_id: extension_id.to_owned(),
            message: format!(
                "modal 'max_width_fraction' must be finite and in (0.0, 1.0], got {}",
                spec.max_width_fraction
            ),
        });
    }
    if !spec.max_height_fraction.is_finite()
        || spec.max_height_fraction <= 0.0
        || spec.max_height_fraction > 1.0
    {
        return Err(LuauError::ManifestValidation {
            extension_id: extension_id.to_owned(),
            message: format!(
                "modal 'max_height_fraction' must be finite and in (0.0, 1.0], got {}",
                spec.max_height_fraction
            ),
        });
    }
    let mut seen_commands = HashSet::new();
    for cmd in &spec.commands {
        let trimmed = cmd.trim();
        if trimmed.is_empty() || trimmed != cmd || trimmed.chars().any(char::is_whitespace) {
            return Err(LuauError::ManifestValidation {
                extension_id: extension_id.to_owned(),
                message: format!(
                    "modal command alias '{cmd}' must be non-empty without whitespace"
                ),
            });
        }
        if !seen_commands.insert(trimmed) {
            return Err(LuauError::ManifestValidation {
                extension_id: extension_id.to_owned(),
                message: format!("duplicate modal command alias '{cmd}'"),
            });
        }
    }
    Ok(())
}
