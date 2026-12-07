use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use runeshell_luau::{
    ActionRef, Align, BarSlotKind, CanvasOp, CanvasPoint, Capability, EnumOption, ExtensionKind,
    ExtensionManager, ExtensionManifest, ExtensionStatus, ExtensionWatcher, HostBridge, HostError,
    HostResult, HttpRequest, HttpResponse, LuauError, ManifestSource, MonitorCtx, NoopHostBridge,
    OverlayCtx, OverlayInputMode, PanelCtx, ProcessRunOutput, ProcessRunRequest,
    ProcessSpawnRequest, ServiceDomain, SettingFieldKind, TextAlign, TimerSpec, UiCommand,
    ViewNode, XdgPaths,
};
use serde_json::json;
use tempfile::TempDir;

// ============================================================================
// MockHostBridge for Headless Testing
// ============================================================================

#[derive(Default)]
struct MockState {
    configs: HashMap<String, serde_json::Value>,
    ui_commands: Vec<(String, UiCommand)>,
    ipc_registered: Vec<(String, String)>,
    timers: Vec<(String, TimerSpec)>,
    files: HashMap<String, Vec<u8>>,
    tcp_sent: Vec<(String, Vec<u8>)>,
    tcp_reply_queue: Vec<Vec<u8>>,
    service_calls: Vec<(String, ServiceDomain, String, serde_json::Value)>,
    process_runs: Vec<ProcessRunRequest>,
    process_spawns: Vec<ProcessSpawnRequest>,
}

#[derive(Default)]
struct MockHostBridge {
    state: Mutex<MockState>,
}

impl MockHostBridge {
    fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn set_config(&self, ext_id: &str, value: serde_json::Value) {
        if let Ok(mut s) = self.state.lock() {
            s.configs.insert(ext_id.to_owned(), value);
        }
    }

    fn push_tcp_reply(&self, bytes: Vec<u8>) {
        if let Ok(mut s) = self.state.lock() {
            s.tcp_reply_queue.push(bytes);
        }
    }

    fn take_tcp_sent(&self) -> Vec<(String, Vec<u8>)> {
        self.state
            .lock()
            .map(|mut s| std::mem::take(&mut s.tcp_sent))
            .unwrap_or_default()
    }

    fn ui_commands(&self) -> Vec<(String, UiCommand)> {
        self.state
            .lock()
            .map(|s| s.ui_commands.clone())
            .unwrap_or_default()
    }

    fn service_calls(&self) -> Vec<(String, ServiceDomain, String, serde_json::Value)> {
        self.state
            .lock()
            .map(|s| s.service_calls.clone())
            .unwrap_or_default()
    }

    fn process_runs(&self) -> Vec<ProcessRunRequest> {
        self.state
            .lock()
            .map(|s| s.process_runs.clone())
            .unwrap_or_default()
    }

    fn process_spawns(&self) -> Vec<ProcessSpawnRequest> {
        self.state
            .lock()
            .map(|s| s.process_spawns.clone())
            .unwrap_or_default()
    }
}

impl HostBridge for MockHostBridge {
    fn config_get(&self, ext_id: &str) -> HostResult<serde_json::Value> {
        let s = self
            .state
            .lock()
            .map_err(|e| HostError::OperationFailed(e.to_string()))?;
        Ok(s.configs.get(ext_id).cloned().unwrap_or_else(|| json!({})))
    }

    fn config_update_self(
        &self,
        ext_id: &str,
        patch: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        let mut s = self
            .state
            .lock()
            .map_err(|e| HostError::OperationFailed(e.to_string()))?;
        let entry = s
            .configs
            .entry(ext_id.to_owned())
            .or_insert_with(|| json!({}));
        if let (Some(base), Some(patch_obj)) = (entry.as_object_mut(), patch.as_object()) {
            for (k, v) in patch_obj {
                base.insert(k.clone(), v.clone());
            }
        }
        Ok(entry.clone())
    }

    fn theme_tokens(&self) -> HostResult<serde_json::Value> {
        Ok(json!({
            "accent": "#7aa2f7",
            "bar.bg": "#1a1b26",
            "bar.fg": "#c0caf5",
            "urgent": "#f7768e",
        }))
    }

    fn ui_command(&self, ext_id: &str, command: UiCommand) -> HostResult<serde_json::Value> {
        let mut s = self
            .state
            .lock()
            .map_err(|e| HostError::OperationFailed(e.to_string()))?;
        s.ui_commands.push((ext_id.to_owned(), command));
        Ok(json!({ "ok": true }))
    }

    fn ipc_register(&self, ext_id: &str, target: &str) -> HostResult<()> {
        let mut s = self
            .state
            .lock()
            .map_err(|e| HostError::OperationFailed(e.to_string()))?;
        s.ipc_registered
            .push((ext_id.to_owned(), target.to_owned()));
        Ok(())
    }

    fn ipc_call(
        &self,
        _ext_id: &str,
        target: &str,
        action: &str,
        args: Vec<serde_json::Value>,
    ) -> HostResult<serde_json::Value> {
        Ok(json!({ "target": target, "action": action, "args": args }))
    }

    fn timer_schedule(&self, ext_id: &str, spec: TimerSpec) -> HostResult<String> {
        let mut s = self
            .state
            .lock()
            .map_err(|e| HostError::OperationFailed(e.to_string()))?;
        let id = format!("timer-{}", s.timers.len() + 1);
        s.timers.push((ext_id.to_owned(), spec));
        Ok(id)
    }

    fn timer_cancel(&self, _ext_id: &str, _timer_id: &str) -> HostResult<bool> {
        Ok(true)
    }

    fn fs_read(&self, _ext_id: &str, path: &str) -> HostResult<String> {
        let s = self
            .state
            .lock()
            .map_err(|e| HostError::OperationFailed(e.to_string()))?;
        let bytes = s
            .files
            .get(path)
            .ok_or_else(|| HostError::NotFound(path.to_owned()))?;
        String::from_utf8(bytes.clone()).map_err(|e| HostError::OperationFailed(e.to_string()))
    }

    fn fs_write_atomic(&self, _ext_id: &str, path: &str, data: &[u8]) -> HostResult<()> {
        let mut s = self
            .state
            .lock()
            .map_err(|e| HostError::OperationFailed(e.to_string()))?;
        s.files.insert(path.to_owned(), data.to_vec());
        Ok(())
    }

    fn fs_exists(&self, _ext_id: &str, path: &str) -> HostResult<bool> {
        let s = self
            .state
            .lock()
            .map_err(|e| HostError::OperationFailed(e.to_string()))?;
        Ok(s.files.contains_key(path))
    }

    fn fs_watch(&self, _ext_id: &str, path: &str, _topic: &str) -> HostResult<String> {
        Ok(format!("watch:{path}"))
    }

    fn xdg_paths(&self) -> HostResult<XdgPaths> {
        Ok(XdgPaths {
            home: "/home/tester".to_owned(),
            config_home: "/home/tester/.config".to_owned(),
            state_home: "/home/tester/.local/state".to_owned(),
            cache_home: "/home/tester/.cache".to_owned(),
            data_home: "/home/tester/.local/share".to_owned(),
            runtime_dir: Some("/run/user/1000".to_owned()),
        })
    }

    fn process_run(
        &self,
        _ext_id: &str,
        request: ProcessRunRequest,
    ) -> HostResult<ProcessRunOutput> {
        let stdout = format!("ran {} {:?}", request.program, request.args);
        if let Ok(mut s) = self.state.lock() {
            s.process_runs.push(request);
        }
        Ok(ProcessRunOutput {
            exit_code: 0,
            stdout,
            stderr: String::new(),
            timed_out: false,
        })
    }

    fn process_spawn(&self, _ext_id: &str, request: ProcessSpawnRequest) -> HostResult<u32> {
        if let Ok(mut s) = self.state.lock() {
            s.process_spawns.push(request);
        }
        Ok(4242)
    }

    fn http_get(&self, _ext_id: &str, request: HttpRequest) -> HostResult<HttpResponse> {
        Ok(HttpResponse {
            status: 200,
            body: format!("{{\"url\":\"{}\"}}", request.url),
            headers: Default::default(),
        })
    }

    fn http_download_cached(&self, _ext_id: &str, url: &str, _ttl_secs: u64) -> HostResult<String> {
        Ok(format!("/tmp/cache/{}", url.len()))
    }

    fn socket_tcp_connect(
        &self,
        _ext_id: &str,
        host: &str,
        port: u16,
        _nodelay: bool,
    ) -> HostResult<String> {
        Ok(format!("tcp://{host}:{port}"))
    }

    fn socket_tcp_send_bytes(
        &self,
        _ext_id: &str,
        handle: &str,
        bytes: &[u8],
    ) -> HostResult<usize> {
        let mut s = self
            .state
            .lock()
            .map_err(|e| HostError::OperationFailed(e.to_string()))?;
        s.tcp_sent.push((handle.to_owned(), bytes.to_vec()));
        Ok(bytes.len())
    }

    fn socket_tcp_recv_bytes(
        &self,
        _ext_id: &str,
        _handle: &str,
        max_bytes: usize,
        _timeout_ms: Option<u64>,
    ) -> HostResult<Vec<u8>> {
        let mut s = self
            .state
            .lock()
            .map_err(|e| HostError::OperationFailed(e.to_string()))?;
        let mut next = if s.tcp_reply_queue.is_empty() {
            Vec::new()
        } else {
            s.tcp_reply_queue.remove(0)
        };
        next.truncate(max_bytes);
        Ok(next)
    }

    fn socket_tcp_close(&self, _ext_id: &str, _handle: &str) -> HostResult<()> {
        Ok(())
    }

    fn tz_query(
        &self,
        _ext_id: &str,
        action: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        Ok(json!({ "action": action, "params": params, "offset_secs": 32400 }))
    }

    fn service_call(
        &self,
        ext_id: &str,
        domain: ServiceDomain,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        let mut s = self
            .state
            .lock()
            .map_err(|e| HostError::OperationFailed(e.to_string()))?;
        s.service_calls
            .push((ext_id.to_owned(), domain, method.to_owned(), params.clone()));
        Ok(json!({
            "service": domain.as_str(),
            "method": method,
            "params": params,
        }))
    }
}

fn write_ext(root: &Path, folder: &str, manifest: &str, script: &str) {
    let dir = root.join(folder);
    std::fs::create_dir_all(&dir).expect("create extension dir");
    std::fs::write(dir.join("manifest.toml"), manifest).expect("write manifest.toml");
    std::fs::write(dir.join("init.luau"), script).expect("write init.luau");
}

// ============================================================================
// 1. Manifest & settings_schema Parsing Tests
// ============================================================================

#[test]
fn manifest_parses_all_kinds_capabilities_defaults_and_settings_schema() {
    let toml_src = r#"
id = "omarchy.elsewhen"
name = "World Clock & Globe"
version = "1.2.0"
description = "World clock with 3D globe and astronomical daylight strip"
kinds = ["bar-widget", "panel", "overlay"]
capabilities = [
    "hyprland", "tray", "mpris", "network", "upower", "power_profiles",
    "pipewire", "notifications", "idle", "fcitx5", "launcher", "http", "process",
    "fs", "socket.tcp", "socket.unix", "clipboard", "tz", "ipc", "timer", "ui"
]

[defaults]
hour24 = true
refreshMinutes = 20
units = "metric"

[[settings_schema]]
key = "hour24"
label = "24-hour clock"
description = "Display time in 24-hour format"
section = "Display"
type = "bool"

[[settings_schema]]
key = "refreshMinutes"
label = "Refresh interval"
section = "Network"
type = "int"
min = 5
max = 120
step = 5
unit = "min"

[[settings_schema]]
key = "globeSpeed"
label = "Globe spin speed"
type = "float"
min = 0.25
max = 4.0
step = 0.25
unit = "x"

[[settings_schema]]
key = "units"
label = "Temperature units"
type = "enum"
options = [
    { value = "metric", label = "Metric (°C)" },
    { value = "imperial", label = "Imperial (°F)", description = "Fahrenheit" },
]

[[settings_schema]]
key = "apiKey"
label = "API token"
type = "string"
placeholder = "Optional token"
secret = true

[[settings_schema]]
key = "pinned"
label = "Pinned items"
type = "string_list"

[[settings_schema]]
key = "cities"
label = "Cities"
section = "Locations"
type = "object_list"
item_fields = [
    { key = "name", label = "City", type = "string", placeholder = "Tokyo" },
    { key = "tz", label = "Timezone", type = "string", placeholder = "Asia/Tokyo" },
]
"#;

    let manifest = ExtensionManifest::from_toml_str(toml_src, Path::new("manifest.toml"))
        .expect("manifest should parse cleanly");

    assert_eq!(manifest.id, "omarchy.elsewhen");
    assert_eq!(manifest.entry, "init.luau");
    assert_eq!(
        manifest.kinds,
        vec![
            ExtensionKind::BarWidget,
            ExtensionKind::Panel,
            ExtensionKind::Overlay
        ]
    );
    assert_eq!(manifest.capabilities.len(), 21);
    assert!(manifest.has_capability(Capability::SocketTcp));
    assert!(manifest.has_capability(Capability::PowerProfiles));
    assert_eq!(manifest.defaults.get("hour24"), Some(&json!(true)));
    assert_eq!(manifest.settings_schema.len(), 7);

    assert_eq!(manifest.settings_schema[0].kind, SettingFieldKind::Bool);
    assert_eq!(
        manifest.settings_schema[1].kind,
        SettingFieldKind::Int {
            min: Some(5),
            max: Some(120),
            step: Some(5),
            unit: Some("min".to_owned()),
        }
    );
    assert_eq!(
        manifest.settings_schema[2].kind,
        SettingFieldKind::Float {
            min: Some(0.25),
            max: Some(4.0),
            step: Some(0.25),
            unit: Some("x".to_owned()),
        }
    );
    assert_eq!(
        manifest.settings_schema[3].kind,
        SettingFieldKind::Enum {
            options: vec![
                EnumOption {
                    value: "metric".to_owned(),
                    label: "Metric (°C)".to_owned(),
                    description: None,
                },
                EnumOption {
                    value: "imperial".to_owned(),
                    label: "Imperial (°F)".to_owned(),
                    description: Some("Fahrenheit".to_owned()),
                },
            ],
        }
    );
    assert_eq!(
        manifest.settings_schema[4].kind,
        SettingFieldKind::String {
            placeholder: Some("Optional token".to_owned()),
            secret: true,
        }
    );
    assert_eq!(
        manifest.settings_schema[5].kind,
        SettingFieldKind::StringList
    );
    match &manifest.settings_schema[6].kind {
        SettingFieldKind::ObjectList { item_fields } => {
            assert_eq!(item_fields.len(), 2);
            assert_eq!(item_fields[0].key, "name");
            assert_eq!(item_fields[1].key, "tz");
        }
        other => panic!("expected ObjectList, got {other:?}"),
    }

    // Verify full JSON round-trip compatibility for WI-08 bridge serialization
    let serialized = serde_json::to_string(&manifest).expect("serialize manifest to JSON");
    let roundtrip: ExtensionManifest =
        serde_json::from_str(&serialized).expect("deserialize manifest from JSON");
    assert_eq!(roundtrip, manifest);
}

#[test]
fn manifest_validation_rejects_path_escape_and_duplicate_schema_keys() {
    let bad_entry = r#"
id = "bad.entry"
name = "Bad"
version = "0.1.0"
entry = "../escape.luau"
"#;
    assert!(matches!(
        ExtensionManifest::from_toml_str(bad_entry, Path::new("manifest.toml")),
        Err(LuauError::ManifestValidation { .. })
    ));

    let dup_key = r#"
id = "bad.dup"
name = "Dup"
version = "0.1.0"
[[settings_schema]]
key = "x"
label = "One"
type = "bool"
[[settings_schema]]
key = "x"
label = "Two"
type = "bool"
"#;
    assert!(matches!(
        ExtensionManifest::from_toml_str(dup_key, Path::new("manifest.toml")),
        Err(LuauError::ManifestValidation { .. })
    ));
}

// ============================================================================
// 2. Discovery & User-Over-Bundled Precedence
// ============================================================================

#[test]
fn discovery_user_extension_overrides_bundled_by_id() {
    let bundled = TempDir::new().expect("bundled tmpdir");
    let user = TempDir::new().expect("user tmpdir");

    write_ext(
        bundled.path(),
        "clock",
        r#"
id = "omarchy.clock"
name = "Bundled Clock"
version = "1.0.0"
kinds = ["bar-widget"]
"#,
        r#"
local M = {}
function M.render_bar(_state, _ctx)
    return ui.text("bundled")
end
return M
"#,
    );

    write_ext(
        user.path(),
        "my-custom-clock-dir",
        r#"
id = "omarchy.clock"
name = "User Clock Override"
version = "2.0.0"
kinds = ["bar-widget"]
"#,
        r#"
local M = {}
function M.render_bar(_state, _ctx)
    return ui.text("user-override")
end
return M
"#,
    );

    let mut mgr = ExtensionManager::with_dirs(
        Arc::new(NoopHostBridge),
        Some(bundled.path().to_path_buf()),
        Some(user.path().to_path_buf()),
    );
    let errs = mgr.discover_and_load();
    assert!(errs.is_empty(), "unexpected load errors: {errs:?}");
    assert_eq!(
        mgr.extension_source("omarchy.clock"),
        Some(ManifestSource::User)
    );
    assert_eq!(
        mgr.extension_manifest("omarchy.clock")
            .map(|m| m.version.as_str()),
        Some("2.0.0")
    );

    let node = mgr.render_bar("omarchy.clock", &MonitorCtx::default());
    match node {
        Some(ViewNode::Text { text, .. }) => assert_eq!(text, "user-override"),
        other => panic!("expected Text('user-override'), got {other:?}"),
    }
}

// ============================================================================
// 3. Declarative ViewNode IR (Bar, Panel, Overlay, Canvas) & Caching
// ============================================================================

#[test]
fn renders_bar_panel_overlay_and_canvas_view_nodes_with_caching() {
    let tmp = TempDir::new().expect("tmpdir");
    write_ext(
        tmp.path(),
        "showcase",
        r#"
id = "test.showcase"
name = "Showcase"
version = "0.1.0"
kinds = ["bar-widget", "panel", "overlay"]
capabilities = ["ui"]
[defaults]
brightness = 75
"#,
        r##"
local M = {}

function M.init(ctx)
    return {
        brightness = ctx.config.brightness,
        clicks = 0,
        render_calls = 0,
    }
end

function M.render_bar(state, mon)
    state.render_calls += 1
    return ui.row({ gap = 4, key = "bar-root" }, {
        ui.bar_icon_button({
            glyph = "\u{e900}",
            font_family = "omarchy",
            slot = "icon",
            active = mon.panel_open,
            opacity = 0.9,
            color = "accent",
            tooltip = "Clicks: " .. tostring(state.clicks),
            on_press = "inc",
            on_secondary_press = ui.action("set_brightness", { value = 100 }),
        }),
        ui.dot({ diameter = 8, fill = "#7aa2f7", border_color = "#ffffff", border_width = 1.5 }),
    })
end

function M.render_panel(state, _panel_ctx)
    local px = buffer.create(4)
    buffer.writeu8(px, 0, 255)
    buffer.writeu8(px, 1, 128)
    buffer.writeu8(px, 2, 64)
    buffer.writeu8(px, 3, 255)

    return ui.col({ gap = 8, padding = { v = 12, h = 14 } }, {
        ui.panel_hero({
            icon = "󰍹",
            title = "Display",
            subtitle = "1920x1080",
            trailing = ui.toggle({ label = "HDR", checked = true, on_change = "toggle_hdr" }),
        }),
        ui.slider({
            label = "Brightness",
            min = 0,
            max = 100,
            step = 5,
            value = state.brightness,
            unit = "%",
            ticks = { 0, 50, { value = 100, label = "Max" } },
            on_change = "bright_change",
            on_commit = "bright_commit",
        }),
        ui.text_field({
            value = "hello",
            placeholder = "Search...",
            secret = false,
            on_change = "search",
            on_submit = "submit",
        }),
        ui.progress({ fraction = 0.65, tick = 0.8, pulsing = true }),
        ui.canvas({
            width = 200,
            height = 100,
            ops = {
                ui.draw.rect({ x = 2, y = 4, width = 40, height = 20, fill = "accent", radius = 2 }),
                ui.draw.circle({ cx = 50, cy = 50, radius = 12, stroke = "#ffffff", stroke_width = 1.5 }),
                ui.draw.arc({ cx = 100, cy = 50, radius = 20, start_angle = 0, end_angle = 3.14, stroke = "accent" }),
                ui.draw.line({ x1 = 0, y1 = 0, x2 = 200, y2 = 100, stroke = "bar.fg" }),
                ui.draw.polyline({ points = { { 1, 2 }, { x = 3, y = 4 } }, stroke = "accent", closed = true }),
                ui.draw.polygon({ points = { { 0, 0 }, { 10, 0 }, { 5, 10 } }, fill = "#ff0000" }),
                ui.draw.text({ x = 10, y = 90, text = "24h", color = "bar.fg", font_size = 11 }),
                ui.draw.pixels({ x = 0, y = 0, width = 1, height = 1, rgba = px }),
            },
        }),
    })
end

function M.render_overlay(_state, _ctx)
    return ui.box({ hit_region = true, key = "hud" }, {
        ui.text("SUPER+SPACE", { font_weight = "bold" }),
    })
end

function M.on_action(state, action_id, payload)
    if action_id == "inc" then
        state.clicks += 1
    elseif action_id == "set_brightness" then
        state.brightness = payload.value
    end
end

return M
"##,
    );

    let host = MockHostBridge::new();
    let mut mgr = ExtensionManager::with_dirs(host, Some(tmp.path().to_path_buf()), None);
    assert!(mgr.discover_and_load().is_empty());

    let mon = MonitorCtx::default();
    let bar1 = mgr.render_bar("test.showcase", &mon).expect("bar view");
    let bar2 = mgr
        .render_bar("test.showcase", &mon)
        .expect("cached bar view");
    assert_eq!(bar1, bar2);

    // Second call must hit the cache with zero Luau re-entry
    let diag = mgr
        .extension_diagnostics("test.showcase")
        .expect("diagnostics");
    assert_eq!(diag.bar_renders, 1);
    assert_eq!(diag.bar_cache_hits, 1);

    // Inspect lowered BarIconButton & ActionBinding
    match &bar1 {
        ViewNode::Row { children, .. } => {
            assert_eq!(children.len(), 2);
            match &children[0] {
                ViewNode::BarIconButton {
                    props,
                    glyph,
                    font_family,
                    slot,
                    active,
                    ..
                } => {
                    assert_eq!(glyph.as_deref(), Some("\u{e900}"));
                    assert_eq!(font_family.as_deref(), Some("omarchy"));
                    assert_eq!(*slot, BarSlotKind::Icon);
                    assert!(!active);
                    assert_eq!(props.events.tooltip.as_deref(), Some("Clicks: 0"));
                    assert_eq!(props.events.on_press, Some(ActionRef::new("inc")));
                    assert_eq!(
                        props.events.on_secondary_press,
                        Some(ActionRef::with_payload(
                            "set_brightness",
                            json!({ "value": 100 })
                        ))
                    );
                }
                other => panic!("expected BarIconButton, got {other:?}"),
            }
        }
        other => panic!("expected Row, got {other:?}"),
    }

    // Action invalidates cache and updates rendered tooltip
    mgr.on_action("test.showcase", "inc", json!(null))
        .expect("on_action inc");
    let bar3 = mgr
        .render_bar("test.showcase", &mon)
        .expect("re-rendered bar");
    assert_ne!(bar1, bar3);
    assert_eq!(
        mgr.extension_diagnostics("test.showcase")
            .map(|d| d.bar_renders),
        Some(2)
    );

    // Panel + all 8 CanvasOp variants
    let panel = mgr
        .render_panel("test.showcase", &PanelCtx::default())
        .expect("panel view");
    match panel {
        ViewNode::Col { children, .. } => {
            assert_eq!(children.len(), 5);
            match &children[4] {
                ViewNode::Canvas {
                    width, height, ops, ..
                } => {
                    assert_eq!(*width, 200.0);
                    assert_eq!(*height, 100.0);
                    assert_eq!(ops.len(), 8);
                    assert!(matches!(ops[0], CanvasOp::Rect { .. }));
                    assert!(matches!(ops[1], CanvasOp::Circle { .. }));
                    assert!(matches!(ops[2], CanvasOp::Arc { .. }));
                    assert!(matches!(ops[3], CanvasOp::Line { .. }));
                    assert_eq!(
                        ops[4],
                        CanvasOp::Polyline {
                            points: vec![
                                CanvasPoint { x: 1.0, y: 2.0 },
                                CanvasPoint { x: 3.0, y: 4.0 }
                            ],
                            stroke: "accent".to_owned(),
                            stroke_width: None,
                            closed: true,
                        }
                    );
                    assert!(matches!(ops[5], CanvasOp::Polygon { .. }));
                    assert!(matches!(ops[6], CanvasOp::Text { .. }));
                    assert_eq!(
                        ops[7],
                        CanvasOp::Pixels {
                            x: 0.0,
                            y: 0.0,
                            width: 1,
                            height: 1,
                            draw_width: None,
                            draw_height: None,
                            rgba: vec![255, 128, 64, 255],
                        }
                    );
                }
                other => panic!("expected Canvas, got {other:?}"),
            }
        }
        other => panic!("expected Col, got {other:?}"),
    }

    // Overlay with hit_region
    let overlay = mgr
        .render_overlay("test.showcase", &OverlayCtx::default())
        .expect("overlay view");
    match overlay {
        ViewNode::Box { props, .. } => assert!(props.events.hit_region),
        other => panic!("expected Box overlay, got {other:?}"),
    }
}

// ============================================================================
// 4. Events, IPC, Config Changes & HostBridge Routing
// ============================================================================

#[test]
fn event_topic_scoping_ipc_and_config_changed_roundtrip() {
    let tmp = TempDir::new().expect("tmpdir");
    write_ext(
        tmp.path(),
        "clock",
        r#"
id = "omarchy.clock"
name = "Clock"
version = "1.0.0"
kinds = ["bar-widget"]
capabilities = ["ipc", "timer", "ui", "hyprland"]
[defaults]
format = "HH:mm"
"#,
        r#"
local M = {}

function M.init(ctx)
    local state = {
        format = ctx.config.format,
        ticks = 0,
        last_ws = 0,
    }
    shell.timer.wall_clock(60000, "clock.minute", function(payload)
        state.ticks += (payload.delta or 1)
    end)
    shell.hyprland.on_event("workspaces", function(payload)
        state.last_ws = payload.active
    end)
    shell.ipc.register("omarchy.clock", function(action, args)
        if action == "status" then
            return { format = state.format, ticks = state.ticks, ws = state.last_ws }
        elseif action == "set_format" then
            state.format = args[1]
            shell.config.update_self({ format = state.format })
            return { ok = true }
        end
        return { error = "unknown" }
    end)
    return state
end

function M.on_action(_state, action_id, _payload)
    if action_id == "toggle" then
        shell.ui.toggle_panel("calendar", "DP-1")
        shell.ui.set_input_mode("regions")
        shell.hyprland.dispatch("workspace", "2")
    end
end

function M.on_config_changed(state, new_config)
    state.format = new_config.format
end

function M.render_bar(state, _ctx)
    return ui.text(state.format .. ":" .. tostring(state.ticks) .. ":" .. tostring(state.last_ws))
end

return M
"#,
    );

    write_ext(
        tmp.path(),
        "quiet",
        r#"
id = "test.quiet"
name = "Quiet"
version = "1.0.0"
kinds = ["bar-widget"]
"#,
        r#"
local M = {}
function M.render_bar(_state, _ctx)
    return ui.text("quiet")
end
return M
"#,
    );

    let host = MockHostBridge::new();
    host.set_config("omarchy.clock", json!({ "format": "dddd HH:mm" }));

    let mut mgr = ExtensionManager::with_dirs(host.clone(), Some(tmp.path().to_path_buf()), None);
    assert!(mgr.discover_and_load().is_empty());

    // Event fan-out notifies only subscribed extension (`omarchy.clock`), NOT `test.quiet`
    let notified = mgr.on_event("clock.minute", json!({ "delta": 2 }));
    assert_eq!(notified, vec!["omarchy.clock".to_owned()]);

    let notified_ws = mgr.on_event("hyprland.workspaces", json!({ "active": 4 }));
    assert_eq!(notified_ws, vec!["omarchy.clock".to_owned()]);

    // IPC call round-trip
    let status = mgr
        .on_ipc("omarchy.clock", "status", vec![])
        .expect("ipc status");
    assert_eq!(
        status,
        json!({ "format": "dddd HH:mm", "ticks": 2, "ws": 4 })
    );

    mgr.on_ipc("omarchy.clock", "set_format", vec![json!("HH:mm:ss")])
        .expect("ipc set_format");
    assert_eq!(
        host.config_get("omarchy.clock").expect("updated config"),
        json!({ "format": "HH:mm:ss" })
    );

    // Config change callback
    mgr.on_config_changed("omarchy.clock", json!({ "format": "ISO" }))
        .expect("on_config_changed");
    match mgr.render_bar("omarchy.clock", &MonitorCtx::default()) {
        Some(ViewNode::Text { text, .. }) => assert_eq!(text, "ISO:2:4"),
        other => panic!("unexpected bar node: {other:?}"),
    }

    // UI + Hyprland host calls via on_action
    mgr.on_action("omarchy.clock", "toggle", json!(null))
        .expect("on_action toggle");
    assert_eq!(
        host.ui_commands(),
        vec![
            (
                "omarchy.clock".to_owned(),
                UiCommand::TogglePanel {
                    panel_id: Some("calendar".to_owned()),
                    monitor: Some("DP-1".to_owned()),
                }
            ),
            (
                "omarchy.clock".to_owned(),
                UiCommand::SetInputMode {
                    mode: OverlayInputMode::Regions,
                }
            ),
        ]
    );
    let calls = host.service_calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].1, ServiceDomain::Hyprland);
    assert_eq!(calls[0].2, "dispatch");
}

// ============================================================================
// 5. Capability Enforcement
// ============================================================================

#[test]
fn capability_checks_block_undeclared_host_apis() {
    let tmp = TempDir::new().expect("tmpdir");
    write_ext(
        tmp.path(),
        "restricted",
        r#"
id = "test.restricted"
name = "Restricted"
version = "0.1.0"
kinds = ["bar-widget"]
capabilities = []
"#,
        r#"
local M = {}

function M.on_action(_state, action_id, _payload)
    if action_id == "try_http" then
        shell.http.get("https://example.com")
    elseif action_id == "try_tcp" then
        shell.socket.tcp.connect("127.0.0.1", 6742)
    elseif action_id == "try_hypr" then
        shell.hyprland.workspaces()
    elseif action_id == "try_clip" then
        shell.clipboard.copy("secret")
    end
end

function M.render_bar(_state, _ctx)
    return ui.text("ok")
end

return M
"#,
    );

    for (action, expected_cap) in [
        ("try_http", "http"),
        ("try_tcp", "socket.tcp"),
        ("try_hypr", "hyprland"),
        ("try_clip", "clipboard"),
    ] {
        let host = MockHostBridge::new();
        let mut mgr = ExtensionManager::with_dirs(host, Some(tmp.path().to_path_buf()), None);
        assert!(mgr.discover_and_load().is_empty());

        let err = mgr
            .on_action("test.restricted", action, json!(null))
            .expect_err("undeclared capability must fail");
        let msg = err.to_string();
        assert!(
            msg.contains("missing required capability") && msg.contains(expected_cap),
            "expected capability error mentioning '{expected_cap}', got: {msg}"
        );
    }
}

// ============================================================================
// 6. Sandboxed `require` & Path Traversal Prevention
// ============================================================================

#[test]
fn sandboxed_require_loads_local_modules_and_blocks_escape() {
    let tmp = TempDir::new().expect("tmpdir");
    // Write a sensitive file outside the extension dir
    std::fs::write(
        tmp.path().join("secret.luau"),
        "return { secret = 'leaked' }",
    )
    .expect("write outside file");

    let ext_dir = tmp.path().join("modtest");
    std::fs::create_dir_all(ext_dir.join("sub")).expect("create sub dir");
    std::fs::write(
        ext_dir.join("manifest.toml"),
        r#"
id = "test.require"
name = "Require Sandbox"
version = "0.1.0"
kinds = ["bar-widget"]
"#,
    )
    .expect("write manifest");
    std::fs::write(
        ext_dir.join("sub").join("helper.luau"),
        "return { greet = function(n) return 'hi ' .. n end }",
    )
    .expect("write helper");
    std::fs::write(
        ext_dir.join("init.luau"),
        r#"
local helper = require("sub.helper")
local M = {}

function M.render_bar(_state, _ctx)
    return ui.text(helper.greet("luau"))
end

function M.on_action(_state, action_id, _payload)
    if action_id == "escape" then
        require("../secret")
    elseif action_id == "abs" then
        require("/etc/passwd")
    elseif action_id == "tamper_stdlib" then
        string.evil = function() end
    end
end

return M
"#,
    )
    .expect("write init.luau");

    let mut mgr = ExtensionManager::new(Arc::new(NoopHostBridge));
    mgr.load_extension_dir(&ext_dir, ManifestSource::Bundled)
        .expect("load modtest");

    match mgr.render_bar("test.require", &MonitorCtx::default()) {
        Some(ViewNode::Text { text, .. }) => assert_eq!(text, "hi luau"),
        other => panic!("expected Text('hi luau'), got {other:?}"),
    }

    for action in ["escape", "abs", "tamper_stdlib"] {
        let mut mgr2 = ExtensionManager::new(Arc::new(NoopHostBridge));
        mgr2.load_extension_dir(&ext_dir, ManifestSource::Bundled)
            .expect("load modtest");
        let err = mgr2
            .on_action("test.require", action, json!(null))
            .expect_err("sandbox violation must fail");
        assert!(
            matches!(err, LuauError::Runtime { .. }),
            "expected Runtime error for {action}, got {err:?}"
        );
    }
}

// ============================================================================
// 7. Native Luau `buffer` Binary TCP Framing Test (OpenRGB SDK Protocol Style)
// ============================================================================

#[test]
fn native_luau_buffer_binary_tcp_framing_roundtrip() {
    let tmp = TempDir::new().expect("tmpdir");
    write_ext(
        tmp.path(),
        "omargb",
        r#"
id = "io.github.ilkaydnc.omargb"
name = "OmaRGB"
version = "0.1.0"
kinds = ["bar-widget"]
capabilities = ["socket.tcp"]
"#,
        r#"
local M = {}

function M.init(_ctx)
    local conn = shell.socket.tcp.connect("127.0.0.1", 6742, { nodelay = true })

    -- Build a 20-byte OpenRGB SDK packet using native Luau `buffer`
    -- Header: "ORGB" (4B) | device_idx u32 LE | pkt_id u32 LE (40 = REQUEST_PROTOCOL_VERSION) | data_len u32 LE (4)
    -- Payload: client_protocol_version u32 LE (4)
    local pkt = buffer.create(20)
    buffer.writestring(pkt, 0, "ORGB")
    buffer.writeu32(pkt, 4, 0)
    buffer.writeu32(pkt, 8, 40)
    buffer.writeu32(pkt, 12, 4)
    buffer.writeu32(pkt, 16, 4)

    local sent = shell.socket.tcp.send_bytes(conn, pkt)

    -- Also verify string payloads work cleanly on send_bytes
    shell.socket.tcp.send_bytes(conn, "PING")

    -- Read binary server reply as a native Luau `buffer` and decode with buffer.read*
    local reply = shell.socket.tcp.recv_bytes(conn, 20)
    local magic = buffer.readstring(reply, 0, 4)
    local pkt_id = buffer.readu32(reply, 8)
    local server_ver = buffer.readu32(reply, 16)

    shell.socket.tcp.close(conn)

    return {
        sent = sent,
        magic = magic,
        pkt_id = pkt_id,
        server_ver = server_ver,
    }
end

function M.render_bar(state, _ctx)
    return ui.text(string.format("%s:v%d:id%d:sent%d", state.magic, state.server_ver, state.pkt_id, state.sent))
end

return M
"#,
    );

    let host = MockHostBridge::new();

    // Queue a 20-byte OpenRGB reply: "ORGB", dev=0, pkt_id=40, len=4, server_version=4
    let mut server_reply = Vec::with_capacity(20);
    server_reply.extend_from_slice(b"ORGB");
    server_reply.extend_from_slice(&0u32.to_le_bytes());
    server_reply.extend_from_slice(&40u32.to_le_bytes());
    server_reply.extend_from_slice(&4u32.to_le_bytes());
    server_reply.extend_from_slice(&4u32.to_le_bytes());
    host.push_tcp_reply(server_reply);

    let mut mgr = ExtensionManager::with_dirs(host.clone(), Some(tmp.path().to_path_buf()), None);
    let errs = mgr.discover_and_load();
    assert!(errs.is_empty(), "unexpected errors: {errs:?}");

    // Verify exact raw bytes received by HostBridge from Luau `buffer` + `string`
    let sent = host.take_tcp_sent();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].0, "tcp://127.0.0.1:6742");
    let mut expected_pkt = Vec::with_capacity(20);
    expected_pkt.extend_from_slice(b"ORGB");
    expected_pkt.extend_from_slice(&0u32.to_le_bytes());
    expected_pkt.extend_from_slice(&40u32.to_le_bytes());
    expected_pkt.extend_from_slice(&4u32.to_le_bytes());
    expected_pkt.extend_from_slice(&4u32.to_le_bytes());
    assert_eq!(sent[0].1, expected_pkt);
    assert_eq!(sent[1].1, b"PING");

    // Verify Luau decoded the binary `buffer` reply accurately
    match mgr.render_bar("io.github.ilkaydnc.omargb", &MonitorCtx::default()) {
        Some(ViewNode::Text { text, .. }) => assert_eq!(text, "ORGB:v4:id40:sent20"),
        other => panic!("unexpected ViewNode: {other:?}"),
    }
}

// ============================================================================
// 8. Infinite-Loop 50ms Interrupt Budget Guard
// ============================================================================

#[test]
fn infinite_loop_aborts_cleanly_at_50ms_interrupt_budget() {
    let tmp = TempDir::new().expect("tmpdir");
    write_ext(
        tmp.path(),
        "looper",
        r#"
id = "test.looper"
name = "Infinite Looper"
version = "0.1.0"
kinds = ["bar-widget"]
"#,
        r#"
local M = {}

function M.on_action(_state, _action_id, _payload)
    local x = 0
    while true do
        x += 1
    end
end

function M.render_bar(_state, _ctx)
    return ui.text("alive")
end

return M
"#,
    );

    let mut mgr = ExtensionManager::with_dirs(
        Arc::new(NoopHostBridge),
        Some(tmp.path().to_path_buf()),
        None,
    )
    .with_interrupt_budget(Duration::from_millis(50));
    assert!(mgr.discover_and_load().is_empty());

    let started = Instant::now();
    let err = mgr
        .on_action("test.looper", "spin", json!(null))
        .expect_err("infinite loop must abort");
    let elapsed = started.elapsed();

    assert!(
        matches!(err, LuauError::InterruptTimeout { budget_ms: 50, .. }),
        "expected InterruptTimeout(50ms), got {err:?}"
    );
    assert!(
        elapsed < Duration::from_millis(500),
        "interrupt guard took too long: {elapsed:?}"
    );
    assert!(matches!(
        mgr.extension_status("test.looper"),
        Some(ExtensionStatus::Error { .. })
    ));

    // Subsequent render_bar returns isolated urgent error badge without hanging
    let badge = mgr
        .render_bar("test.looper", &MonitorCtx::default())
        .expect("error badge");
    match badge {
        ViewNode::BarIconButton { color, props, .. } => {
            assert_eq!(color.as_deref(), Some("urgent"));
            assert!(
                props
                    .events
                    .tooltip
                    .as_deref()
                    .is_some_and(|t| t.contains("test.looper"))
            );
        }
        other => panic!("expected urgent BarIconButton error badge, got {other:?}"),
    }
}

// ============================================================================
// 9. Runtime Error Isolation Between Extensions
// ============================================================================

#[test]
fn runtime_error_in_one_extension_does_not_affect_siblings() {
    let tmp = TempDir::new().expect("tmpdir");
    write_ext(
        tmp.path(),
        "broken",
        r#"
id = "test.broken"
name = "Broken"
version = "0.1.0"
kinds = ["bar-widget"]
"#,
        r#"
local M = {}
function M.render_bar(_state, _ctx)
    error("kaboom in render_bar")
end
return M
"#,
    );
    write_ext(
        tmp.path(),
        "healthy",
        r#"
id = "test.healthy"
name = "Healthy"
version = "0.1.0"
kinds = ["bar-widget"]
"#,
        r#"
local M = {}
function M.render_bar(_state, _ctx)
    return ui.text("all-good")
end
return M
"#,
    );

    let mut mgr = ExtensionManager::with_dirs(
        Arc::new(NoopHostBridge),
        Some(tmp.path().to_path_buf()),
        None,
    );
    assert!(mgr.discover_and_load().is_empty());

    let broken_node = mgr
        .render_bar("test.broken", &MonitorCtx::default())
        .expect("error badge");
    assert!(matches!(
        broken_node,
        ViewNode::BarIconButton {
            color: Some(ref c),
            ..
        } if c == "urgent"
    ));
    match mgr.extension_status("test.broken") {
        Some(ExtensionStatus::Error { message, .. }) => {
            assert!(message.contains("kaboom in render_bar"), "msg: {message}");
        }
        other => panic!("expected Error status, got {other:?}"),
    }

    // Sibling remains completely healthy
    assert_eq!(
        mgr.extension_status("test.healthy"),
        Some(&ExtensionStatus::Active)
    );
    match mgr.render_bar("test.healthy", &MonitorCtx::default()) {
        Some(ViewNode::Text { text, .. }) => assert_eq!(text, "all-good"),
        other => panic!("expected healthy Text('all-good'), got {other:?}"),
    }
}

// ============================================================================
// 10. Live Hot-Reload via `ExtensionWatcher` (`inotify`)
// ============================================================================

#[test]
fn live_hot_reload_watches_luau_edits_and_recovers_from_errors() {
    let tmp = TempDir::new().expect("tmpdir");
    write_ext(
        tmp.path(),
        "hot",
        r#"
id = "test.hot"
name = "Hot Reload"
version = "0.1.0"
kinds = ["bar-widget"]
"#,
        r#"
local M = {}
function M.render_bar(_state, _ctx)
    return ui.text("v1")
end
return M
"#,
    );

    let mut mgr = ExtensionManager::with_dirs(
        Arc::new(NoopHostBridge),
        Some(tmp.path().to_path_buf()),
        None,
    );
    assert!(mgr.discover_and_load().is_empty());
    assert_eq!(
        mgr.render_bar("test.hot", &MonitorCtx::default()),
        Some(ViewNode::Text {
            props: Default::default(),
            text: "v1".to_owned(),
            align: Default::default(),
        })
    );

    let watcher = ExtensionWatcher::new([tmp.path().to_path_buf()]).expect("start watcher");

    // Edit init.luau to v2
    let script_path = tmp.path().join("hot").join("init.luau");
    std::fs::write(
        &script_path,
        r#"
local M = {}
function M.render_bar(_state, _ctx)
    return ui.text("v2")
end
return M
"#,
    )
    .expect("overwrite init.luau");

    let ev = watcher
        .recv_timeout(Duration::from_secs(3))
        .expect("inotify reload event");
    assert_eq!(ev.extension_id.as_deref(), Some("test.hot"));

    // Drain any follow-up close-write event and reload
    let _ = watcher.drain_events();
    mgr.reload_extension("test.hot").expect("reload v2");
    match mgr.render_bar("test.hot", &MonitorCtx::default()) {
        Some(ViewNode::Text { text, .. }) => assert_eq!(text, "v2"),
        other => panic!("expected v2, got {other:?}"),
    }

    // Introduce a syntax error, reload -> isolated Error status
    std::fs::write(&script_path, "local M = { broken syntax !!!").expect("write broken script");
    assert!(mgr.reload_extension("test.hot").is_err());
    assert!(matches!(
        mgr.extension_status("test.hot"),
        Some(ExtensionStatus::Error { .. })
    ));

    // Fix script and apply via watcher.apply_pending_reloads -> recovers to Active
    let _ = watcher.drain_events();
    std::fs::write(
        &script_path,
        r#"
local M = {}
function M.render_bar(_state, _ctx)
    return ui.text("v3-recovered")
end
return M
"#,
    )
    .expect("write recovered script");

    // Wait briefly for inotify delivery then apply_pending_reloads
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut applied = Vec::new();
    while Instant::now() < deadline {
        applied = watcher.apply_pending_reloads(&mut mgr);
        if !applied.is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        applied
            .iter()
            .any(|r| matches!(r, Ok(id) if id == "test.hot")),
        "expected apply_pending_reloads to reload test.hot, got {applied:?}"
    );
    assert_eq!(
        mgr.extension_status("test.hot"),
        Some(&ExtensionStatus::Active)
    );
    match mgr.render_bar("test.hot", &MonitorCtx::default()) {
        Some(ViewNode::Text { text, .. }) => assert_eq!(text, "v3-recovered"),
        other => panic!("expected v3-recovered, got {other:?}"),
    }
    assert!(
        mgr.extension_diagnostics("test.hot")
            .is_some_and(|d| d.reloads >= 2)
    );
}

// ============================================================================
// 11. All Remaining ViewNode Primitives, Lowering Errors & All Host Domains
// ============================================================================

#[test]
fn lowers_all_panel_controls_and_reports_helpful_lowering_errors() {
    let tmp = TempDir::new().expect("tmpdir");
    write_ext(
        tmp.path(),
        "controls",
        r#"
id = "test.controls"
name = "Controls"
version = "0.1.0"
kinds = ["panel"]
"#,
        r#"
local M = {}

function M.render_panel(_state, _ctx)
    return ui.scroll({ axis = "vertical", max_height = 420 }, {
        ui.grid({ columns = 2, row_gap = 6, col_gap = 8 }, {
            ui.section_header({ title = "General", trailing = ui.button({ label = "Reset", variant = "ghost", on_press = "reset" }) }),
            ui.separator({ vertical = false }),
            ui.dropdown({
                label = "Mode",
                selected = "auto",
                options = { "auto", { value = "manual", label = "Manual" } },
                on_change = "mode_changed",
            }),
            ui.segmented({
                selected = "all",
                options = { { value = "all", label = "All" }, { value = "bind", label = "Bindings" } },
                on_change = "seg_changed",
            }),
            ui.number_field({ label = "Linger", value = 1.5, min = 0, max = 10, step = 0.5, unit = "s", on_commit = "linger" }),
            ui.menu_row({ label = "Pin to bar", icon = "󰐃", checked = true, has_submenu = false, on_press = "pin" }),
            ui.marquee({ text = "Lunares · Atmolifter", max_width = 180, paused = false }),
            ui.image({ source = "/tmp/cover.png", width = 64, height = 64, symbolic_tint = true, fit = "cover" }),
            ui.icon({ name = "wifi", size = 14, color = "accent" }),
            ui.stack({}, { ui.spacer(1) }),
        }),
    })
end

return M
"#,
    );

    write_ext(
        tmp.path(),
        "bad_view",
        r#"
id = "test.bad_view"
name = "Bad View"
version = "0.1.0"
kinds = ["bar-widget"]
"#,
        r#"
local M = {}
function M.render_bar(_state, _ctx)
    return ui.slider({ min = 100, max = 10, value = 50 })
end
return M
"#,
    );

    let mut mgr = ExtensionManager::with_dirs(
        Arc::new(NoopHostBridge),
        Some(tmp.path().to_path_buf()),
        None,
    );
    assert!(mgr.discover_and_load().is_empty());

    let panel = mgr
        .render_panel("test.controls", &PanelCtx::default())
        .expect("controls panel");
    // Verify JSON serialization round-trip of full ViewNode tree
    let encoded = serde_json::to_string(&panel).expect("serialize ViewNode");
    let decoded: ViewNode = serde_json::from_str(&encoded).expect("deserialize ViewNode");
    assert_eq!(decoded, panel);

    // Invalid ViewNode lowering isolates into Error status with descriptive message
    let bad = mgr
        .render_bar("test.bad_view", &MonitorCtx::default())
        .expect("fallback error badge");
    assert!(matches!(bad, ViewNode::BarIconButton { .. }));
    match mgr.extension_status("test.bad_view") {
        Some(ExtensionStatus::Error { message, .. }) => {
            assert!(
                message.contains("root.slider")
                    && message.contains("min (100) must be <= max (10)"),
                "expected helpful lowering error, got: {message}"
            );
        }
        other => panic!("expected Error status, got {other:?}"),
    }
}

#[test]
fn exercises_all_host_service_domains_and_utilities() {
    let tmp = TempDir::new().expect("tmpdir");
    write_ext(
        tmp.path(),
        "all_caps",
        r#"
id = "test.all_caps"
name = "All Capabilities"
version = "0.1.0"
kinds = ["bar-widget"]
capabilities = [
    "hyprland", "launcher", "notifications", "tray", "mpris", "network",
    "upower", "power_profiles", "pipewire", "idle", "fcitx5",
    "http", "process", "fs", "clipboard", "tz", "ui"
]
"#,
        r#"
local M = {}

function M.init(_ctx)
    shell.fs.write_atomic("/tmp/demo.txt", "hello-fs")
    local exists = shell.fs.exists("/tmp/demo.txt")
    local content = shell.fs.read("/tmp/demo.txt")
    local xdg = shell.fs.xdg_paths()
    local proc = shell.process.run("echo", { "ok" })
    local http = shell.http.get("https://geo.omarchy.org/")
    local cached = shell.http.download_cached("https://example.com/a.png", 600)
    local tz = shell.tz.offset({ zone = "Asia/Tokyo" })
    shell.clipboard.copy("copied")

    shell.launcher.toggle("root")
    shell.tray.items()
    shell.mpris.play_pause()
    shell.network.status()
    shell.upower.state()
    shell.power_profiles.active()
    shell.pipewire.nodes()
    shell.idle.toggle()
    shell.fcitx5.cycle()

    return {
        summary = string.format(
            "%s:%s:%s:%d:%d:%d:%s",
            tostring(exists),
            content,
            xdg.home,
            proc.exit_code,
            http.status,
            tz.offset_secs,
            cached
        ),
    }
end

function M.render_bar(state, _ctx)
    return ui.text(state.summary)
end

return M
"#,
    );

    let host = MockHostBridge::new();
    let mut mgr = ExtensionManager::with_dirs(host.clone(), Some(tmp.path().to_path_buf()), None);
    let errs = mgr.discover_and_load();
    assert!(errs.is_empty(), "unexpected errors: {errs:?}");

    match mgr.render_bar("test.all_caps", &MonitorCtx::default()) {
        Some(ViewNode::Text { text, .. }) => {
            assert!(text.starts_with("true:hello-fs:/home/tester:0:200:32400:/tmp/cache/"));
        }
        other => panic!("unexpected ViewNode: {other:?}"),
    }

    let domains: Vec<ServiceDomain> = host
        .service_calls()
        .into_iter()
        .map(|(_, d, _, _)| d)
        .collect();
    assert_eq!(
        domains,
        vec![
            ServiceDomain::Launcher,
            ServiceDomain::Tray,
            ServiceDomain::Mpris,
            ServiceDomain::Network,
            ServiceDomain::UPower,
            ServiceDomain::PowerProfiles,
            ServiceDomain::PipeWire,
            ServiceDomain::Idle,
            ServiceDomain::Fcitx5,
        ]
    );
}

// ============================================================================
// 12. Review Hardening Regression Tests
// ============================================================================

#[test]
fn lowering_uses_raw_get_and_ignores_metatable_index_traps() {
    let tmp = TempDir::new().expect("tmpdir");
    write_ext(
        tmp.path(),
        "meta_trap",
        r#"
id = "test.meta_trap"
name = "Meta Trap"
version = "0.1.0"
kinds = ["bar-widget"]
"#,
        r#"
local M = {}

function M.render_bar(_state, _ctx)
    local t = { __node = "text", text = "safe-raw" }
    setmetatable(t, {
        __index = function()
            while true do end
        end,
    })
    return t
end

return M
"#,
    );

    let mut mgr = ExtensionManager::with_dirs(
        Arc::new(NoopHostBridge),
        Some(tmp.path().to_path_buf()),
        None,
    )
    .with_interrupt_budget(Duration::from_millis(50));
    assert!(mgr.discover_and_load().is_empty());

    let started = Instant::now();
    match mgr.render_bar("test.meta_trap", &MonitorCtx::default()) {
        Some(ViewNode::Text { text, .. }) => assert_eq!(text, "safe-raw"),
        other => panic!("expected Text('safe-raw'), got {other:?}"),
    }
    assert!(
        started.elapsed() < Duration::from_millis(50),
        "raw_get lowering must not trigger __index"
    );
}

#[test]
fn none_and_json_null_serialize_to_luau_nil() {
    let tmp = TempDir::new().expect("tmpdir");
    write_ext(
        tmp.path(),
        "nulls",
        r#"
id = "test.nulls"
name = "Nulls"
version = "0.1.0"
kinds = ["bar-widget", "panel"]
capabilities = ["fs"]
"#,
        r#"
local M = {}

function M.init(ctx)
    local xdg = shell.fs.xdg_paths()
    return {
        cfg_null_is_nil = (ctx.config.missing == nil) and (not ctx.config.missing),
        runtime_dir_is_nil = (xdg.runtime_dir == nil) and (not xdg.runtime_dir),
        action_null_is_nil = false,
    }
end

function M.on_action(state, _action_id, payload)
    state.action_null_is_nil = (payload == nil) and (not payload)
end

function M.render_panel(state, panel_ctx)
    local panel_id_is_nil = (panel_ctx.panel_id == nil) and (not panel_ctx.panel_id)
    return ui.text(string.format(
        "%s:%s:%s:%s",
        tostring(state.cfg_null_is_nil),
        tostring(state.runtime_dir_is_nil),
        tostring(state.action_null_is_nil),
        tostring(panel_id_is_nil)
    ))
end

return M
"#,
    );

    let host = MockHostBridge::new();
    host.set_config("test.nulls", json!({ "missing": null }));

    // Use a bridge whose xdg_paths().runtime_dir is None
    struct NoneRuntimeBridge {
        inner: Arc<MockHostBridge>,
    }
    impl HostBridge for NoneRuntimeBridge {
        fn config_get(&self, ext_id: &str) -> HostResult<serde_json::Value> {
            self.inner.config_get(ext_id)
        }
        fn xdg_paths(&self) -> HostResult<XdgPaths> {
            Ok(XdgPaths {
                runtime_dir: None,
                ..XdgPaths::default()
            })
        }
    }

    let mut mgr = ExtensionManager::with_dirs(
        Arc::new(NoneRuntimeBridge { inner: host }),
        Some(tmp.path().to_path_buf()),
        None,
    );
    assert!(mgr.discover_and_load().is_empty());

    mgr.on_action("test.nulls", "check", json!(null))
        .expect("on_action check");

    match mgr.render_panel("test.nulls", &PanelCtx::default()) {
        Some(ViewNode::Text { text, .. }) => assert_eq!(text, "true:true:true:true"),
        other => panic!("expected all-true Text, got {other:?}"),
    }
}

#[test]
fn ui_text_supports_left_right_align_and_nested_style_align() {
    let tmp = TempDir::new().expect("tmpdir");
    write_ext(
        tmp.path(),
        "text_align",
        r#"
id = "test.text_align"
name = "Text Align"
version = "0.1.0"
kinds = ["bar-widget"]
"#,
        r#"
local M = {}

function M.render_bar(_state, _ctx)
    return ui.row({}, {
        ui.text("left-txt", { align = "left" }),
        ui.text("right-txt", { align = "right" }),
        ui.text("nested-txt", { align = "right", style = { align = "end" } }),
    })
end

return M
"#,
    );

    let mut mgr = ExtensionManager::with_dirs(
        Arc::new(NoopHostBridge),
        Some(tmp.path().to_path_buf()),
        None,
    );
    assert!(mgr.discover_and_load().is_empty());

    match mgr.render_bar("test.text_align", &MonitorCtx::default()) {
        Some(ViewNode::Row { children, .. }) => {
            assert_eq!(children.len(), 3);
            match &children[0] {
                ViewNode::Text { text, align, props } => {
                    assert_eq!(text, "left-txt");
                    assert_eq!(*align, TextAlign::Left);
                    assert_eq!(props.style.align, None);
                }
                other => panic!("unexpected child[0]: {other:?}"),
            }
            match &children[1] {
                ViewNode::Text { text, align, props } => {
                    assert_eq!(text, "right-txt");
                    assert_eq!(*align, TextAlign::Right);
                    assert_eq!(props.style.align, None);
                }
                other => panic!("unexpected child[1]: {other:?}"),
            }
            match &children[2] {
                ViewNode::Text { text, align, props } => {
                    assert_eq!(text, "nested-txt");
                    assert_eq!(*align, TextAlign::Right);
                    assert_eq!(props.style.align, Some(Align::End));
                }
                other => panic!("unexpected child[2]: {other:?}"),
            }
        }
        other => panic!("expected Row, got {other:?}"),
    }
}

#[cfg(unix)]
#[test]
fn symlink_escape_blocked_for_manifest_entry_and_require() {
    use std::os::unix::fs::symlink;

    let tmp = TempDir::new().expect("tmpdir");
    let outside_entry = tmp.path().join("outside_entry.luau");
    let outside_mod = tmp.path().join("outside_mod.luau");
    std::fs::write(
        &outside_entry,
        "return { render_bar = function() return ui.text('escaped-entry') end }",
    )
    .expect("write outside_entry");
    std::fs::write(&outside_mod, "return { leaked = true }").expect("write outside_mod");

    // Case A: manifest.entry is a symlink pointing outside the extension dir
    let entry_ext = tmp.path().join("sym_entry");
    std::fs::create_dir_all(&entry_ext).expect("create sym_entry");
    std::fs::write(
        entry_ext.join("manifest.toml"),
        r#"
id = "test.sym_entry"
name = "Symlink Entry"
version = "0.1.0"
entry = "linked.luau"
kinds = ["bar-widget"]
"#,
    )
    .expect("write manifest");
    symlink(&outside_entry, entry_ext.join("linked.luau")).expect("create entry symlink");

    let mut mgr = ExtensionManager::new(Arc::new(NoopHostBridge));
    let err = mgr
        .load_extension_dir(&entry_ext, ManifestSource::User)
        .expect_err("symlinked manifest.entry escaping dir must fail");
    assert!(
        err.to_string().contains("escapes extension directory"),
        "unexpected error: {err}"
    );

    // Case B: require() targets a symlink pointing outside the extension dir
    let req_ext = tmp.path().join("sym_req");
    std::fs::create_dir_all(&req_ext).expect("create sym_req");
    std::fs::write(
        req_ext.join("manifest.toml"),
        r#"
id = "test.sym_req"
name = "Symlink Require"
version = "0.1.0"
kinds = ["bar-widget"]
"#,
    )
    .expect("write manifest");
    symlink(&outside_mod, req_ext.join("escape.luau")).expect("create require symlink");
    std::fs::write(
        req_ext.join("init.luau"),
        r#"
local M = {}
function M.on_action()
    require("escape")
end
return M
"#,
    )
    .expect("write init.luau");

    mgr.load_extension_dir(&req_ext, ManifestSource::User)
        .expect("load sym_req");
    let req_err = mgr
        .on_action("test.sym_req", "go", json!(null))
        .expect_err("symlinked require escaping dir must fail");
    assert!(
        req_err.to_string().contains("escapes extension directory"),
        "unexpected error: {req_err}"
    );
}

#[test]
fn shell_on_and_wildcard_on_event_enforce_topic_capabilities() {
    let tmp = TempDir::new().expect("tmpdir");

    // Extension without hyprland or fs capabilities subscribing to "*"
    write_ext(
        tmp.path(),
        "wildcard",
        r#"
id = "test.wildcard"
name = "Wildcard"
version = "0.1.0"
kinds = ["bar-widget"]
capabilities = []
"#,
        r#"
local M = {}

function M.init(_ctx)
    local state = { topics = {} }
    shell.on("*", function(_payload, topic)
        table.insert(state.topics, topic)
    end)
    return state
end

function M.on_action(_state, action_id, _payload)
    if action_id == "sub_hypr" then
        shell.on("hyprland.workspaces")
    elseif action_id == "sub_fs" then
        shell.on("fs.changed:/tmp/secret")
    end
end

function M.render_bar(state, _ctx)
    return ui.text(table.concat(state.topics, ","))
end

return M
"#,
    );

    let mut mgr = ExtensionManager::with_dirs(
        Arc::new(NoopHostBridge),
        Some(tmp.path().to_path_buf()),
        None,
    );
    assert!(mgr.discover_and_load().is_empty());

    // Wildcard subscriber must NOT receive capability-protected topics
    assert!(
        mgr.on_event("hyprland.workspaces", json!({ "id": 1 }))
            .is_empty()
    );
    assert!(
        mgr.on_event("fs.changed:/tmp/secret", json!({ "path": "/tmp/secret" }))
            .is_empty()
    );

    // Non-protected core topic IS delivered
    assert_eq!(
        mgr.on_event("theme.changed", json!({})),
        vec!["test.wildcard".to_owned()]
    );
    match mgr.render_bar("test.wildcard", &MonitorCtx::default()) {
        Some(ViewNode::Text { text, .. }) => assert_eq!(text, "theme.changed"),
        other => panic!("unexpected node: {other:?}"),
    }

    // Direct shell.on() on protected namespaces without capability fails cleanly
    for (action, cap) in [("sub_hypr", "hyprland"), ("sub_fs", "fs")] {
        let mut mgr2 = ExtensionManager::with_dirs(
            Arc::new(NoopHostBridge),
            Some(tmp.path().to_path_buf()),
            None,
        );
        assert!(mgr2.discover_and_load().is_empty());
        let err = mgr2
            .on_action("test.wildcard", action, json!(null))
            .expect_err("protected topic subscription without cap must fail");
        assert!(
            err.to_string().contains("missing required capability")
                && err.to_string().contains(cap),
            "expected cap error for {cap}, got: {err}"
        );
    }
}

#[test]
fn pcall_swallowed_infinite_loop_still_aborts_with_interrupt_timeout() {
    let tmp = TempDir::new().expect("tmpdir");
    write_ext(
        tmp.path(),
        "pcall_looper",
        r#"
id = "test.pcall_looper"
name = "Pcall Looper"
version = "0.1.0"
kinds = ["bar-widget"]
"#,
        r#"
local M = {}

function M.on_action(_state, _action_id, _payload)
    pcall(function()
        while true do end
    end)
end

function M.render_bar(_state, _ctx)
    pcall(function()
        while true do end
    end)
    return ui.text("should-never-succeed")
end

return M
"#,
    );

    // Test 1: pcall inside on_action
    let mut mgr = ExtensionManager::with_dirs(
        Arc::new(NoopHostBridge),
        Some(tmp.path().to_path_buf()),
        None,
    )
    .with_interrupt_budget(Duration::from_millis(40));
    assert!(mgr.discover_and_load().is_empty());

    let err = mgr
        .on_action("test.pcall_looper", "spin", json!(null))
        .expect_err("pcall-swallowed timeout in on_action must fail");
    assert!(
        matches!(err, LuauError::InterruptTimeout { budget_ms: 40, .. }),
        "expected InterruptTimeout, got {err:?}"
    );
    assert!(matches!(
        mgr.extension_status("test.pcall_looper"),
        Some(ExtensionStatus::Error { .. })
    ));

    // Test 2: pcall inside render_bar
    let mut mgr2 = ExtensionManager::with_dirs(
        Arc::new(NoopHostBridge),
        Some(tmp.path().to_path_buf()),
        None,
    )
    .with_interrupt_budget(Duration::from_millis(40));
    assert!(mgr2.discover_and_load().is_empty());
    let badge = mgr2
        .render_bar("test.pcall_looper", &MonitorCtx::default())
        .expect("error badge");
    assert!(matches!(
        badge,
        ViewNode::BarIconButton {
            color: Some(ref c),
            ..
        } if c == "urgent"
    ));
    assert!(matches!(
        mgr2.extension_status("test.pcall_looper"),
        Some(ExtensionStatus::Error { .. })
    ));
}

#[test]
fn require_cleans_cache_on_error_and_rejects_empty_normalized_paths() {
    let tmp = TempDir::new().expect("tmpdir");
    let ext_dir = tmp.path().join("req_edge");
    std::fs::create_dir_all(&ext_dir).expect("create req_edge");
    std::fs::write(
        ext_dir.join("manifest.toml"),
        r#"
id = "test.req_edge"
name = "Require Edge"
version = "0.1.0"
kinds = ["bar-widget"]
"#,
    )
    .expect("write manifest");
    std::fs::write(ext_dir.join("flaky.luau"), "error('flaky load failed')")
        .expect("write flaky.luau");
    std::fs::write(
        ext_dir.join("init.luau"),
        r#"
local M = {}

function M.render_bar(_state, _ctx)
    local ok1 = pcall(require, "flaky")
    local ok2 = pcall(require, "flaky")
    local ok_dot_slash = pcall(require, "./")
    local ok_ext_only = pcall(require, ".luau")
    local ok_dot_ext = pcall(require, "./.luau")
    return ui.text(string.format(
        "%s:%s:%s:%s:%s",
        tostring(ok1),
        tostring(ok2),
        tostring(ok_dot_slash),
        tostring(ok_ext_only),
        tostring(ok_dot_ext)
    ))
end

return M
"#,
    )
    .expect("write init.luau");

    let mut mgr = ExtensionManager::new(Arc::new(NoopHostBridge));
    mgr.load_extension_dir(&ext_dir, ManifestSource::Bundled)
        .expect("load req_edge");

    match mgr.render_bar("test.req_edge", &MonitorCtx::default()) {
        Some(ViewNode::Text { text, .. }) => assert_eq!(text, "false:false:false:false:false"),
        other => panic!("expected all-false Text, got {other:?}"),
    }
}

#[test]
fn on_ipc_respects_disabled_status() {
    let tmp = TempDir::new().expect("tmpdir");
    write_ext(
        tmp.path(),
        "ipc_disable",
        r#"
id = "test.ipc_disable"
name = "IPC Disable"
version = "0.1.0"
kinds = ["bar-widget"]
capabilities = ["ipc"]
"#,
        r#"
local M = {}
function M.init(_ctx)
    local state = { calls = 0 }
    shell.ipc.register("demo.ipc", function(action)
        state.calls += 1
        return { action = action, calls = state.calls }
    end)
    return state
end
return M
"#,
    );

    let host = MockHostBridge::new();
    let mut mgr = ExtensionManager::with_dirs(host, Some(tmp.path().to_path_buf()), None);
    assert!(mgr.discover_and_load().is_empty());

    assert_eq!(
        mgr.on_ipc("demo.ipc", "ping", vec![]).expect("active ipc"),
        json!({ "action": "ping", "calls": 1 })
    );

    mgr.set_enabled("test.ipc_disable", false)
        .expect("disable extension");
    assert!(matches!(
        mgr.on_ipc("demo.ipc", "ping", vec![]),
        Err(LuauError::IpcTargetNotFound(_))
    ));

    // Re-enabling cleanly re-instantiates the extension so init() re-registers IPC & timers
    mgr.set_enabled("test.ipc_disable", true)
        .expect("re-enable extension");
    assert_eq!(
        mgr.on_ipc("demo.ipc", "ping", vec![])
            .expect("re-enabled ipc"),
        json!({ "action": "ping", "calls": 1 })
    );
}

#[test]
fn config_get_merges_defaults_and_failed_host_calls_do_not_subscribe() {
    let tmp = TempDir::new().expect("tmpdir");
    write_ext(
        tmp.path(),
        "cfg_sub",
        r#"
id = "test.cfg_sub"
name = "Config & Sub"
version = "0.1.0"
kinds = ["bar-widget"]
capabilities = ["timer", "fs"]
[defaults]
format = "HH:mm"
showSeconds = false
"#,
        r#"
local M = {}

function M.init(_ctx)
    local cfg = shell.config.get()
    -- Under NoopHostBridge these fail; neither should leave a dangling subscription
    pcall(function()
        shell.timer.every_ms(1000, "dangling.timer")
    end)
    pcall(function()
        shell.fs.watch("/tmp/nope", "dangling.fs")
    end)
    return {
        format = cfg.format,
        showSeconds = cfg.showSeconds,
    }
end

function M.render_bar(state, _ctx)
    return ui.text(state.format .. ":" .. tostring(state.showSeconds))
end

return M
"#,
    );

    let mut mgr = ExtensionManager::with_dirs(
        Arc::new(NoopHostBridge),
        Some(tmp.path().to_path_buf()),
        None,
    );
    assert!(mgr.discover_and_load().is_empty());

    match mgr.render_bar("test.cfg_sub", &MonitorCtx::default()) {
        Some(ViewNode::Text { text, .. }) => assert_eq!(text, "HH:mm:false"),
        other => panic!("unexpected node: {other:?}"),
    }

    // Neither failed registration should have left a subscription behind
    assert!(mgr.on_event("dangling.timer", json!({})).is_empty());
    assert!(mgr.on_event("dangling.fs", json!({})).is_empty());
}

#[test]
fn manifest_rejects_non_positive_step_and_non_finite_float_and_process_honors_argv_opts() {
    let bad_int_step = r#"
id = "bad.int_step"
name = "Bad Step"
version = "0.1.0"
[[settings_schema]]
key = "n"
label = "N"
type = "int"
step = 0
"#;
    assert!(matches!(
        ExtensionManifest::from_toml_str(bad_int_step, Path::new("manifest.toml")),
        Err(LuauError::ManifestValidation { .. })
    ));

    let bad_float_nan = r#"
id = "bad.float_nan"
name = "Bad Float"
version = "0.1.0"
[[settings_schema]]
key = "f"
label = "F"
type = "float"
min = nan
"#;
    assert!(matches!(
        ExtensionManifest::from_toml_str(bad_float_nan, Path::new("manifest.toml")),
        Err(LuauError::ManifestValidation { .. })
    ));

    let bad_float_step = r#"
id = "bad.float_step"
name = "Bad Float Step"
version = "0.1.0"
[[settings_schema]]
key = "f"
label = "F"
type = "float"
step = -0.5
"#;
    assert!(matches!(
        ExtensionManifest::from_toml_str(bad_float_step, Path::new("manifest.toml")),
        Err(LuauError::ManifestValidation { .. })
    ));

    let tmp = TempDir::new().expect("tmpdir");
    write_ext(
        tmp.path(),
        "proc_opts",
        r#"
id = "test.proc_opts"
name = "Process Opts"
version = "0.1.0"
kinds = ["bar-widget"]
capabilities = ["process"]
"#,
        r#"
local M = {}

function M.init(_ctx)
    -- 2-arg argv array + opts table
    shell.process.run({ "echo", "hello" }, { stdin = "in1", timeout_ms = 250, cwd = "/tmp" })
    -- 3-arg argv array + nil + opts table
    shell.process.run({ "cat", "-" }, nil, { stdin = "in2", timeout_ms = 500 })
    -- spawn_detached with argv array + opts
    shell.process.spawn_detached({ "openrgb", "--server" }, { cwd = "/var/tmp", topic = "rgb.lines" })
    return {}
end

return M
"#,
    );

    let host = MockHostBridge::new();
    let mut mgr = ExtensionManager::with_dirs(host.clone(), Some(tmp.path().to_path_buf()), None);
    assert!(mgr.discover_and_load().is_empty());

    let runs = host.process_runs();
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0].program, "echo");
    assert_eq!(runs[0].args, vec!["hello".to_owned()]);
    assert_eq!(runs[0].stdin.as_deref(), Some("in1"));
    assert_eq!(runs[0].timeout_ms, Some(250));
    assert_eq!(runs[0].cwd.as_deref(), Some("/tmp"));

    assert_eq!(runs[1].program, "cat");
    assert_eq!(runs[1].stdin.as_deref(), Some("in2"));
    assert_eq!(runs[1].timeout_ms, Some(500));

    let spawns = host.process_spawns();
    assert_eq!(spawns.len(), 1);
    assert_eq!(spawns[0].program, "openrgb");
    assert_eq!(spawns[0].args, vec!["--server".to_owned()]);
    assert!(spawns[0].detached);
    assert_eq!(spawns[0].cwd.as_deref(), Some("/var/tmp"));
    assert_eq!(spawns[0].line_topic.as_deref(), Some("rgb.lines"));
}

#[test]
fn interrupt_budget_excludes_slow_host_io_while_still_aborting_luau_infinite_loops() {
    struct SlowHttpBridge;

    impl HostBridge for SlowHttpBridge {
        fn http_get(&self, _ext_id: &str, request: HttpRequest) -> HostResult<HttpResponse> {
            std::thread::sleep(Duration::from_millis(120));
            Ok(HttpResponse {
                status: 200,
                body: format!("fetched:{}", request.url),
                headers: std::collections::BTreeMap::new(),
            })
        }
    }

    let tmp = TempDir::new().expect("tmpdir");
    write_ext(
        tmp.path(),
        "slow_io",
        r#"
id = "test.slow_io"
name = "Slow Host IO"
version = "0.1.0"
kinds = ["bar-widget"]
capabilities = ["http"]
"#,
        r#"
local M = {}

function M.init(_ctx)
    -- Blocking host HTTP takes 120ms (> 50ms Luau CPU budget) and must succeed.
    local resp = shell.http.get("https://example.invalid/weather")
    local count = 0
    for i = 1, 1000 do
        count = count + i
    end
    return { body = resp.body, count = count }
end

function M.render_bar(state, _ctx)
    return ui.text(state.body .. ":" .. tostring(state.count))
end

function M.on_action(state, action_id, _payload)
    if action_id == "slow_fetch" then
        local resp = shell.http.get("https://example.invalid/refresh")
        state.body = resp.body
    elseif action_id == "spin" then
        while true do
        end
    end
end

return M
"#,
    );

    let mut mgr = ExtensionManager::with_dirs(
        Arc::new(SlowHttpBridge),
        Some(tmp.path().to_path_buf()),
        None,
    )
    .with_interrupt_budget(Duration::from_millis(50));

    let load_errs = mgr.discover_and_load();
    assert!(
        load_errs.is_empty(),
        "120ms host HTTP during init() must not trip 50ms Luau CPU interrupt budget: {load_errs:?}"
    );
    assert_eq!(
        mgr.extension_status("test.slow_io"),
        Some(&ExtensionStatus::Active)
    );
    match mgr.render_bar("test.slow_io", &MonitorCtx::default()) {
        Some(ViewNode::Text { text, .. }) => {
            assert_eq!(text, "fetched:https://example.invalid/weather:500500");
        }
        other => panic!("expected Text after slow init, got {other:?}"),
    }

    // A second 120ms host I/O call inside on_action also succeeds under the 50ms CPU budget.
    mgr.on_action("test.slow_io", "slow_fetch", json!(null))
        .expect("120ms host HTTP inside on_action must succeed");
    match mgr.render_bar("test.slow_io", &MonitorCtx::default()) {
        Some(ViewNode::Text { text, .. }) => {
            assert_eq!(text, "fetched:https://example.invalid/refresh:500500");
        }
        other => panic!("expected refreshed Text, got {other:?}"),
    }

    // Pure-Luau infinite loop MUST still abort promptly with InterruptTimeout at 50ms!
    let spin_err = mgr
        .on_action("test.slow_io", "spin", json!(null))
        .expect_err("pure-Luau infinite loop must trip InterruptTimeout");
    assert!(
        matches!(spin_err, LuauError::InterruptTimeout { budget_ms: 50, .. }),
        "expected InterruptTimeout(50ms), got {spin_err:?}"
    );
}

#[test]
fn wave2_shell_service_apis_dispatch_and_enforce_capabilities() {
    let tmp = TempDir::new().expect("tempdir");

    // 1. Extension with ALL new Wave 2 capabilities exercises every new `shell.*` binding.
    write_ext(
        tmp.path(),
        "test.wave2_full",
        r#"
id = "test.wave2_full"
name = "Wave 2 Full"
version = "0.1.0"
kinds = ["bar-widget"]
capabilities = [
    "bluetooth", "clipboard", "polkit", "pipewire",
    "idle", "background", "lock", "ui"
]
"#,
        r#"
local M = {}

function M.init(_ctx)
    local events = {}
    local function rec(tag)
        return function(_payload)
            table.insert(events, tag)
        end
    end

    shell.bluetooth.on_change(rec("bt"))
    shell.clipboard.on_change(rec("clip"))
    shell.polkit.on_change(rec("pk"))
    shell.pipewire.on_change(rec("pw"))
    shell.idle.on_change(rec("idle"))
    shell.background.on_change(rec("bg"))
    shell.on("lock.changed", rec("lock"))
    shell.on("osd.show", rec("osd"))

    -- Bluetooth
    shell.bluetooth.status()
    shell.bluetooth.set_powered(true)
    shell.bluetooth.set_discovery(true)
    shell.bluetooth.connect("AA:BB:CC:DD:EE:FF")
    shell.bluetooth.disconnect("AA:BB:CC:DD:EE:FF")
    shell.bluetooth.pair("AA:BB:CC:DD:EE:FF")
    shell.bluetooth.remove("AA:BB:CC:DD:EE:FF")
    shell.bluetooth.set_trusted("AA:BB:CC:DD:EE:FF", true)

    -- Clipboard history + legacy text copy
    shell.clipboard.list()
    shell.clipboard.copy("plain-text")
    shell.clipboard.copy({ id = "entry-1" })
    shell.clipboard.copy_entry("entry-2")
    shell.clipboard.delete("entry-1")
    shell.clipboard.clear()

    -- Polkit
    shell.polkit.active()
    shell.polkit.submit("cookie-1", "alice", "pw")
    shell.polkit.cancel("cookie-1")
    shell.polkit.unlock_drive("/dev/nvme0n1p2", "Vault")

    -- Extended PipeWire
    shell.pipewire.audio_status()
    shell.pipewire.sinks()
    shell.pipewire.sources()
    shell.pipewire.streams()
    shell.pipewire.set_default_sink(42)
    shell.pipewire.set_default_source(43)
    shell.pipewire.set_volume(42, 0.75)
    shell.pipewire.set_muted(42, true)
    shell.pipewire.toggle_mute(42)
    shell.pipewire.set_stream_volume(77, 0.5)
    shell.pipewire.set_stream_muted(77, false)

    -- Extended Idle
    shell.idle.status()
    shell.idle.set_stay_awake(true)
    shell.idle.toggle_stay_awake()
    shell.idle.monitor_status()
    shell.idle.set_enabled(false)
    shell.idle.toggle_enabled()

    -- Background
    shell.background.status()
    shell.background.set("/tmp/a.png")
    shell.background.set_instant("/tmp/b.png")
    shell.background.refresh()
    shell.background.set_suspended(true)

    -- Lock
    shell.lock.lock()
    shell.lock.status()
    shell.lock.is_locked()
    shell.lock.wake()

    return { events = events }
end

function M.render_bar(state, _ctx)
    return ui.text(table.concat(state.events, ","))
end

return M
"#,
    );

    let host = MockHostBridge::new();
    let mut mgr = ExtensionManager::with_dirs(host.clone(), Some(tmp.path().to_path_buf()), None);
    let errs = mgr.discover_and_load();
    assert!(errs.is_empty(), "expected clean load, got: {errs:?}");

    let calls = host.service_calls();
    for (domain, method) in [
        (ServiceDomain::Bluetooth, "status"),
        (ServiceDomain::Bluetooth, "set_powered"),
        (ServiceDomain::Bluetooth, "set_discovery"),
        (ServiceDomain::Bluetooth, "connect"),
        (ServiceDomain::Bluetooth, "disconnect"),
        (ServiceDomain::Bluetooth, "pair"),
        (ServiceDomain::Bluetooth, "remove"),
        (ServiceDomain::Bluetooth, "set_trusted"),
        (ServiceDomain::Clipboard, "list"),
        (ServiceDomain::Clipboard, "copy"),
        (ServiceDomain::Clipboard, "delete"),
        (ServiceDomain::Clipboard, "clear"),
        (ServiceDomain::Polkit, "active"),
        (ServiceDomain::Polkit, "submit"),
        (ServiceDomain::Polkit, "cancel"),
        (ServiceDomain::Polkit, "unlock_drive"),
        (ServiceDomain::PipeWire, "audio_status"),
        (ServiceDomain::PipeWire, "sinks"),
        (ServiceDomain::PipeWire, "sources"),
        (ServiceDomain::PipeWire, "streams"),
        (ServiceDomain::PipeWire, "set_default_sink"),
        (ServiceDomain::PipeWire, "set_default_source"),
        (ServiceDomain::PipeWire, "set_volume"),
        (ServiceDomain::PipeWire, "set_muted"),
        (ServiceDomain::PipeWire, "toggle_mute"),
        (ServiceDomain::PipeWire, "set_stream_volume"),
        (ServiceDomain::PipeWire, "set_stream_muted"),
        (ServiceDomain::Idle, "status"),
        (ServiceDomain::Idle, "set_stay_awake"),
        (ServiceDomain::Idle, "toggle_stay_awake"),
        (ServiceDomain::Idle, "monitor_status"),
        (ServiceDomain::Idle, "set_enabled"),
        (ServiceDomain::Idle, "toggle_enabled"),
        (ServiceDomain::Background, "status"),
        (ServiceDomain::Background, "set"),
        (ServiceDomain::Background, "set_instant"),
        (ServiceDomain::Background, "refresh"),
        (ServiceDomain::Background, "set_suspended"),
        (ServiceDomain::Lock, "lock"),
        (ServiceDomain::Lock, "status"),
        (ServiceDomain::Lock, "is_locked"),
        (ServiceDomain::Lock, "wake"),
    ] {
        assert!(
            calls.iter().any(|(_, d, m, _)| *d == domain && m == method),
            "expected service call ({domain:?}, {method}), recorded: {calls:?}"
        );
    }

    // String `shell.clipboard.copy("plain-text")` still emits `UiCommand::ClipboardCopy`.
    assert!(
        host.ui_commands().iter().any(
            |(_, cmd)| matches!(cmd, UiCommand::ClipboardCopy { text } if text == "plain-text")
        )
    );

    // Topic fan-out reaches every subscribed handler.
    for topic in [
        "bluetooth.changed",
        "clipboard.changed",
        "polkit.changed",
        "pipewire.changed",
        "idle.changed",
        "background.changed",
        "lock.changed",
        "osd.show",
    ] {
        let notified = mgr.on_event(topic, json!({}));
        assert_eq!(
            notified,
            vec!["test.wave2_full".to_owned()],
            "topic={topic}"
        );
    }
    match mgr.render_bar("test.wave2_full", &MonitorCtx::default()) {
        Some(ViewNode::Text { text, .. }) => {
            assert_eq!(text, "bt,clip,pk,pw,idle,bg,lock,osd");
        }
        other => panic!("expected Text with event log, got {other:?}"),
    }

    // 2. Capability enforcement: extension with empty capabilities is denied every new API & topic.
    let tmp_denied = TempDir::new().expect("tempdir");
    write_ext(
        tmp_denied.path(),
        "test.wave2_denied",
        r#"
id = "test.wave2_denied"
name = "Wave 2 Denied"
version = "0.1.0"
kinds = ["bar-widget"]
capabilities = []
"#,
        r#"
local M = {}

function M.on_action(_state, action_id, _payload)
    if action_id == "bt" then
        shell.bluetooth.status()
    elseif action_id == "clip_list" then
        shell.clipboard.list()
    elseif action_id == "pk" then
        shell.polkit.active()
    elseif action_id == "bg" then
        shell.background.status()
    elseif action_id == "lock" then
        shell.lock.is_locked()
    elseif action_id == "topic_bt" then
        shell.on("bluetooth.changed")
    elseif action_id == "topic_clip" then
        shell.on("clipboard.changed")
    elseif action_id == "topic_pk" then
        shell.on("polkit.changed")
    elseif action_id == "topic_bg" then
        shell.on("background.changed")
    elseif action_id == "topic_lock" then
        shell.on("lock.changed")
    elseif action_id == "topic_osd" then
        shell.on("osd.show")
    end
end

function M.render_bar(_state, _ctx)
    return ui.text("denied")
end

return M
"#,
    );

    for (action, expected_cap) in [
        ("bt", "bluetooth"),
        ("clip_list", "clipboard"),
        ("pk", "polkit"),
        ("bg", "background"),
        ("lock", "lock"),
        ("topic_bt", "bluetooth"),
        ("topic_clip", "clipboard"),
        ("topic_pk", "polkit"),
        ("topic_bg", "background"),
        ("topic_lock", "lock"),
        ("topic_osd", "ui"),
    ] {
        let h = MockHostBridge::new();
        let mut m = ExtensionManager::with_dirs(h, Some(tmp_denied.path().to_path_buf()), None);
        assert!(m.discover_and_load().is_empty());
        let err = m
            .on_action("test.wave2_denied", action, json!(null))
            .expect_err("undeclared capability must fail");
        let msg = err.to_string();
        assert!(
            msg.contains("missing required capability") && msg.contains(expected_cap),
            "action={action}: expected capability error mentioning '{expected_cap}', got: {msg}"
        );
    }
}

#[test]
fn timer_api_clamps_sub_floor_durations_reaps_on_lifecycle_and_removes_request_redraw() {
    use runeshell_luau::{MAX_TIMER_MS, MIN_AFTER_MS, MIN_EVERY_MS, MIN_WALL_CLOCK_MS};

    struct TimerTrackingBridge {
        scheduled: Mutex<Vec<(String, TimerSpec)>>,
        cancel_all_calls: Mutex<Vec<String>>,
    }

    impl TimerTrackingBridge {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                scheduled: Mutex::new(Vec::new()),
                cancel_all_calls: Mutex::new(Vec::new()),
            })
        }
    }

    impl HostBridge for TimerTrackingBridge {
        fn timer_schedule(&self, ext_id: &str, spec: TimerSpec) -> HostResult<String> {
            let mut list = self.scheduled.lock().expect("lock");
            let id = format!("t-{}", list.len() + 1);
            list.push((ext_id.to_owned(), spec));
            Ok(id)
        }

        fn timer_cancel(&self, _ext_id: &str, _timer_id: &str) -> HostResult<bool> {
            Ok(true)
        }

        fn timer_cancel_all(&self, ext_id: &str) -> HostResult<usize> {
            self.cancel_all_calls
                .lock()
                .expect("lock")
                .push(ext_id.to_owned());
            Ok(1)
        }
    }

    let tmp = TempDir::new().expect("tmpdir");
    write_ext(
        tmp.path(),
        "timer_clamp",
        r#"
id = "test.timer_clamp"
name = "Timer Clamp"
version = "0.1.0"
kinds = ["bar-widget"]
capabilities = ["timer", "ui"]
"#,
        r#"
local M = {}

function M.init()
    shell.timer.every_ms(16, "t.every")
    shell.timer.wall_clock(100, "t.wall")
    shell.timer.after_ms(10, "t.after")
    shell.timer.after_ms(math.huge, "t.inf")
    shell.timer.every_ms(1e30, "t.huge")
    shell.timer.after_ms(-50, "t.neg")
    shell.timer.wall_clock(0/0, "t.nan")
    return {
        has_request_redraw = shell.ui.request_redraw ~= nil,
    }
end

function M.render_bar(state, _ctx)
    return ui.text(if state.has_request_redraw then "present" else "removed")
end

return M
"#,
    );

    let host = TimerTrackingBridge::new();
    let mut mgr = ExtensionManager::with_dirs(host.clone(), Some(tmp.path().to_path_buf()), None);
    assert!(mgr.discover_and_load().is_empty());

    // 1. shell.ui.request_redraw is completely removed.
    match mgr.render_bar("test.timer_clamp", &MonitorCtx::default()) {
        Some(ViewNode::Text { text, .. }) => assert_eq!(text, "removed"),
        other => panic!("expected Text('removed'), got {other:?}"),
    }

    // 2. All out-of-range timer durations (sub-floor, negative, NaN, Inf, huge) clamped cleanly.
    {
        let scheduled = host.scheduled.lock().expect("lock");
        assert_eq!(scheduled.len(), 7);
        assert_eq!(
            scheduled[0],
            (
                "test.timer_clamp".to_owned(),
                TimerSpec::EveryMs {
                    interval_ms: MIN_EVERY_MS,
                    topic: "t.every".to_owned(),
                }
            )
        );
        assert_eq!(
            scheduled[1],
            (
                "test.timer_clamp".to_owned(),
                TimerSpec::WallClock {
                    step_ms: MIN_WALL_CLOCK_MS,
                    topic: "t.wall".to_owned(),
                }
            )
        );
        assert_eq!(
            scheduled[2],
            (
                "test.timer_clamp".to_owned(),
                TimerSpec::AfterMs {
                    delay_ms: MIN_AFTER_MS,
                    topic: "t.after".to_owned(),
                }
            )
        );
        assert_eq!(
            scheduled[3],
            (
                "test.timer_clamp".to_owned(),
                TimerSpec::AfterMs {
                    delay_ms: MAX_TIMER_MS,
                    topic: "t.inf".to_owned(),
                }
            )
        );
        assert_eq!(
            scheduled[4],
            (
                "test.timer_clamp".to_owned(),
                TimerSpec::EveryMs {
                    interval_ms: MAX_TIMER_MS,
                    topic: "t.huge".to_owned(),
                }
            )
        );
        assert_eq!(
            scheduled[5],
            (
                "test.timer_clamp".to_owned(),
                TimerSpec::AfterMs {
                    delay_ms: MIN_AFTER_MS,
                    topic: "t.neg".to_owned(),
                }
            )
        );
        assert_eq!(
            scheduled[6],
            (
                "test.timer_clamp".to_owned(),
                TimerSpec::WallClock {
                    step_ms: MIN_WALL_CLOCK_MS,
                    topic: "t.nan".to_owned(),
                }
            )
        );
    }

    // 3. set_enabled(false) reaps timers; set_enabled(true) re-instantiates M.init() so timers
    //    restart cleanly; reload_extension reaps and restarts again.
    let count_before_disable = host.scheduled.lock().expect("lock").len();
    mgr.set_enabled("test.timer_clamp", false).expect("disable");
    mgr.set_enabled("test.timer_clamp", true).expect("enable");
    let count_after_reenable = host.scheduled.lock().expect("lock").len();
    assert_eq!(
        count_after_reenable,
        count_before_disable * 2,
        "set_enabled(true) must re-instantiate M.init() and restart recurring timers"
    );

    mgr.reload_extension("test.timer_clamp").expect("reload");

    let calls = host.cancel_all_calls.lock().expect("lock");
    assert_eq!(
        calls.as_slice(),
        &["test.timer_clamp", "test.timer_clamp"],
        "disable and reload must both invoke timer_cancel_all"
    );
}
