use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::{Arc, Mutex};

use mlua::{Function, Lua, LuaSerdeExt, MultiValue, SerializeOptions, Table, Value};
use serde::Serialize;

use crate::error::HostError;
use crate::host_bridge::{
    HostBridge, HttpRequest, OverlayInputMode, ProcessRunRequest, ProcessSpawnRequest,
    ServiceDomain, TimerSpec, UiCommand,
};
use crate::manifest::Capability;
use crate::runtime::InterruptBudget;

pub(crate) const TOPIC_HANDLERS_KEY: &str = "__runeshell_topic_handlers";
pub(crate) const IPC_HANDLERS_KEY: &str = "__runeshell_ipc_handlers";

/// Per-extension subscription and IPC registration metadata populated from Luau calls.
#[derive(Debug, Default)]
pub struct ExtensionBindings {
    pub subscribed_topics: BTreeSet<String>,
    pub ipc_targets: BTreeSet<String>,
}

/// Immutable per-extension context captured by `shell.*` closures.
#[derive(Clone)]
struct ApiContext {
    ext_id: Arc<str>,
    capabilities: Arc<HashSet<Capability>>,
    defaults: Arc<serde_json::Map<String, serde_json::Value>>,
    host: Arc<dyn HostBridge>,
    bindings: Arc<Mutex<ExtensionBindings>>,
    interrupt_budget: Arc<InterruptBudget>,
}

impl ApiContext {
    fn with_host_io<T>(&self, f: impl FnOnce() -> T) -> T {
        let _pause = self.interrupt_budget.pause();
        f()
    }
    fn require_cap(&self, cap: Capability, api: &str) -> mlua::Result<()> {
        if self.capabilities.contains(&cap) {
            Ok(())
        } else {
            Err(mlua::Error::RuntimeError(format!(
                "capability denied: extension '{}' is missing required capability '{}' for {}",
                self.ext_id,
                cap.as_str(),
                api
            )))
        }
    }

    fn subscribe(&self, lua: &Lua, topic: String, handler: Option<Function>) -> mlua::Result<()> {
        if let Ok(mut guard) = self.bindings.lock() {
            guard.subscribed_topics.insert(topic.clone());
        }
        if let Some(cb) = handler {
            let handlers: Table = lua.named_registry_value(TOPIC_HANDLERS_KEY)?;
            let list: Table = match handlers.get::<Value>(topic.as_str())? {
                Value::Table(t) => t,
                _ => {
                    let t = lua.create_table()?;
                    handlers.set(topic.as_str(), t.clone())?;
                    t
                }
            };
            let next_idx = list.raw_len() + 1;
            list.raw_set(next_idx, cb)?;
        }
        Ok(())
    }
}

fn host_err(err: HostError) -> mlua::Error {
    mlua::Error::RuntimeError(err.to_string())
}

/// Serializes a Rust value into a Luau [`Value`], mapping `Option::None` and unit/`null`
/// to Luau `nil` rather than the truthy `Value::NULL` userdata sentinel.
pub(crate) fn to_lua_value<T: Serialize + ?Sized>(lua: &Lua, value: &T) -> mlua::Result<Value> {
    let opts = SerializeOptions::new()
        .serialize_none_to_null(false)
        .serialize_unit_to_null(false);
    lua.to_value_with(value, opts)
}

/// Merges manifest `defaults` under runtime configuration `overrides`.
pub(crate) fn merge_config(
    defaults: &serde_json::Map<String, serde_json::Value>,
    overrides: serde_json::Value,
) -> serde_json::Value {
    let mut merged = defaults.clone();
    if let serde_json::Value::Object(map) = overrides {
        for (k, v) in map {
            merged.insert(k, v);
        }
    }
    serde_json::Value::Object(merged)
}

/// Returns the [`Capability`] required to subscribe to or receive events on `topic`, if any.
pub(crate) fn required_capability_for_topic(topic: &str) -> Option<Capability> {
    let matches_ns = |ns: &str| {
        topic == ns
            || topic
                .strip_prefix(ns)
                .is_some_and(|rest| rest.starts_with('.'))
    };
    if matches_ns("hyprland") {
        Some(Capability::Hyprland)
    } else if matches_ns("launcher") {
        Some(Capability::Launcher)
    } else if matches_ns("hokum") {
        Some(Capability::Hokum)
    } else if matches_ns("notifications") {
        Some(Capability::Notifications)
    } else if matches_ns("tray") {
        Some(Capability::Tray)
    } else if matches_ns("mpris") {
        Some(Capability::Mpris)
    } else if matches_ns("network") {
        Some(Capability::Network)
    } else if matches_ns("upower") {
        Some(Capability::UPower)
    } else if matches_ns("power_profiles")
        || matches_ns("power-profiles")
        || matches_ns("power.profiles")
    {
        Some(Capability::PowerProfiles)
    } else if matches_ns("pipewire") {
        Some(Capability::PipeWire)
    } else if matches_ns("idle") {
        Some(Capability::Idle)
    } else if matches_ns("fcitx5") {
        Some(Capability::Fcitx5)
    } else if matches_ns("bluetooth") {
        Some(Capability::Bluetooth)
    } else if matches_ns("clipboard") {
        Some(Capability::Clipboard)
    } else if matches_ns("polkit") {
        Some(Capability::Polkit)
    } else if matches_ns("background") {
        Some(Capability::Background)
    } else if matches_ns("lock") {
        Some(Capability::Lock)
    } else if matches_ns("osd") {
        Some(Capability::Ui)
    } else if matches_ns("fs") {
        Some(Capability::Fs)
    } else {
        None
    }
}

/// Checks whether an extension with capability predicate `has_cap` is permitted to subscribe to or
/// receive events for `topic`.
///
/// Preserves compatibility for `background.*` topics (e.g. `omarchy.background-picker`, which
/// declares `theme`) by accepting either `Capability::Background` or `Capability::Theme`.
pub(crate) fn check_topic_capability(
    topic: &str,
    has_cap: impl Fn(Capability) -> bool,
) -> Result<(), Capability> {
    let Some(primary) = required_capability_for_topic(topic) else {
        return Ok(());
    };
    if has_cap(primary) {
        return Ok(());
    }
    if primary == Capability::Background && has_cap(Capability::Theme) {
        return Ok(());
    }
    Err(primary)
}

fn to_lua_json(lua: &Lua, value: &serde_json::Value) -> mlua::Result<Value> {
    to_lua_value(lua, value)
}

fn from_lua_json(lua: &Lua, value: Value) -> mlua::Result<serde_json::Value> {
    if matches!(value, Value::Nil) {
        return Ok(serde_json::Value::Null);
    }
    lua.from_value(value)
}

fn lua_value_to_bytes(val: Value, api: &str) -> mlua::Result<Vec<u8>> {
    match val {
        Value::Buffer(buf) => Ok(buf.to_vec()),
        Value::String(s) => Ok(s.as_bytes().to_vec()),
        other => Err(mlua::Error::RuntimeError(format!(
            "{api} expects a Luau buffer or string, got {}",
            other.type_name()
        ))),
    }
}

/// Builds and returns the `shell` Luau API table for a single extension VM.
pub fn register_shell_module(
    lua: &Lua,
    ext_id: &str,
    capabilities: &[Capability],
    defaults: &serde_json::Map<String, serde_json::Value>,
    host: Arc<dyn HostBridge>,
    bindings: Arc<Mutex<ExtensionBindings>>,
) -> mlua::Result<Table> {
    register_shell_module_with_budget(
        lua,
        ext_id,
        capabilities,
        defaults,
        host,
        bindings,
        InterruptBudget::new(),
    )
}

pub(crate) fn register_shell_module_with_budget(
    lua: &Lua,
    ext_id: &str,
    capabilities: &[Capability],
    defaults: &serde_json::Map<String, serde_json::Value>,
    host: Arc<dyn HostBridge>,
    bindings: Arc<Mutex<ExtensionBindings>>,
    interrupt_budget: Arc<InterruptBudget>,
) -> mlua::Result<Table> {
    lua.set_named_registry_value(TOPIC_HANDLERS_KEY, lua.create_table()?)?;
    lua.set_named_registry_value(IPC_HANDLERS_KEY, lua.create_table()?)?;

    let ctx = ApiContext {
        ext_id: Arc::from(ext_id),
        capabilities: Arc::new(capabilities.iter().copied().collect()),
        defaults: Arc::new(defaults.clone()),
        host,
        bindings,
        interrupt_budget,
    };

    let shell = lua.create_table()?;

    // shell.on(topic, callback?)
    {
        let c = ctx.clone();
        shell.set(
            "on",
            lua.create_function(move |lua, (topic, cb): (String, Option<Function>)| {
                if let Err(cap) =
                    check_topic_capability(&topic, |cap| c.capabilities.contains(&cap))
                {
                    c.require_cap(cap, &format!("shell.on({topic})"))?;
                }
                c.subscribe(lua, topic, cb)
            })?,
        )?;
    }

    shell.set("log", build_log_table(lua, &ctx)?)?;
    shell.set("config", build_config_table(lua, &ctx)?)?;
    shell.set("theme", build_theme_table(lua, &ctx)?)?;
    shell.set("ui", build_ui_table(lua, &ctx)?)?;
    shell.set("clipboard", build_clipboard_table(lua, &ctx)?)?;
    shell.set("ipc", build_ipc_table(lua, &ctx)?)?;
    shell.set("timer", build_timer_table(lua, &ctx)?)?;
    shell.set("fs", build_fs_table(lua, &ctx)?)?;
    shell.set("process", build_process_table(lua, &ctx)?)?;
    shell.set("http", build_http_table(lua, &ctx)?)?;
    shell.set("socket", build_socket_table(lua, &ctx)?)?;
    shell.set("tz", build_tz_table(lua, &ctx)?)?;

    // Desktop/system service domains
    shell.set("hyprland", build_hyprland_table(lua, &ctx)?)?;
    shell.set("launcher", build_launcher_table(lua, &ctx)?)?;
    shell.set("hokum", build_hokum_table(lua, &ctx)?)?;
    shell.set("notifications", build_notifications_table(lua, &ctx)?)?;
    shell.set("tray", build_tray_table(lua, &ctx)?)?;
    shell.set("mpris", build_mpris_table(lua, &ctx)?)?;
    shell.set("network", build_network_table(lua, &ctx)?)?;
    shell.set("upower", build_upower_table(lua, &ctx)?)?;
    shell.set("power_profiles", build_power_profiles_table(lua, &ctx)?)?;
    shell.set("pipewire", build_pipewire_table(lua, &ctx)?)?;
    shell.set("idle", build_idle_table(lua, &ctx)?)?;
    shell.set("fcitx5", build_fcitx5_table(lua, &ctx)?)?;
    shell.set("bluetooth", build_bluetooth_table(lua, &ctx)?)?;
    shell.set("polkit", build_polkit_table(lua, &ctx)?)?;
    shell.set("background", build_background_table(lua, &ctx)?)?;
    shell.set("lock", build_lock_table(lua, &ctx)?)?;

    Ok(shell)
}

fn build_log_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    for level in ["debug", "info", "warn", "error"] {
        let ext_id = ctx.ext_id.clone();
        let lvl = level;
        t.set(
            level,
            lua.create_function(move |_, msg: String| {
                match lvl {
                    "debug" => tracing::debug!(extension = %ext_id, "{msg}"),
                    "info" => tracing::info!(extension = %ext_id, "{msg}"),
                    "warn" => tracing::warn!(extension = %ext_id, "{msg}"),
                    _ => tracing::error!(extension = %ext_id, "{msg}"),
                }
                Ok(())
            })?,
        )?;
    }
    Ok(t)
}

fn build_config_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    {
        let c = ctx.clone();
        t.set(
            "get",
            lua.create_function(move |lua, ()| {
                let val = c
                    .with_host_io(|| c.host.config_get(&c.ext_id))
                    .map_err(host_err)?;
                let merged = merge_config(&c.defaults, val);
                to_lua_json(lua, &merged)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "update_self",
            lua.create_function(move |lua, patch: Value| {
                let json_patch = from_lua_json(lua, patch)?;
                let updated = c
                    .with_host_io(|| c.host.config_update_self(&c.ext_id, json_patch))
                    .map_err(host_err)?;
                let merged = merge_config(&c.defaults, updated);
                to_lua_json(lua, &merged)
            })?,
        )?;
    }
    Ok(t)
}

fn build_theme_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    {
        let c = ctx.clone();
        t.set(
            "tokens",
            lua.create_function(move |lua, ()| {
                let val = c.host.theme_tokens().map_err(host_err)?;
                to_lua_json(lua, &val)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "on_change",
            lua.create_function(move |lua, cb: Option<Function>| {
                c.subscribe(lua, "theme.changed".to_owned(), cb)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "call",
            lua.create_function(move |lua, (method, params): (String, Option<Value>)| {
                let json_params = match params {
                    Some(v) => from_lua_json(lua, v)?,
                    None => serde_json::Value::Null,
                };
                invoke_service(lua, &c, ServiceDomain::Theme, &method, json_params)
            })?,
        )?;
    }
    for &method in &[
        "list",
        "current",
        "backgrounds",
        "current_background",
        "apply",
        "preview_colors",
        "set_background",
        "next_background",
        "remove",
        "install_prompt",
        "prefetch_thumbnails",
    ] {
        let c = ctx.clone();
        t.set(
            method,
            lua.create_function(move |lua, args: MultiValue| {
                let params = multi_args_to_json(lua, args)?;
                invoke_service(lua, &c, ServiceDomain::Theme, method, params)
            })?,
        )?;
    }
    Ok(t)
}

fn build_ui_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let t = lua.create_table()?;

    let register_panel_fn = |table: &Table,
                             name: &'static str,
                             builder: fn(Option<String>, Option<String>) -> UiCommand|
     -> mlua::Result<()> {
        let c = ctx.clone();
        let api = format!("shell.ui.{name}");
        table.set(
            name,
            lua.create_function(
                move |lua, (id, monitor): (Option<String>, Option<String>)| {
                    c.require_cap(Capability::Ui, &api)?;
                    let res = c
                        .host
                        .ui_command(&c.ext_id, builder(id, monitor))
                        .map_err(host_err)?;
                    to_lua_json(lua, &res)
                },
            )?,
        )
    };

    register_panel_fn(&t, "toggle_panel", |panel_id, monitor| {
        UiCommand::TogglePanel { panel_id, monitor }
    })?;
    register_panel_fn(&t, "open_panel", |panel_id, monitor| UiCommand::OpenPanel {
        panel_id,
        monitor,
    })?;
    register_panel_fn(&t, "toggle_popup", |popup_id, monitor| {
        UiCommand::TogglePopup { popup_id, monitor }
    })?;
    register_panel_fn(&t, "open_popup", |popup_id, monitor| UiCommand::OpenPopup {
        popup_id,
        monitor,
    })?;

    {
        let c = ctx.clone();
        t.set(
            "close_panel",
            lua.create_function(move |lua, panel_id: Option<String>| {
                c.require_cap(Capability::Ui, "shell.ui.close_panel")?;
                let res = c
                    .host
                    .ui_command(&c.ext_id, UiCommand::ClosePanel { panel_id })
                    .map_err(host_err)?;
                to_lua_json(lua, &res)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "close_popup",
            lua.create_function(move |lua, popup_id: Option<String>| {
                c.require_cap(Capability::Ui, "shell.ui.close_popup")?;
                let res = c
                    .host
                    .ui_command(&c.ext_id, UiCommand::ClosePopup { popup_id })
                    .map_err(host_err)?;
                to_lua_json(lua, &res)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "open_modal",
            lua.create_function(
                move |lua, (modal_id, args, monitor): (String, Option<Value>, Option<String>)| {
                    c.require_cap(Capability::Ui, "shell.ui.open_modal")?;
                    let json_args = match args {
                        Some(v) => from_lua_json(lua, v)?,
                        None => serde_json::Value::Null,
                    };
                    let res = c
                        .host
                        .ui_command(
                            &c.ext_id,
                            UiCommand::OpenModal {
                                modal_id,
                                args: json_args,
                                monitor,
                            },
                        )
                        .map_err(host_err)?;
                    to_lua_json(lua, &res)
                },
            )?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "toggle_modal",
            lua.create_function(
                move |lua, (modal_id, args, monitor): (String, Option<Value>, Option<String>)| {
                    c.require_cap(Capability::Ui, "shell.ui.toggle_modal")?;
                    let json_args = match args {
                        Some(v) => from_lua_json(lua, v)?,
                        None => serde_json::Value::Null,
                    };
                    let res = c
                        .host
                        .ui_command(
                            &c.ext_id,
                            UiCommand::ToggleModal {
                                modal_id,
                                args: json_args,
                                monitor,
                            },
                        )
                        .map_err(host_err)?;
                    to_lua_json(lua, &res)
                },
            )?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "close_modal",
            lua.create_function(
                move |lua, (modal_id, reason): (Option<String>, Option<String>)| {
                    c.require_cap(Capability::Ui, "shell.ui.close_modal")?;
                    let res = c
                        .host
                        .ui_command(&c.ext_id, UiCommand::CloseModal { modal_id, reason })
                        .map_err(host_err)?;
                    to_lua_json(lua, &res)
                },
            )?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "set_overlay",
            lua.create_function(move |lua, (visible, monitor): (bool, Option<String>)| {
                c.require_cap(Capability::Ui, "shell.ui.set_overlay")?;
                let res = c
                    .host
                    .ui_command(&c.ext_id, UiCommand::SetOverlay { visible, monitor })
                    .map_err(host_err)?;
                to_lua_json(lua, &res)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "set_input_mode",
            lua.create_function(move |lua, mode_str: String| {
                c.require_cap(Capability::Ui, "shell.ui.set_input_mode")?;
                let mode = match mode_str.as_str() {
                    "none" => OverlayInputMode::None,
                    "regions" => OverlayInputMode::Regions,
                    "all" => OverlayInputMode::All,
                    other => {
                        return Err(mlua::Error::RuntimeError(format!(
                            "invalid input mode '{other}', expected 'none', 'regions', or 'all'"
                        )));
                    }
                };
                let res = c
                    .host
                    .ui_command(&c.ext_id, UiCommand::SetInputMode { mode })
                    .map_err(host_err)?;
                to_lua_json(lua, &res)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "request_redraw",
            lua.create_function(move |lua, ()| {
                c.require_cap(Capability::Ui, "shell.ui.request_redraw")?;
                let res = c
                    .host
                    .ui_command(&c.ext_id, UiCommand::RequestRedraw)
                    .map_err(host_err)?;
                to_lua_json(lua, &res)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "show_tooltip",
            lua.create_function(move |lua, text: String| {
                c.require_cap(Capability::Ui, "shell.ui.show_tooltip")?;
                let res = c
                    .host
                    .ui_command(&c.ext_id, UiCommand::ShowTooltip { text })
                    .map_err(host_err)?;
                to_lua_json(lua, &res)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "hide_tooltip",
            lua.create_function(move |lua, ()| {
                c.require_cap(Capability::Ui, "shell.ui.hide_tooltip")?;
                let res = c
                    .host
                    .ui_command(&c.ext_id, UiCommand::HideTooltip)
                    .map_err(host_err)?;
                to_lua_json(lua, &res)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "open_settings",
            lua.create_function(move |lua, page: Option<String>| {
                c.require_cap(Capability::Ui, "shell.ui.open_settings")?;
                let payload = match page {
                    Some(p) if !p.trim().is_empty() => serde_json::json!({ "page": p }),
                    _ => serde_json::Value::Null,
                };
                let res = c
                    .host
                    .ui_command(
                        &c.ext_id,
                        UiCommand::Custom {
                            name: "open_settings".to_owned(),
                            payload,
                        },
                    )
                    .map_err(host_err)?;
                to_lua_json(lua, &res)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "command",
            lua.create_function(move |lua, (name, payload): (String, Option<Value>)| {
                c.require_cap(Capability::Ui, "shell.ui.command")?;
                let json_payload = match payload {
                    Some(v) => from_lua_json(lua, v)?,
                    None => serde_json::Value::Null,
                };
                let res = c
                    .host
                    .ui_command(
                        &c.ext_id,
                        UiCommand::Custom {
                            name,
                            payload: json_payload,
                        },
                    )
                    .map_err(host_err)?;
                to_lua_json(lua, &res)
            })?,
        )?;
    }
    Ok(t)
}

fn build_clipboard_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let t = build_service_base(
        lua,
        ctx,
        ServiceDomain::Clipboard,
        &["list", "delete", "clear"],
        "clipboard.changed",
    )?;
    {
        let c = ctx.clone();
        t.set(
            "copy_entry",
            lua.create_function(move |lua, args: MultiValue| {
                let params = multi_args_to_json(lua, args)?;
                invoke_service(lua, &c, ServiceDomain::Clipboard, "copy", params)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "copy",
            lua.create_function(move |lua, arg: Value| {
                c.require_cap(Capability::Clipboard, "shell.clipboard.copy")?;
                match arg {
                    Value::String(s) => {
                        let text = s.to_str()?.to_owned();
                        let res = c
                            .with_host_io(|| {
                                c.host
                                    .ui_command(&c.ext_id, UiCommand::ClipboardCopy { text })
                            })
                            .map_err(host_err)?;
                        to_lua_json(lua, &res)
                    }
                    Value::Table(_) => {
                        let params = from_lua_json(lua, arg)?;
                        invoke_service(lua, &c, ServiceDomain::Clipboard, "copy", params)
                    }
                    other => Err(mlua::Error::RuntimeError(format!(
                        "shell.clipboard.copy expects string or table, got {}",
                        other.type_name()
                    ))),
                }
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "read",
            lua.create_function(move |lua, ()| {
                c.require_cap(Capability::Clipboard, "shell.clipboard.read")?;
                let res = c
                    .with_host_io(|| c.host.ui_command(&c.ext_id, UiCommand::ClipboardRead))
                    .map_err(host_err)?;
                to_lua_json(lua, &res)
            })?,
        )?;
    }
    Ok(t)
}

fn build_ipc_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    {
        let c = ctx.clone();
        t.set(
            "register",
            lua.create_function(move |lua, (target, handler): (String, Option<Function>)| {
                c.require_cap(Capability::Ipc, "shell.ipc.register")?;
                c.host.ipc_register(&c.ext_id, &target).map_err(host_err)?;
                if let Ok(mut guard) = c.bindings.lock() {
                    guard.ipc_targets.insert(target.clone());
                }
                if let Some(cb) = handler {
                    let handlers: Table = lua.named_registry_value(IPC_HANDLERS_KEY)?;
                    handlers.set(target, cb)?;
                }
                Ok(())
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "call",
            lua.create_function(
                move |lua, (target, action, args): (String, String, Option<Table>)| {
                    c.require_cap(Capability::Ipc, "shell.ipc.call")?;
                    let mut json_args = Vec::new();
                    if let Some(list) = args {
                        for i in 1..=list.raw_len() {
                            let val: Value = list.raw_get(i)?;
                            json_args.push(from_lua_json(lua, val)?);
                        }
                    }
                    let res = c
                        .with_host_io(|| c.host.ipc_call(&c.ext_id, &target, &action, json_args))
                        .map_err(host_err)?;
                    to_lua_json(lua, &res)
                },
            )?,
        )?;
    }
    Ok(t)
}

fn build_timer_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    {
        let c = ctx.clone();
        t.set(
            "after_ms",
            lua.create_function(
                move |lua, (delay_ms, topic, cb): (u64, String, Option<Function>)| {
                    c.require_cap(Capability::Timer, "shell.timer.after_ms")?;
                    let timer_id = c
                        .host
                        .timer_schedule(
                            &c.ext_id,
                            TimerSpec::AfterMs {
                                delay_ms,
                                topic: topic.clone(),
                            },
                        )
                        .map_err(host_err)?;
                    c.subscribe(lua, topic, cb)?;
                    Ok(timer_id)
                },
            )?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "every_ms",
            lua.create_function(
                move |lua, (interval_ms, topic, cb): (u64, String, Option<Function>)| {
                    c.require_cap(Capability::Timer, "shell.timer.every_ms")?;
                    let timer_id = c
                        .host
                        .timer_schedule(
                            &c.ext_id,
                            TimerSpec::EveryMs {
                                interval_ms,
                                topic: topic.clone(),
                            },
                        )
                        .map_err(host_err)?;
                    c.subscribe(lua, topic, cb)?;
                    Ok(timer_id)
                },
            )?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "wall_clock",
            lua.create_function(
                move |lua, (step_ms, topic, cb): (u64, Option<String>, Option<Function>)| {
                    c.require_cap(Capability::Timer, "shell.timer.wall_clock")?;
                    let resolved_topic = topic.unwrap_or_else(|| "timer.wall_clock".to_owned());
                    let timer_id = c
                        .host
                        .timer_schedule(
                            &c.ext_id,
                            TimerSpec::WallClock {
                                step_ms,
                                topic: resolved_topic.clone(),
                            },
                        )
                        .map_err(host_err)?;
                    c.subscribe(lua, resolved_topic, cb)?;
                    Ok(timer_id)
                },
            )?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "cancel",
            lua.create_function(move |_, timer_id: String| {
                c.require_cap(Capability::Timer, "shell.timer.cancel")?;
                c.host.timer_cancel(&c.ext_id, &timer_id).map_err(host_err)
            })?,
        )?;
    }
    Ok(t)
}

fn build_fs_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    {
        let c = ctx.clone();
        t.set(
            "read",
            lua.create_function(move |_, path: String| {
                c.require_cap(Capability::Fs, "shell.fs.read")?;
                c.with_host_io(|| c.host.fs_read(&c.ext_id, &path))
                    .map_err(host_err)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "read_bytes",
            lua.create_function(move |lua, path: String| {
                c.require_cap(Capability::Fs, "shell.fs.read_bytes")?;
                let bytes = c
                    .with_host_io(|| c.host.fs_read_bytes(&c.ext_id, &path))
                    .map_err(host_err)?;
                lua.create_buffer(&bytes)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "write_atomic",
            lua.create_function(move |_, (path, data): (String, Value)| {
                c.require_cap(Capability::Fs, "shell.fs.write_atomic")?;
                let bytes = lua_value_to_bytes(data, "shell.fs.write_atomic")?;
                c.with_host_io(|| c.host.fs_write_atomic(&c.ext_id, &path, &bytes))
                    .map_err(host_err)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "exists",
            lua.create_function(move |_, path: String| {
                c.require_cap(Capability::Fs, "shell.fs.exists")?;
                c.host.fs_exists(&c.ext_id, &path).map_err(host_err)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "watch",
            lua.create_function(
                move |lua, (path, topic, cb): (String, Option<String>, Option<Function>)| {
                    c.require_cap(Capability::Fs, "shell.fs.watch")?;
                    let resolved_topic = topic.unwrap_or_else(|| format!("fs.changed:{path}"));
                    let watch_id = c
                        .host
                        .fs_watch(&c.ext_id, &path, &resolved_topic)
                        .map_err(host_err)?;
                    c.subscribe(lua, resolved_topic, cb)?;
                    Ok(watch_id)
                },
            )?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "xdg_paths",
            lua.create_function(move |lua, ()| {
                c.require_cap(Capability::Fs, "shell.fs.xdg_paths")?;
                let paths = c.host.xdg_paths().map_err(host_err)?;
                to_lua_value(lua, &paths)
            })?,
        )?;
    }
    Ok(t)
}

fn extract_string_list(table: Option<Table>) -> mlua::Result<Vec<String>> {
    let mut out = Vec::new();
    if let Some(t) = table {
        for i in 1..=t.raw_len() {
            let s: String = t.raw_get(i)?;
            out.push(s);
        }
    }
    Ok(out)
}

fn extract_env_map(table: Option<Table>) -> mlua::Result<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    if let Some(t) = table {
        for pair in t.pairs::<String, String>() {
            let (k, v) = pair?;
            out.insert(k, v);
        }
    }
    Ok(out)
}

fn build_process_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    {
        let c = ctx.clone();
        t.set(
            "run",
            lua.create_function(
                move |lua, (cmd_or_opts, args_opt, opts_opt): (Value, Option<Table>, Option<Table>)| {
                    c.require_cap(Capability::Process, "shell.process.run")?;
                    let req = match cmd_or_opts {
                        Value::String(prog) => {
                            let opts = opts_opt;
                            let stdin = opts
                                .as_ref()
                                .map(|o| o.get::<Option<String>>("stdin"))
                                .transpose()?
                                .flatten();
                            let timeout_ms = opts
                                .as_ref()
                                .map(|o| o.get::<Option<u64>>("timeout_ms"))
                                .transpose()?
                                .flatten();
                            let cwd = opts
                                .as_ref()
                                .map(|o| o.get::<Option<String>>("cwd"))
                                .transpose()?
                                .flatten();
                            let env = extract_env_map(
                                opts.as_ref()
                                    .map(|o| o.get::<Option<Table>>("env"))
                                    .transpose()?
                                    .flatten(),
                            )?;
                            ProcessRunRequest {
                                program: prog.to_str()?.to_owned(),
                                args: extract_string_list(args_opt)?,
                                stdin,
                                timeout_ms,
                                cwd,
                                env,
                            }
                        }
                        Value::Table(tbl) => {
                            let fallback_opts = opts_opt.as_ref().or(args_opt.as_ref());
                            let (program, args) = if let Some(p) = tbl.get::<Option<String>>("program")? {
                                (p, extract_string_list(tbl.get::<Option<Table>>("args")?)?)
                            } else {
                                let argv = extract_string_list(Some(tbl.clone()))?;
                                let Some((first, rest)) = argv.split_first() else {
                                    return Err(mlua::Error::RuntimeError(
                                        "shell.process.run requires a non-empty command".to_owned(),
                                    ));
                                };
                                (first.clone(), rest.to_vec())
                            };
                            let stdin = match tbl.get::<Option<String>>("stdin")? {
                                Some(v) => Some(v),
                                None => fallback_opts
                                    .map(|o| o.get::<Option<String>>("stdin"))
                                    .transpose()?
                                    .flatten(),
                            };
                            let timeout_ms = match tbl.get::<Option<u64>>("timeout_ms")? {
                                Some(v) => Some(v),
                                None => fallback_opts
                                    .map(|o| o.get::<Option<u64>>("timeout_ms"))
                                    .transpose()?
                                    .flatten(),
                            };
                            let cwd = match tbl.get::<Option<String>>("cwd")? {
                                Some(v) => Some(v),
                                None => fallback_opts
                                    .map(|o| o.get::<Option<String>>("cwd"))
                                    .transpose()?
                                    .flatten(),
                            };
                            let env_tbl = match tbl.get::<Option<Table>>("env")? {
                                Some(t) => Some(t),
                                None => fallback_opts
                                    .map(|o| o.get::<Option<Table>>("env"))
                                    .transpose()?
                                    .flatten(),
                            };
                            ProcessRunRequest {
                                program,
                                args,
                                stdin,
                                timeout_ms,
                                cwd,
                                env: extract_env_map(env_tbl)?,
                            }
                        }
                        other => {
                            return Err(mlua::Error::RuntimeError(format!(
                                "shell.process.run expects program string or table, got {}",
                                other.type_name()
                            )));
                        }
                    };
                    let out = c
                        .with_host_io(|| c.host.process_run(&c.ext_id, req))
                        .map_err(host_err)?;
                    to_lua_value(lua, &out)
                },
            )?,
        )?;
    }

    let spawn_fn = |detached_default: bool, api_name: &'static str| -> mlua::Result<Function> {
        let c = ctx.clone();
        lua.create_function(
            move |lua, (cmd_or_opts, args_opt, opts_opt): (Value, Option<Table>, Option<Table>)| {
                c.require_cap(Capability::Process, api_name)?;
                let req = match cmd_or_opts {
                    Value::String(prog) => {
                        let cwd = opts_opt
                            .as_ref()
                            .map(|o| o.get::<Option<String>>("cwd"))
                            .transpose()?
                            .flatten();
                        let line_topic = opts_opt
                            .as_ref()
                            .map(|o| o.get::<Option<String>>("topic"))
                            .transpose()?
                            .flatten();
                        let env = extract_env_map(
                            opts_opt
                                .as_ref()
                                .map(|o| o.get::<Option<Table>>("env"))
                                .transpose()?
                                .flatten(),
                        )?;
                        ProcessSpawnRequest {
                            program: prog.to_str()?.to_owned(),
                            args: extract_string_list(args_opt)?,
                            detached: detached_default,
                            cwd,
                            env,
                            line_topic,
                        }
                    }
                    Value::Table(tbl) => {
                        let fallback_opts = opts_opt.as_ref().or(args_opt.as_ref());
                        let (program, args) =
                            if let Some(p) = tbl.get::<Option<String>>("program")? {
                                (p, extract_string_list(tbl.get::<Option<Table>>("args")?)?)
                            } else {
                                let argv = extract_string_list(Some(tbl.clone()))?;
                                let Some((first, rest)) = argv.split_first() else {
                                    return Err(mlua::Error::RuntimeError(format!(
                                        "{api_name} requires a non-empty command"
                                    )));
                                };
                                (first.clone(), rest.to_vec())
                            };
                        let detached = match tbl.get::<Option<bool>>("detached")? {
                            Some(v) => v,
                            None => fallback_opts
                                .map(|o| o.get::<Option<bool>>("detached"))
                                .transpose()?
                                .flatten()
                                .unwrap_or(detached_default),
                        };
                        let cwd = match tbl.get::<Option<String>>("cwd")? {
                            Some(v) => Some(v),
                            None => fallback_opts
                                .map(|o| o.get::<Option<String>>("cwd"))
                                .transpose()?
                                .flatten(),
                        };
                        let env_tbl = match tbl.get::<Option<Table>>("env")? {
                            Some(t) => Some(t),
                            None => fallback_opts
                                .map(|o| o.get::<Option<Table>>("env"))
                                .transpose()?
                                .flatten(),
                        };
                        let line_topic = match tbl.get::<Option<String>>("topic")? {
                            Some(v) => Some(v),
                            None => fallback_opts
                                .map(|o| o.get::<Option<String>>("topic"))
                                .transpose()?
                                .flatten(),
                        };
                        ProcessSpawnRequest {
                            program,
                            args,
                            detached,
                            cwd,
                            env: extract_env_map(env_tbl)?,
                            line_topic,
                        }
                    }
                    other => {
                        return Err(mlua::Error::RuntimeError(format!(
                            "{api_name} expects program string or table, got {}",
                            other.type_name()
                        )));
                    }
                };
                let subscribe_topic = req.line_topic.clone();
                let pid = c
                    .with_host_io(|| c.host.process_spawn(&c.ext_id, req))
                    .map_err(host_err)?;
                if let Some(topic) = subscribe_topic {
                    c.subscribe(lua, topic, None)?;
                }
                Ok(pid)
            },
        )
    };

    t.set("spawn", spawn_fn(false, "shell.process.spawn")?)?;
    t.set(
        "spawn_detached",
        spawn_fn(true, "shell.process.spawn_detached")?,
    )?;
    {
        let c = ctx.clone();
        t.set(
            "watch_lines",
            lua.create_function(
                move |lua,
                      (program, args, topic, cb): (
                    String,
                    Option<Table>,
                    String,
                    Option<Function>,
                )| {
                    c.require_cap(Capability::Process, "shell.process.watch_lines")?;
                    let req = ProcessSpawnRequest {
                        program,
                        args: extract_string_list(args)?,
                        detached: false,
                        cwd: None,
                        env: BTreeMap::new(),
                        line_topic: Some(topic.clone()),
                    };
                    let pid = c
                        .with_host_io(|| c.host.process_spawn(&c.ext_id, req))
                        .map_err(host_err)?;
                    c.subscribe(lua, topic, cb)?;
                    Ok(pid)
                },
            )?,
        )?;
    }
    Ok(t)
}

fn build_http_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    {
        let c = ctx.clone();
        t.set(
            "get",
            lua.create_function(move |lua, (url, opts): (String, Option<Table>)| {
                c.require_cap(Capability::Http, "shell.http.get")?;
                let headers = extract_env_map(
                    opts.as_ref()
                        .map(|o| o.get::<Option<Table>>("headers"))
                        .transpose()?
                        .flatten(),
                )?;
                let timeout_ms = opts
                    .as_ref()
                    .map(|o| o.get::<Option<u64>>("timeout_ms"))
                    .transpose()?
                    .flatten();
                let resp = c
                    .with_host_io(|| {
                        c.host.http_get(
                            &c.ext_id,
                            HttpRequest {
                                url,
                                headers,
                                timeout_ms,
                            },
                        )
                    })
                    .map_err(host_err)?;
                to_lua_value(lua, &resp)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "download_cached",
            lua.create_function(move |_, (url, ttl_secs): (String, Option<u64>)| {
                c.require_cap(Capability::Http, "shell.http.download_cached")?;
                c.with_host_io(|| {
                    c.host
                        .http_download_cached(&c.ext_id, &url, ttl_secs.unwrap_or(3600))
                })
                .map_err(host_err)
            })?,
        )?;
    }
    Ok(t)
}

fn build_socket_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let socket = lua.create_table()?;

    // shell.socket.tcp
    let tcp = lua.create_table()?;
    {
        let c = ctx.clone();
        tcp.set(
            "connect",
            lua.create_function(move |_, (host, port, opts): (String, u16, Option<Table>)| {
                c.require_cap(Capability::SocketTcp, "shell.socket.tcp.connect")?;
                let nodelay = opts
                    .as_ref()
                    .map(|o| o.get::<Option<bool>>("nodelay"))
                    .transpose()?
                    .flatten()
                    .unwrap_or(true);
                c.with_host_io(|| c.host.socket_tcp_connect(&c.ext_id, &host, port, nodelay))
                    .map_err(host_err)
            })?,
        )?;
    }
    for fn_name in ["send_bytes", "send"] {
        let c = ctx.clone();
        let api = format!("shell.socket.tcp.{fn_name}");
        tcp.set(
            fn_name,
            lua.create_function(move |_, (handle, data): (String, Value)| {
                c.require_cap(Capability::SocketTcp, &api)?;
                let bytes = lua_value_to_bytes(data, &api)?;
                c.with_host_io(|| c.host.socket_tcp_send_bytes(&c.ext_id, &handle, &bytes))
                    .map_err(host_err)
            })?,
        )?;
    }
    for fn_name in ["recv_bytes", "recv"] {
        let c = ctx.clone();
        let api = format!("shell.socket.tcp.{fn_name}");
        tcp.set(
            fn_name,
            lua.create_function(
                move |lua, (handle, max_bytes, timeout_ms): (String, Option<usize>, Option<u64>)| {
                    c.require_cap(Capability::SocketTcp, &api)?;
                    let bytes = c
                        .with_host_io(|| {
                            c.host.socket_tcp_recv_bytes(
                                &c.ext_id,
                                &handle,
                                max_bytes.unwrap_or(65_536),
                                timeout_ms,
                            )
                        })
                        .map_err(host_err)?;
                    lua.create_buffer(&bytes)
                },
            )?,
        )?;
    }
    {
        let c = ctx.clone();
        tcp.set(
            "close",
            lua.create_function(move |_, handle: String| {
                c.require_cap(Capability::SocketTcp, "shell.socket.tcp.close")?;
                c.host
                    .socket_tcp_close(&c.ext_id, &handle)
                    .map_err(host_err)
            })?,
        )?;
    }
    socket.set("tcp", tcp)?;

    // shell.socket.unix
    let unix = lua.create_table()?;
    {
        let c = ctx.clone();
        unix.set(
            "connect",
            lua.create_function(move |_, path: String| {
                c.require_cap(Capability::SocketUnix, "shell.socket.unix.connect")?;
                c.with_host_io(|| c.host.socket_unix_connect(&c.ext_id, &path))
                    .map_err(host_err)
            })?,
        )?;
    }
    for fn_name in ["send_bytes", "send"] {
        let c = ctx.clone();
        let api = format!("shell.socket.unix.{fn_name}");
        unix.set(
            fn_name,
            lua.create_function(move |_, (handle, data): (String, Value)| {
                c.require_cap(Capability::SocketUnix, &api)?;
                let bytes = lua_value_to_bytes(data, &api)?;
                c.with_host_io(|| c.host.socket_unix_send_bytes(&c.ext_id, &handle, &bytes))
                    .map_err(host_err)
            })?,
        )?;
    }
    for fn_name in ["recv_bytes", "recv"] {
        let c = ctx.clone();
        let api = format!("shell.socket.unix.{fn_name}");
        unix.set(
            fn_name,
            lua.create_function(
                move |lua, (handle, max_bytes, timeout_ms): (String, Option<usize>, Option<u64>)| {
                    c.require_cap(Capability::SocketUnix, &api)?;
                    let bytes = c
                        .with_host_io(|| {
                            c.host.socket_unix_recv_bytes(
                                &c.ext_id,
                                &handle,
                                max_bytes.unwrap_or(65_536),
                                timeout_ms,
                            )
                        })
                        .map_err(host_err)?;
                    lua.create_buffer(&bytes)
                },
            )?,
        )?;
    }
    {
        let c = ctx.clone();
        unix.set(
            "close",
            lua.create_function(move |_, handle: String| {
                c.require_cap(Capability::SocketUnix, "shell.socket.unix.close")?;
                c.host
                    .socket_unix_close(&c.ext_id, &handle)
                    .map_err(host_err)
            })?,
        )?;
    }
    socket.set("unix", unix)?;

    // Direct aliases matching prompt terminology
    {
        let c = ctx.clone();
        socket.set(
            "tcp_connect",
            lua.create_function(move |_, (host, port, opts): (String, u16, Option<Table>)| {
                c.require_cap(Capability::SocketTcp, "shell.socket.tcp_connect")?;
                let nodelay = opts
                    .as_ref()
                    .map(|o| o.get::<Option<bool>>("nodelay"))
                    .transpose()?
                    .flatten()
                    .unwrap_or(true);
                c.with_host_io(|| c.host.socket_tcp_connect(&c.ext_id, &host, port, nodelay))
                    .map_err(host_err)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        socket.set(
            "unix_connect",
            lua.create_function(move |_, path: String| {
                c.require_cap(Capability::SocketUnix, "shell.socket.unix_connect")?;
                c.with_host_io(|| c.host.socket_unix_connect(&c.ext_id, &path))
                    .map_err(host_err)
            })?,
        )?;
    }

    Ok(socket)
}

fn build_tz_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    {
        let c = ctx.clone();
        t.set(
            "query",
            lua.create_function(move |lua, (action, params): (String, Option<Value>)| {
                c.require_cap(Capability::Tz, "shell.tz.query")?;
                let json_params = match params {
                    Some(v) => from_lua_json(lua, v)?,
                    None => serde_json::Value::Null,
                };
                let res = c
                    .host
                    .tz_query(&c.ext_id, &action, json_params)
                    .map_err(host_err)?;
                to_lua_json(lua, &res)
            })?,
        )?;
    }
    for action in [
        "offset",
        "list_zones",
        "coordinates",
        "transitions",
        "local_zone",
    ] {
        let c = ctx.clone();
        let act = action.to_owned();
        let api = format!("shell.tz.{action}");
        t.set(
            action,
            lua.create_function(move |lua, params: Option<Value>| {
                c.require_cap(Capability::Tz, &api)?;
                let json_params = match params {
                    Some(v) => from_lua_json(lua, v)?,
                    None => serde_json::Value::Null,
                };
                let res = c
                    .host
                    .tz_query(&c.ext_id, &act, json_params)
                    .map_err(host_err)?;
                to_lua_json(lua, &res)
            })?,
        )?;
    }
    Ok(t)
}

// ============================================================================
// Desktop / System Service Domain Bindings
// ============================================================================

fn invoke_service(
    lua: &Lua,
    ctx: &ApiContext,
    domain: ServiceDomain,
    method: &str,
    params: serde_json::Value,
) -> mlua::Result<Value> {
    let api = format!("shell.{}.{}", domain.as_str(), method);
    ctx.require_cap(domain.required_capability(), &api)?;
    let res = ctx
        .with_host_io(|| match domain {
            ServiceDomain::Hyprland => ctx.host.hyprland_call(&ctx.ext_id, method, params),
            ServiceDomain::Launcher => ctx.host.launcher_call(&ctx.ext_id, method, params),
            ServiceDomain::Hokum => ctx.host.hokum_call(&ctx.ext_id, method, params),
            ServiceDomain::Notifications => {
                ctx.host.notifications_call(&ctx.ext_id, method, params)
            }
            ServiceDomain::Tray => ctx.host.tray_call(&ctx.ext_id, method, params),
            ServiceDomain::Mpris => ctx.host.mpris_call(&ctx.ext_id, method, params),
            ServiceDomain::Network => ctx.host.network_call(&ctx.ext_id, method, params),
            ServiceDomain::UPower => ctx.host.upower_call(&ctx.ext_id, method, params),
            ServiceDomain::PowerProfiles => {
                ctx.host.power_profiles_call(&ctx.ext_id, method, params)
            }
            ServiceDomain::PipeWire => ctx.host.pipewire_call(&ctx.ext_id, method, params),
            ServiceDomain::Idle => ctx.host.idle_call(&ctx.ext_id, method, params),
            ServiceDomain::Fcitx5 => ctx.host.fcitx5_call(&ctx.ext_id, method, params),
            ServiceDomain::Theme => ctx.host.theme_call(&ctx.ext_id, method, params),
            ServiceDomain::Bluetooth => ctx.host.bluetooth_call(&ctx.ext_id, method, params),
            ServiceDomain::Clipboard => ctx.host.clipboard_call(&ctx.ext_id, method, params),
            ServiceDomain::Polkit => ctx.host.polkit_call(&ctx.ext_id, method, params),
            ServiceDomain::Background => ctx.host.background_call(&ctx.ext_id, method, params),
            ServiceDomain::Lock => ctx.host.lock_call(&ctx.ext_id, method, params),
        })
        .map_err(host_err)?;
    to_lua_json(lua, &res)
}

fn build_service_base(
    lua: &Lua,
    ctx: &ApiContext,
    domain: ServiceDomain,
    methods: &[&'static str],
    change_topic: &'static str,
) -> mlua::Result<Table> {
    let t = lua.create_table()?;

    // Generic `.call(method, params?)`
    {
        let c = ctx.clone();
        t.set(
            "call",
            lua.create_function(move |lua, (method, params): (String, Option<Value>)| {
                let json_params = match params {
                    Some(v) => from_lua_json(lua, v)?,
                    None => serde_json::Value::Null,
                };
                invoke_service(lua, &c, domain, &method, json_params)
            })?,
        )?;
    }

    // Standard `.on_change(cb?)`
    {
        let c = ctx.clone();
        let topic = change_topic.to_owned();
        let api = format!("shell.{}.on_change", domain.as_str());
        t.set(
            "on_change",
            lua.create_function(move |lua, cb: Option<Function>| {
                c.require_cap(domain.required_capability(), &api)?;
                c.subscribe(lua, topic.clone(), cb)
            })?,
        )?;
    }

    // Named convenience methods forwarding positional args or single param table cleanly
    for &method in methods {
        let c = ctx.clone();
        t.set(
            method,
            lua.create_function(move |lua, args: MultiValue| {
                let params = multi_args_to_json(lua, args)?;
                invoke_service(lua, &c, domain, method, params)
            })?,
        )?;
    }

    Ok(t)
}

fn multi_args_to_json(lua: &Lua, args: MultiValue) -> mlua::Result<serde_json::Value> {
    let mut iter = args.into_iter();
    let Some(first) = iter.next() else {
        return Ok(serde_json::Value::Null);
    };
    let rest: Vec<Value> = iter.collect();
    if rest.is_empty() {
        from_lua_json(lua, first)
    } else {
        let mut arr = Vec::with_capacity(1 + rest.len());
        arr.push(from_lua_json(lua, first)?);
        for v in rest {
            arr.push(from_lua_json(lua, v)?);
        }
        Ok(serde_json::Value::Array(arr))
    }
}

fn build_hyprland_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let t = build_service_base(
        lua,
        ctx,
        ServiceDomain::Hyprland,
        &[
            "workspaces",
            "monitors",
            "clients",
            "devices",
            "active_window",
            "dispatch",
            "focus_window",
            "get_option",
            "switch_xkb_layout",
            "eval",
        ],
        "hyprland.changed",
    )?;
    let c = ctx.clone();
    t.set(
        "on_event",
        lua.create_function(
            move |lua, (event_or_cb, cb_opt): (Value, Option<Function>)| {
                c.require_cap(Capability::Hyprland, "shell.hyprland.on_event")?;
                match event_or_cb {
                    Value::String(ev) => {
                        let topic = format!("hyprland.{}", ev.to_str()?);
                        c.subscribe(lua, topic, cb_opt)
                    }
                    Value::Function(cb) => c.subscribe(lua, "hyprland.*".to_owned(), Some(cb)),
                    Value::Nil => c.subscribe(lua, "hyprland.*".to_owned(), None),
                    other => Err(mlua::Error::RuntimeError(format!(
                        "shell.hyprland.on_event expects event name or callback, got {}",
                        other.type_name()
                    ))),
                }
            },
        )?,
    )?;
    Ok(t)
}

fn build_launcher_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let t = build_service_base(
        lua,
        ctx,
        ServiceDomain::Launcher,
        &["toggle", "summon", "close", "settings", "is_visible"],
        "launcher.visibility",
    )?;
    let c = ctx.clone();
    t.set(
        "on_visibility_change",
        lua.create_function(move |lua, cb: Option<Function>| {
            c.require_cap(Capability::Launcher, "shell.launcher.on_visibility_change")?;
            c.subscribe(lua, "launcher.visibility".to_owned(), cb)
        })?,
    )?;
    Ok(t)
}

fn build_hokum_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    build_service_base(
        lua,
        ctx,
        ServiceDomain::Hokum,
        &["is_dnd", "set_dnd", "toggle_dnd", "notify"],
        "hokum.changed",
    )
}

const MAX_NOTIFICATION_HISTORY_LIMIT: usize = 500;

fn parse_lua_notification_id(val: Value, api: &str) -> mlua::Result<u32> {
    match val {
        Value::Integer(i) => {
            if i < 1 {
                return Err(mlua::Error::RuntimeError(format!(
                    "{api} expects positive integer notification id (1..={}), got {i}",
                    u32::MAX
                )));
            }
            u32::try_from(i).map_err(|_| {
                mlua::Error::RuntimeError(format!(
                    "{api} expects notification id in 1..={}, got {i}",
                    u32::MAX
                ))
            })
        }
        Value::Number(n) => {
            if !n.is_finite() || n.fract() != 0.0 || n < 1.0 || n > f64::from(u32::MAX) {
                return Err(mlua::Error::RuntimeError(format!(
                    "{api} expects positive integer notification id (1..={}), got {n}",
                    u32::MAX
                )));
            }
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "validated finite integral float in 1..=u32::MAX"
            )]
            Ok(n as u32)
        }
        other => Err(mlua::Error::RuntimeError(format!(
            "{api} expects positive integer notification id (1..={}), got {}",
            u32::MAX,
            other.type_name()
        ))),
    }
}

fn parse_lua_optional_notification_id(val: Option<Value>, api: &str) -> mlua::Result<Option<u32>> {
    match val {
        None | Some(Value::Nil) => Ok(None),
        Some(other) => parse_lua_notification_id(other, api).map(Some),
    }
}

fn parse_lua_history_limit(val: Option<Value>, api: &str) -> mlua::Result<Option<usize>> {
    match val {
        None | Some(Value::Nil) => Ok(None),
        Some(Value::Integer(i)) => {
            if i < 1 {
                return Err(mlua::Error::RuntimeError(format!(
                    "{api} expects positive integer limit (>= 1), got {i}"
                )));
            }
            let clamped = usize::try_from(i)
                .unwrap_or(MAX_NOTIFICATION_HISTORY_LIMIT)
                .min(MAX_NOTIFICATION_HISTORY_LIMIT);
            Ok(Some(clamped))
        }
        Some(Value::Number(n)) => {
            if !n.is_finite() || n.fract() != 0.0 || n < 1.0 {
                return Err(mlua::Error::RuntimeError(format!(
                    "{api} expects positive integer limit (>= 1), got {n}"
                )));
            }
            if n >= MAX_NOTIFICATION_HISTORY_LIMIT as f64 {
                Ok(Some(MAX_NOTIFICATION_HISTORY_LIMIT))
            } else {
                #[expect(
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss,
                    reason = "validated finite integral float in 1..MAX_NOTIFICATION_HISTORY_LIMIT"
                )]
                Ok(Some(n as usize))
            }
        }
        Some(other) => Err(mlua::Error::RuntimeError(format!(
            "{api} expects positive integer limit (>= 1), got {}",
            other.type_name()
        ))),
    }
}

fn parse_lua_non_empty_string(val: Value, field: &str, api: &str) -> mlua::Result<String> {
    match val {
        Value::String(s) => {
            let text = s.to_str()?.to_owned();
            if text.trim().is_empty() {
                return Err(mlua::Error::RuntimeError(format!(
                    "{api} expects non-empty {field}"
                )));
            }
            Ok(text)
        }
        other => Err(mlua::Error::RuntimeError(format!(
            "{api} expects string {field}, got {}",
            other.type_name()
        ))),
    }
}

fn parse_lua_bool(val: Value, field: &str, api: &str) -> mlua::Result<bool> {
    match val {
        Value::Boolean(b) => Ok(b),
        other => Err(mlua::Error::RuntimeError(format!(
            "{api} expects boolean {field}, got {}",
            other.type_name()
        ))),
    }
}

fn build_notifications_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let t = lua.create_table()?;

    {
        let c = ctx.clone();
        t.set(
            "call",
            lua.create_function(move |lua, (method, params): (Value, Option<Value>)| {
                c.require_cap(Capability::Notifications, "shell.notifications.call")?;
                let method_name =
                    parse_lua_non_empty_string(method, "method", "shell.notifications.call")?;
                let json_params = match params {
                    Some(v) => from_lua_json(lua, v)?,
                    None => serde_json::Value::Null,
                };
                invoke_service(
                    lua,
                    &c,
                    ServiceDomain::Notifications,
                    &method_name,
                    json_params,
                )
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "on_change",
            lua.create_function(move |lua, cb: Option<Value>| {
                c.require_cap(Capability::Notifications, "shell.notifications.on_change")?;
                let callback = match cb {
                    None | Some(Value::Nil) => None,
                    Some(Value::Function(f)) => Some(f),
                    Some(other) => {
                        return Err(mlua::Error::RuntimeError(format!(
                            "shell.notifications.on_change expects optional callback function, got {}",
                            other.type_name()
                        )));
                    }
                };
                c.subscribe(lua, "notifications.changed".to_owned(), callback)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "status",
            lua.create_function(move |lua, ()| {
                c.require_cap(Capability::Notifications, "shell.notifications.status")?;
                let res = c
                    .with_host_io(|| c.host.notifications_status(&c.ext_id))
                    .map_err(host_err)?;
                to_lua_json(lua, &res)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "list_active",
            lua.create_function(move |lua, ()| {
                c.require_cap(Capability::Notifications, "shell.notifications.list_active")?;
                let res = c
                    .with_host_io(|| c.host.notifications_list_active(&c.ext_id))
                    .map_err(host_err)?;
                to_lua_json(lua, &res)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "list_history",
            lua.create_function(move |lua, limit: Option<Value>| {
                c.require_cap(
                    Capability::Notifications,
                    "shell.notifications.list_history",
                )?;
                let parsed_limit =
                    parse_lua_history_limit(limit, "shell.notifications.list_history")?;
                let res = c
                    .with_host_io(|| c.host.notifications_list_history(&c.ext_id, parsed_limit))
                    .map_err(host_err)?;
                to_lua_json(lua, &res)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "is_dnd",
            lua.create_function(move |_, ()| {
                c.require_cap(Capability::Notifications, "shell.notifications.is_dnd")?;
                c.with_host_io(|| c.host.notifications_is_dnd(&c.ext_id))
                    .map_err(host_err)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "set_dnd",
            lua.create_function(move |_, enabled: Value| {
                c.require_cap(Capability::Notifications, "shell.notifications.set_dnd")?;
                let flag = parse_lua_bool(enabled, "enabled", "shell.notifications.set_dnd")?;
                c.with_host_io(|| c.host.notifications_set_dnd(&c.ext_id, flag))
                    .map_err(host_err)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "toggle_dnd",
            lua.create_function(move |_, ()| {
                c.require_cap(Capability::Notifications, "shell.notifications.toggle_dnd")?;
                c.with_host_io(|| c.host.notifications_toggle_dnd(&c.ext_id))
                    .map_err(host_err)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "dismiss",
            lua.create_function(move |_, id: Option<Value>| {
                c.require_cap(Capability::Notifications, "shell.notifications.dismiss")?;
                let parsed_id =
                    parse_lua_optional_notification_id(id, "shell.notifications.dismiss")?;
                c.with_host_io(|| c.host.notifications_dismiss(&c.ext_id, parsed_id))
                    .map_err(host_err)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "dismiss_all",
            lua.create_function(move |_, ()| {
                c.require_cap(Capability::Notifications, "shell.notifications.dismiss_all")?;
                c.with_host_io(|| c.host.notifications_dismiss_all(&c.ext_id))
                    .map_err(host_err)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "invoke",
            lua.create_function(move |_, id: Option<Value>| {
                c.require_cap(Capability::Notifications, "shell.notifications.invoke")?;
                let parsed_id =
                    parse_lua_optional_notification_id(id, "shell.notifications.invoke")?;
                c.with_host_io(|| c.host.notifications_invoke(&c.ext_id, parsed_id))
                    .map_err(host_err)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "invoke_action",
            lua.create_function(move |_, (id, key): (Value, Value)| {
                c.require_cap(
                    Capability::Notifications,
                    "shell.notifications.invoke_action",
                )?;
                let parsed_id = parse_lua_notification_id(id, "shell.notifications.invoke_action")?;
                let parsed_key =
                    parse_lua_non_empty_string(key, "key", "shell.notifications.invoke_action")?;
                c.with_host_io(|| {
                    c.host
                        .notifications_invoke_action(&c.ext_id, parsed_id, &parsed_key)
                })
                .map_err(host_err)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "mark_all_read",
            lua.create_function(move |_, ()| {
                c.require_cap(
                    Capability::Notifications,
                    "shell.notifications.mark_all_read",
                )?;
                c.with_host_io(|| c.host.notifications_mark_all_read(&c.ext_id))
                    .map_err(host_err)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "remove_history",
            lua.create_function(move |_, id: Value| {
                c.require_cap(
                    Capability::Notifications,
                    "shell.notifications.remove_history",
                )?;
                let parsed_id =
                    parse_lua_notification_id(id, "shell.notifications.remove_history")?;
                c.with_host_io(|| c.host.notifications_remove_history(&c.ext_id, parsed_id))
                    .map_err(host_err)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "clear_history",
            lua.create_function(move |_, ()| {
                c.require_cap(
                    Capability::Notifications,
                    "shell.notifications.clear_history",
                )?;
                c.with_host_io(|| c.host.notifications_clear_history(&c.ext_id))
                    .map_err(host_err)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "set_app_muted",
            lua.create_function(move |_, (app_name, muted): (Value, Value)| {
                c.require_cap(
                    Capability::Notifications,
                    "shell.notifications.set_app_muted",
                )?;
                let parsed_app = parse_lua_non_empty_string(
                    app_name,
                    "app_name",
                    "shell.notifications.set_app_muted",
                )?;
                let parsed_muted =
                    parse_lua_bool(muted, "muted", "shell.notifications.set_app_muted")?;
                c.with_host_io(|| {
                    c.host
                        .notifications_set_app_muted(&c.ext_id, &parsed_app, parsed_muted)
                })
                .map_err(host_err)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "send_test",
            lua.create_function(move |_, ()| {
                c.require_cap(Capability::Notifications, "shell.notifications.send_test")?;
                c.with_host_io(|| c.host.notifications_send_test(&c.ext_id))
                    .map_err(host_err)
            })?,
        )?;
    }

    Ok(t)
}

fn build_tray_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    build_service_base(
        lua,
        ctx,
        ServiceDomain::Tray,
        &[
            "items",
            "activate",
            "secondary_activate",
            "scroll",
            "open_dbusmenu",
            "click_menu_item",
            "context_menu_fallback",
        ],
        "tray.changed",
    )
}

fn build_mpris_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    build_service_base(
        lua,
        ctx,
        ServiceDomain::Mpris,
        &[
            "players",
            "active",
            "select",
            "play_pause",
            "play",
            "pause",
            "next",
            "previous",
        ],
        "mpris.changed",
    )
}

fn build_network_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let t = build_service_base(
        lua,
        ctx,
        ServiceDomain::Network,
        &[
            "status",
            "wifi_list",
            "scan",
            "connect",
            "disconnect",
            "forget",
            "set_radio",
            "stats",
        ],
        "network.changed",
    )?;
    let c = ctx.clone();
    t.set(
        "on_connectivity",
        lua.create_function(move |lua, cb: Option<Function>| {
            c.require_cap(Capability::Network, "shell.network.on_connectivity")?;
            c.subscribe(lua, "network.connectivity".to_owned(), cb)
        })?,
    )?;
    Ok(t)
}

fn build_upower_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    build_service_base(
        lua,
        ctx,
        ServiceDomain::UPower,
        &["state", "set_charge_limit", "top_up_once"],
        "upower.changed",
    )
}

fn build_power_profiles_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    build_service_base(
        lua,
        ctx,
        ServiceDomain::PowerProfiles,
        &["active", "list", "set"],
        "power_profiles.changed",
    )
}

fn build_pipewire_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    build_service_base(
        lua,
        ctx,
        ServiceDomain::PipeWire,
        &[
            "nodes",
            "peak_level",
            "state",
            "snapshot",
            "audio_status",
            "sinks",
            "sources",
            "streams",
            "set_default_sink",
            "set_default_source",
            "set_volume",
            "set_muted",
            "toggle_mute",
            "set_stream_volume",
            "set_stream_muted",
        ],
        "pipewire.changed",
    )
}

fn build_idle_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    build_service_base(
        lua,
        ctx,
        ServiceDomain::Idle,
        &[
            "status",
            "is_inhibited",
            "set_inhibited",
            "set_stay_awake",
            "toggle",
            "toggle_stay_awake",
            "monitor_status",
            "set_enabled",
            "toggle_enabled",
            "set_config",
        ],
        "idle.changed",
    )
}

fn build_fcitx5_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    build_service_base(
        lua,
        ctx,
        ServiceDomain::Fcitx5,
        &["state", "cycle"],
        "fcitx5.changed",
    )
}

fn build_bluetooth_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    build_service_base(
        lua,
        ctx,
        ServiceDomain::Bluetooth,
        &[
            "status",
            "set_powered",
            "set_discovery",
            "connect",
            "disconnect",
            "pair",
            "remove",
            "set_trusted",
        ],
        "bluetooth.changed",
    )
}

fn build_polkit_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    build_service_base(
        lua,
        ctx,
        ServiceDomain::Polkit,
        &[
            "active",
            "state",
            "status",
            "queue",
            "select_identity",
            "submit",
            "cancel",
            "unlock_drive",
        ],
        "polkit.changed",
    )
}

fn build_background_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    build_service_base(
        lua,
        ctx,
        ServiceDomain::Background,
        &["status", "set", "set_instant", "refresh", "set_suspended"],
        "background.changed",
    )
}

fn build_lock_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    build_service_base(
        lua,
        ctx,
        ServiceDomain::Lock,
        &["lock", "status", "is_locked", "wake"],
        "lock.changed",
    )
}
