use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use runeshell_luau::{
    Capability, ExtensionKind, ExtensionManager, ExtensionManifest, ExtensionStatus, HostBridge,
    HostError, HostResult, IconSource, ManifestSource, MonitorCtx, NodeProps, PanelCtx, TimerSpec,
    UiCommand, ViewNode,
};
use serde_json::{Value, json};

const AUDIO_EXT_ID: &str = "runeshell.audio";
const BT_EXT_ID: &str = "runeshell.bluetooth";

fn ext_dir(id: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../extensions")
        .join(id)
}

// ============================================================================
// ViewNode tree inspection helpers
// ============================================================================

fn node_props(node: &ViewNode) -> &NodeProps {
    match node {
        ViewNode::Row { props, .. }
        | ViewNode::Col { props, .. }
        | ViewNode::Stack { props, .. }
        | ViewNode::Box { props, .. }
        | ViewNode::Scroll { props, .. }
        | ViewNode::Grid { props, .. }
        | ViewNode::Spacer { props, .. }
        | ViewNode::BarIconButton { props, .. }
        | ViewNode::Text { props, .. }
        | ViewNode::Icon { props, .. }
        | ViewNode::Marquee { props, .. }
        | ViewNode::Image { props, .. }
        | ViewNode::Dot { props, .. }
        | ViewNode::Button { props, .. }
        | ViewNode::Toggle { props, .. }
        | ViewNode::Slider { props, .. }
        | ViewNode::Dropdown { props, .. }
        | ViewNode::Segmented { props, .. }
        | ViewNode::TextField { props, .. }
        | ViewNode::NumberField { props, .. }
        | ViewNode::Progress { props, .. }
        | ViewNode::PanelHero { props, .. }
        | ViewNode::SectionHeader { props, .. }
        | ViewNode::Separator { props, .. }
        | ViewNode::MenuRow { props, .. }
        | ViewNode::Canvas { props, .. } => props,
    }
}

fn walk_nodes<'a>(node: &'a ViewNode, out: &mut Vec<&'a ViewNode>) {
    out.push(node);
    match node {
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Box { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. } => {
            for child in children {
                walk_nodes(child, out);
            }
        }
        ViewNode::PanelHero { trailing, .. } | ViewNode::SectionHeader { trailing, .. } => {
            if let Some(t) = trailing {
                walk_nodes(t, out);
            }
        }
        _ => {}
    }
}

fn find_by_key<'a>(root: &'a ViewNode, key: &str) -> Option<&'a ViewNode> {
    let mut all = Vec::new();
    walk_nodes(root, &mut all);
    all.into_iter()
        .find(|n| node_props(n).events.key.as_deref() == Some(key))
}

fn collect_all_texts(root: &ViewNode) -> Vec<String> {
    let mut all = Vec::new();
    walk_nodes(root, &mut all);
    let mut texts = Vec::new();
    for n in all {
        match n {
            ViewNode::Text { text, .. } => texts.push(text.clone()),
            ViewNode::Button { label, .. } if !label.is_empty() => texts.push(label.clone()),
            ViewNode::SectionHeader { title, .. } => texts.push(title.clone()),
            ViewNode::Toggle { label, .. } if !label.is_empty() => texts.push(label.clone()),
            ViewNode::PanelHero {
                title, subtitle, ..
            } => {
                texts.push(title.clone());
                if let Some(sub) = subtitle {
                    texts.push(sub.clone());
                }
            }
            _ => {}
        }
    }
    texts
}

// ============================================================================
// Mock HostBridge for PipeWire + Bluetooth extensions
// ============================================================================

#[derive(Default)]
struct MockState {
    configs: HashMap<String, Value>,
    ui_commands: Vec<(String, UiCommand)>,
    ipc_registered: Vec<(String, String)>,
    timers_scheduled: Vec<(String, String, TimerSpec)>,
    timers_cancelled: Vec<String>,
    pipewire_snapshot: Value,
    pipewire_calls: Vec<(String, Value)>,
    fail_pipewire_methods: HashSet<String>,
    bluetooth_snapshot: Value,
    bluetooth_calls: Vec<(String, Value)>,
    fail_bluetooth_methods: HashSet<String>,
    async_bluetooth_mutations: bool,
    next_timer_id: u64,
}

struct MockAudioBtHost {
    state: Mutex<MockState>,
}

impl MockAudioBtHost {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(MockState {
                pipewire_snapshot: sample_pipewire_snapshot(),
                bluetooth_snapshot: sample_bluetooth_snapshot(),
                ..MockState::default()
            }),
        })
    }

    fn set_config(&self, ext_id: &str, cfg: Value) {
        let mut s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.configs.insert(ext_id.to_owned(), cfg);
    }

    fn set_pipewire_snapshot(&self, snap: Value) {
        let mut s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.pipewire_snapshot = snap;
    }

    fn set_bluetooth_snapshot(&self, snap: Value) {
        let mut s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.bluetooth_snapshot = snap;
    }

    fn pipewire_calls(&self) -> Vec<(String, Value)> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pipewire_calls
            .clone()
    }

    fn clear_pipewire_calls(&self) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pipewire_calls
            .clear();
    }

    fn bluetooth_calls(&self) -> Vec<(String, Value)> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .bluetooth_calls
            .clone()
    }

    fn clear_bluetooth_calls(&self) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .bluetooth_calls
            .clear();
    }

    fn set_fail_pipewire_method(&self, method: &str, should_fail: bool) {
        let mut s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if should_fail {
            s.fail_pipewire_methods.insert(method.to_owned());
        } else {
            s.fail_pipewire_methods.remove(method);
        }
    }

    fn set_fail_bluetooth_method(&self, method: &str, should_fail: bool) {
        let mut s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if should_fail {
            s.fail_bluetooth_methods.insert(method.to_owned());
        } else {
            s.fail_bluetooth_methods.remove(method);
        }
    }

    fn set_async_bluetooth_mutations(&self, enabled: bool) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .async_bluetooth_mutations = enabled;
    }

    fn ui_commands(&self) -> Vec<UiCommand> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .ui_commands
            .iter()
            .map(|(_, c)| c.clone())
            .collect()
    }

    fn clear_ui_commands(&self) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .ui_commands
            .clear();
    }

    fn timers_scheduled(&self) -> Vec<(String, TimerSpec)> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .timers_scheduled
            .iter()
            .map(|(_, id, spec)| (id.clone(), spec.clone()))
            .collect()
    }

    fn ipc_registered(&self) -> Vec<String> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .ipc_registered
            .iter()
            .map(|(_, target)| target.clone())
            .collect()
    }
}

fn mutate_device_in_array(arr: &mut Value, id: u64, f: impl FnOnce(&mut Value)) {
    if let Some(items) = arr.as_array_mut() {
        for item in items {
            if item.get("id").and_then(Value::as_u64) == Some(id) {
                f(item);
                break;
            }
        }
    }
}

impl HostBridge for MockAudioBtHost {
    fn config_get(&self, ext_id: &str) -> HostResult<Value> {
        let s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(s.configs.get(ext_id).cloned().unwrap_or_else(|| json!({})))
    }

    fn config_update_self(&self, ext_id: &str, patch: Value) -> HostResult<Value> {
        let mut s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = s
            .configs
            .entry(ext_id.to_owned())
            .or_insert_with(|| json!({}));
        if let (Some(dst), Some(src)) = (entry.as_object_mut(), patch.as_object()) {
            for (k, v) in src {
                dst.insert(k.clone(), v.clone());
            }
        }
        Ok(entry.clone())
    }

    fn ui_command(&self, ext_id: &str, command: UiCommand) -> HostResult<Value> {
        let mut s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.ui_commands.push((ext_id.to_owned(), command));
        Ok(json!({ "ok": true }))
    }

    fn ipc_register(&self, ext_id: &str, target: &str) -> HostResult<()> {
        let mut s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.ipc_registered
            .push((ext_id.to_owned(), target.to_owned()));
        Ok(())
    }

    fn timer_schedule(&self, ext_id: &str, spec: TimerSpec) -> HostResult<String> {
        let mut s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.next_timer_id += 1;
        let id = format!("timer-{}", s.next_timer_id);
        s.timers_scheduled
            .push((ext_id.to_owned(), id.clone(), spec));
        Ok(id)
    }

    fn timer_cancel(&self, _ext_id: &str, timer_id: &str) -> HostResult<bool> {
        let mut s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.timers_cancelled.push(timer_id.to_owned());
        Ok(true)
    }

    fn pipewire_call(&self, _ext_id: &str, method: &str, params: Value) -> HostResult<Value> {
        let mut s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.pipewire_calls.push((method.to_owned(), params.clone()));
        if s.fail_pipewire_methods.contains(method) {
            return Err(HostError::OperationFailed(format!(
                "mock pipewire failure: {method}"
            )));
        }

        match method {
            "audio_status" | "state" | "snapshot" => Ok(s.pipewire_snapshot.clone()),
            "set_default_sink" => {
                if let Some(id) = params.as_u64() {
                    s.pipewire_snapshot["default_sink_id"] = json!(id);
                    if let Some(sinks) = s.pipewire_snapshot["sinks"].as_array_mut() {
                        for sink in sinks {
                            let is_def = sink.get("id").and_then(Value::as_u64) == Some(id);
                            sink["is_default"] = json!(is_def);
                        }
                    }
                }
                Ok(s.pipewire_snapshot.clone())
            }
            "set_default_source" => {
                if let Some(id) = params.as_u64() {
                    s.pipewire_snapshot["default_source_id"] = json!(id);
                    if let Some(sources) = s.pipewire_snapshot["sources"].as_array_mut() {
                        for src in sources {
                            let is_def = src.get("id").and_then(Value::as_u64) == Some(id);
                            src["is_default"] = json!(is_def);
                        }
                    }
                }
                Ok(s.pipewire_snapshot.clone())
            }
            "set_volume" => {
                if let Some(arr) = params.as_array()
                    && let (Some(id), Some(vol)) = (
                        arr.first().and_then(Value::as_u64),
                        arr.get(1).and_then(Value::as_f64),
                    )
                {
                    let clamped = vol.clamp(0.0, 1.5);
                    let pct = (clamped * 100.0).round() as u64;
                    mutate_device_in_array(&mut s.pipewire_snapshot["sinks"], id, |d| {
                        d["volume"] = json!(clamped);
                        d["volume_pct"] = json!(pct);
                    });
                    mutate_device_in_array(&mut s.pipewire_snapshot["sources"], id, |d| {
                        d["volume"] = json!(clamped);
                        d["volume_pct"] = json!(pct);
                    });
                }
                Ok(s.pipewire_snapshot.clone())
            }
            "set_muted" => {
                if let Some(arr) = params.as_array()
                    && let (Some(id), Some(muted)) = (
                        arr.first().and_then(Value::as_u64),
                        arr.get(1).and_then(Value::as_bool),
                    )
                {
                    mutate_device_in_array(&mut s.pipewire_snapshot["sinks"], id, |d| {
                        d["muted"] = json!(muted);
                    });
                    mutate_device_in_array(&mut s.pipewire_snapshot["sources"], id, |d| {
                        d["muted"] = json!(muted);
                    });
                }
                Ok(s.pipewire_snapshot.clone())
            }
            "toggle_mute" => {
                if let Some(id) = params.as_u64() {
                    mutate_device_in_array(&mut s.pipewire_snapshot["sinks"], id, |d| {
                        let cur = d["muted"].as_bool().unwrap_or(false);
                        d["muted"] = json!(!cur);
                    });
                    mutate_device_in_array(&mut s.pipewire_snapshot["sources"], id, |d| {
                        let cur = d["muted"].as_bool().unwrap_or(false);
                        d["muted"] = json!(!cur);
                    });
                }
                Ok(s.pipewire_snapshot.clone())
            }
            "set_stream_volume" => {
                if let Some(arr) = params.as_array()
                    && let (Some(id), Some(vol)) = (
                        arr.first().and_then(Value::as_u64),
                        arr.get(1).and_then(Value::as_f64),
                    )
                {
                    let clamped = vol.clamp(0.0, 1.5);
                    let pct = (clamped * 100.0).round() as u64;
                    mutate_device_in_array(&mut s.pipewire_snapshot["streams"], id, |d| {
                        d["volume"] = json!(clamped);
                        d["volume_pct"] = json!(pct);
                    });
                }
                Ok(s.pipewire_snapshot.clone())
            }
            "set_stream_muted" => {
                if let Some(arr) = params.as_array()
                    && let (Some(id), Some(muted)) = (
                        arr.first().and_then(Value::as_u64),
                        arr.get(1).and_then(Value::as_bool),
                    )
                {
                    mutate_device_in_array(&mut s.pipewire_snapshot["streams"], id, |d| {
                        d["muted"] = json!(muted);
                    });
                }
                Ok(s.pipewire_snapshot.clone())
            }
            other => Err(HostError::Unsupported(format!("pipewire.{other}"))),
        }
    }

    fn bluetooth_call(&self, _ext_id: &str, method: &str, params: Value) -> HostResult<Value> {
        let mut s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.bluetooth_calls.push((method.to_owned(), params.clone()));
        if s.fail_bluetooth_methods.contains(method) {
            return Err(HostError::OperationFailed(format!(
                "mock bluetooth failure: {method}"
            )));
        }

        match method {
            "status" | "state" => Ok(s.bluetooth_snapshot.clone()),
            "set_powered" => {
                let powered = params.as_bool().unwrap_or(false);
                if !s.async_bluetooth_mutations
                    && let Some(adapters) = s.bluetooth_snapshot["adapters"].as_array_mut()
                    && let Some(first) = adapters.first_mut()
                {
                    first["powered"] = json!(powered);
                    if !powered {
                        first["discovering"] = json!(false);
                    }
                }
                Ok(json!(powered))
            }
            "set_discovery" => {
                let discovering = params.as_bool().unwrap_or(false);
                if !s.async_bluetooth_mutations
                    && let Some(adapters) = s.bluetooth_snapshot["adapters"].as_array_mut()
                    && let Some(first) = adapters.first_mut()
                {
                    first["discovering"] = json!(discovering);
                }
                Ok(json!(discovering))
            }
            "connect" => {
                if let Some(addr) = params.as_str()
                    && let Some(devs) = s.bluetooth_snapshot["devices"].as_array_mut()
                {
                    for d in devs {
                        if d["address"].as_str() == Some(addr) {
                            d["connected"] = json!(true);
                        }
                    }
                }
                Ok(json!(true))
            }
            "disconnect" => {
                if let Some(addr) = params.as_str()
                    && let Some(devs) = s.bluetooth_snapshot["devices"].as_array_mut()
                {
                    for d in devs {
                        if d["address"].as_str() == Some(addr) {
                            d["connected"] = json!(false);
                        }
                    }
                }
                Ok(json!(true))
            }
            "pair" => {
                if let Some(addr) = params.as_str()
                    && let Some(devs) = s.bluetooth_snapshot["devices"].as_array_mut()
                {
                    for d in devs {
                        if d["address"].as_str() == Some(addr) {
                            d["paired"] = json!(true);
                        }
                    }
                }
                Ok(json!(true))
            }
            "set_trusted" => {
                if let Some(arr) = params.as_array()
                    && let (Some(addr), Some(trusted)) = (
                        arr.first().and_then(Value::as_str),
                        arr.get(1).and_then(Value::as_bool),
                    )
                    && let Some(devs) = s.bluetooth_snapshot["devices"].as_array_mut()
                {
                    for d in devs {
                        if d["address"].as_str() == Some(addr) {
                            d["trusted"] = json!(trusted);
                        }
                    }
                }
                Ok(json!(true))
            }
            "remove" => {
                if let Some(addr) = params.as_str()
                    && let Some(devs) = s.bluetooth_snapshot["devices"].as_array_mut()
                {
                    devs.retain(|d| d["address"].as_str() != Some(addr));
                }
                Ok(json!(true))
            }
            other => Err(HostError::Unsupported(format!("bluetooth.{other}"))),
        }
    }
}

fn sample_pipewire_snapshot() -> Value {
    json!({
        "available": true,
        "default_sink_id": 42,
        "default_source_id": 55,
        "sinks": [
            {
                "id": 42,
                "name": "alsa_output.pci-0000_00_1f.3.analog-stereo",
                "description": "Built-in Speakers",
                "volume": 0.50,
                "volume_pct": 50,
                "muted": false,
                "is_default": true,
                "active_port": "analog-output-speaker",
                "profile": "output:analog-stereo",
                "state": "running"
            },
            {
                "id": 43,
                "name": "bluez_output.AA_BB_CC.1",
                "description": "Sony WH-1000XM5 Headphones",
                "volume": 0.75,
                "volume_pct": 75,
                "muted": false,
                "is_default": false,
                "active_port": "headphone-output",
                "profile": "a2dp-sink",
                "state": "idle"
            }
        ],
        "sources": [
            {
                "id": 55,
                "name": "alsa_input.usb-Shure_MV7-00.mono-fallback",
                "description": "Shure MV7+",
                "volume": 0.80,
                "volume_pct": 80,
                "muted": false,
                "is_default": true,
                "active_port": "mic-in",
                "profile": "input:mono-fallback",
                "state": "running"
            },
            {
                "id": 56,
                "name": "alsa_input.pci-0000_00_1f.3.analog-stereo",
                "description": "Internal Microphone",
                "volume": 0.60,
                "volume_pct": 60,
                "muted": false,
                "is_default": false,
                "active_port": "analog-input-internal-mic",
                "profile": "input:analog-stereo",
                "state": "suspended"
            }
        ],
        "streams": [
            {
                "id": 77,
                "name": "Firefox",
                "description": "Audio Stream",
                "app_name": "Firefox",
                "direction": "playback",
                "volume": 0.85,
                "volume_pct": 85,
                "muted": false,
                "state": "running"
            },
            {
                "id": 78,
                "name": "OBS",
                "description": "Mic Capture",
                "app_name": "OBS Studio",
                "direction": "record",
                "volume": 1.00,
                "volume_pct": 100,
                "muted": false,
                "state": "running"
            }
        ]
    })
}

fn sample_bluetooth_snapshot() -> Value {
    json!({
        "available": true,
        "adapters": [
            {
                "path": "/org/bluez/hci0",
                "alias": "thinkpad",
                "powered": true,
                "discovering": false,
                "discoverable": false
            }
        ],
        "devices": [
            {
                "path": "/org/bluez/hci0/dev_11_22_33_44_55_66",
                "address": "11:22:33:44:55:66",
                "name": "WH-1000XM5",
                "alias": "Sony WH-1000XM5",
                "icon": "audio-headphones",
                "paired": true,
                "trusted": true,
                "connected": true,
                "blocked": false,
                "rssi": -48,
                "battery_pct": 85
            },
            {
                "path": "/org/bluez/hci0/dev_22_33_44_55_66_77",
                "address": "22:33:44:55:66:77",
                "name": "Keychron K2",
                "alias": "Keychron K2",
                "icon": "input-keyboard",
                "paired": true,
                "trusted": true,
                "connected": false,
                "blocked": false,
                "rssi": null,
                "battery_pct": null
            },
            {
                "path": "/org/bluez/hci0/dev_33_44_55_66_77_88",
                "address": "33:44:55:66:77:88",
                "name": "JBL Flip 6",
                "alias": "JBL Flip 6",
                "icon": "audio-speakers",
                "paired": false,
                "trusted": false,
                "connected": false,
                "blocked": false,
                "rssi": -62,
                "battery_pct": null
            }
        ]
    })
}

fn load_extension(host: Arc<MockAudioBtHost>, ext_id: &str) -> ExtensionManager {
    let mut mgr = ExtensionManager::new(host);
    mgr.load_extension_dir(&ext_dir(ext_id), ManifestSource::Bundled)
        .unwrap_or_else(|e| panic!("failed to load {ext_id}: {e}"));
    assert_eq!(
        mgr.extension_status(ext_id),
        Some(&ExtensionStatus::Active),
        "{ext_id} should be active"
    );
    mgr
}

// ============================================================================
// runeshell.audio Tests
// ============================================================================

#[test]
fn audio_manifest_and_zero_idle_timers() {
    let manifest_path = ext_dir(AUDIO_EXT_ID).join("manifest.toml");
    let manifest = ExtensionManifest::from_file(&manifest_path).expect("parse audio manifest");
    assert_eq!(manifest.id, AUDIO_EXT_ID);
    assert!(manifest.has_kind(ExtensionKind::BarWidget));
    assert!(manifest.has_kind(ExtensionKind::Panel));
    assert!(manifest.has_capability(Capability::PipeWire));
    assert!(manifest.has_capability(Capability::Ui));
    assert!(manifest.has_capability(Capability::Ipc));
    assert!(!manifest.has_capability(Capability::Timer));

    let host = MockAudioBtHost::new();
    let mut mgr = load_extension(Arc::clone(&host), AUDIO_EXT_ID);

    assert!(host.ipc_registered().contains(&AUDIO_EXT_ID.to_owned()));
    assert!(
        host.timers_scheduled().is_empty(),
        "runeshell.audio must not schedule idle polling timers on init"
    );

    let bar = mgr
        .render_bar(AUDIO_EXT_ID, &MonitorCtx::default())
        .expect("bar node");
    assert!(matches!(bar, ViewNode::BarIconButton { .. }));

    let panel = mgr
        .render_panel(
            AUDIO_EXT_ID,
            &PanelCtx {
                width: 360.0,
                max_height: 520.0,
                ..PanelCtx::default()
            },
        )
        .expect("panel node");
    assert!(find_by_key(&panel, "audio_panel_root").is_some());
    assert!(
        host.timers_scheduled().is_empty(),
        "runeshell.audio must not schedule idle polling timers after rendering bar or panel"
    );
}

#[test]
fn audio_bar_icons_across_volume_levels_and_tooltip() {
    let host = MockAudioBtHost::new();
    host.set_config(AUDIO_EXT_ID, json!({ "showPercentage": true }));
    let mut mgr = load_extension(Arc::clone(&host), AUDIO_EXT_ID);

    // 50% unmuted -> mid glyph 󰖀
    let bar_mid = mgr
        .render_bar(AUDIO_EXT_ID, &MonitorCtx::default())
        .expect("bar mid");
    match &bar_mid {
        ViewNode::BarIconButton {
            props,
            glyph,
            label,
            ..
        } => {
            assert_eq!(glyph.as_deref(), Some("󰖀"));
            assert_eq!(label.as_deref(), Some("50%"));
            let tip = props.events.tooltip.as_deref().unwrap_or("");
            assert!(tip.contains("Built-in Speakers"), "tooltip: {tip}");
            assert!(tip.contains("50%"), "tooltip: {tip}");
            assert!(tip.contains("Shure MV7+"), "tooltip: {tip}");
            assert!(tip.contains("80%"), "tooltip: {tip}");
        }
        other => panic!("expected BarIconButton, got {other:?}"),
    }

    // 20% unmuted -> low glyph 󰕿
    let mut snap = sample_pipewire_snapshot();
    snap["sinks"][0]["volume"] = json!(0.20);
    snap["sinks"][0]["volume_pct"] = json!(20);
    mgr.on_event("pipewire.changed", snap.clone());
    let bar_low = mgr
        .render_bar(AUDIO_EXT_ID, &MonitorCtx::default())
        .expect("bar low");
    if let ViewNode::BarIconButton { glyph, label, .. } = &bar_low {
        assert_eq!(glyph.as_deref(), Some("󰕿"));
        assert_eq!(label.as_deref(), Some("20%"));
    } else {
        panic!("expected BarIconButton");
    }

    // 85% unmuted -> high glyph 󰕾
    snap["sinks"][0]["volume"] = json!(0.85);
    snap["sinks"][0]["volume_pct"] = json!(85);
    mgr.on_event("pipewire.changed", snap.clone());
    let bar_high = mgr
        .render_bar(AUDIO_EXT_ID, &MonitorCtx::default())
        .expect("bar high");
    if let ViewNode::BarIconButton { glyph, label, .. } = &bar_high {
        assert_eq!(glyph.as_deref(), Some("󰕾"));
        assert_eq!(label.as_deref(), Some("85%"));
    } else {
        panic!("expected BarIconButton");
    }

    // Muted -> 󰖁 and tooltip mentions Muted
    snap["sinks"][0]["muted"] = json!(true);
    mgr.on_event("pipewire.changed", snap);
    let bar_muted = mgr
        .render_bar(AUDIO_EXT_ID, &MonitorCtx::default())
        .expect("bar muted");
    if let ViewNode::BarIconButton { props, glyph, .. } = &bar_muted {
        assert_eq!(glyph.as_deref(), Some("󰖁"));
        let tip = props.events.tooltip.as_deref().unwrap_or("");
        assert!(tip.contains("Muted"), "muted tooltip: {tip}");
    } else {
        panic!("expected BarIconButton");
    }

    // showPercentage = false hides inline percentage label
    mgr.on_config_changed(AUDIO_EXT_ID, json!({ "showPercentage": false }))
        .expect("config changed");
    let bar_compact = mgr
        .render_bar(AUDIO_EXT_ID, &MonitorCtx::default())
        .expect("bar compact");
    if let ViewNode::BarIconButton { label, .. } = &bar_compact {
        assert!(
            label.is_none(),
            "expected no label when showPercentage=false"
        );
    } else {
        panic!("expected BarIconButton");
    }
}

#[test]
fn audio_wheel_clamped_and_middle_click_mute() {
    let host = MockAudioBtHost::new();
    let mut mgr = load_extension(Arc::clone(&host), AUDIO_EXT_ID);
    host.clear_pipewire_calls();

    // Scroll up 1 step from 0.50 -> 0.55
    mgr.on_action(
        AUDIO_EXT_ID,
        "wheel_volume",
        json!({ "direction": "up", "step_y": -1, "steps": -1 }),
    )
    .expect("wheel up");
    assert_eq!(
        host.pipewire_calls().last(),
        Some(&("set_volume".to_owned(), json!([42, 0.55])))
    );

    // Scroll down 1 step from 0.55 -> 0.50
    mgr.on_action(
        AUDIO_EXT_ID,
        "wheel_volume",
        json!({ "direction": "down", "step_y": 1, "steps": 1 }),
    )
    .expect("wheel down");
    assert_eq!(
        host.pipewire_calls().last(),
        Some(&("set_volume".to_owned(), json!([42, 0.5])))
    );

    // Clamp upper bound at 1.50 (150%)
    let mut high_snap = sample_pipewire_snapshot();
    high_snap["sinks"][0]["volume"] = json!(1.48);
    high_snap["sinks"][0]["volume_pct"] = json!(148);
    host.set_pipewire_snapshot(high_snap.clone());
    mgr.on_event("pipewire.changed", high_snap);
    mgr.on_action(AUDIO_EXT_ID, "wheel_volume", json!({ "direction": "up" }))
        .expect("wheel clamp max");
    assert_eq!(
        host.pipewire_calls().last(),
        Some(&("set_volume".to_owned(), json!([42, 1.5])))
    );

    // Clamp lower bound at 0.0
    let mut zero_snap = sample_pipewire_snapshot();
    zero_snap["sinks"][0]["volume"] = json!(0.02);
    zero_snap["sinks"][0]["volume_pct"] = json!(2);
    host.set_pipewire_snapshot(zero_snap.clone());
    mgr.on_event("pipewire.changed", zero_snap);
    mgr.on_action(AUDIO_EXT_ID, "wheel_volume", json!({ "direction": "down" }))
        .expect("wheel clamp min");
    let last_call = host.pipewire_calls().pop().expect("set_volume call");
    assert_eq!(last_call.0, "set_volume");
    let arr = last_call.1.as_array().expect("set_volume args array");
    assert_eq!(arr[0].as_u64(), Some(42));
    assert_eq!(arr[1].as_f64(), Some(0.0));

    // Middle-click mute calls toggle_mute(42)
    host.clear_pipewire_calls();
    mgr.on_action(AUDIO_EXT_ID, "toggle_output_mute", Value::Null)
        .expect("middle-click mute");
    assert_eq!(
        host.pipewire_calls(),
        vec![("toggle_mute".to_owned(), json!(42))]
    );
}

#[test]
fn audio_panel_sections_switching_and_sliders() {
    let host = MockAudioBtHost::new();
    let mut mgr = load_extension(Arc::clone(&host), AUDIO_EXT_ID);
    let panel_ctx = PanelCtx {
        width: 360.0,
        max_height: 520.0,
        ..PanelCtx::default()
    };

    let panel = mgr
        .render_panel(AUDIO_EXT_ID, &panel_ctx)
        .expect("audio panel");
    let texts = collect_all_texts(&panel);
    assert!(texts.iter().any(|t| t == "Sound"), "texts: {texts:?}");
    assert!(texts.iter().any(|t| t == "Output"), "texts: {texts:?}");
    assert!(texts.iter().any(|t| t == "Input"), "texts: {texts:?}");
    assert!(texts.iter().any(|t| t == "App Streams"), "texts: {texts:?}");
    assert!(texts.iter().any(|t| t == "Built-in Speakers"));
    assert!(texts.iter().any(|t| t == "Sony WH-1000XM5 Headphones"));
    assert!(texts.iter().any(|t| t == "Shure MV7+"));
    assert!(texts.iter().any(|t| t == "Firefox"));
    assert!(texts.iter().any(|t| t == "OBS Studio"));

    // Output slider range is 0..150 with 100% baseline tick
    match find_by_key(&panel, "output_volume_slider") {
        Some(ViewNode::Slider {
            min,
            max,
            value,
            ticks,
            ..
        }) => {
            assert!((*min - 0.0).abs() < 1e-6);
            assert!((*max - 150.0).abs() < 1e-6);
            assert!((*value - 50.0).abs() < 1e-6);
            assert!(
                ticks.iter().any(|t| (t.value - 100.0).abs() < 1e-6),
                "output slider should mark 100% baseline"
            );
        }
        other => panic!("expected output_volume_slider, got {other:?}"),
    }

    // Input slider range is 0..100
    match find_by_key(&panel, "input_volume_slider") {
        Some(ViewNode::Slider {
            min, max, value, ..
        }) => {
            assert!((*min - 0.0).abs() < 1e-6);
            assert!((*max - 100.0).abs() < 1e-6);
            assert!((*value - 80.0).abs() < 1e-6);
        }
        other => panic!("expected input_volume_slider, got {other:?}"),
    }

    // Switch default sink & source
    host.clear_pipewire_calls();
    mgr.on_action(AUDIO_EXT_ID, "set_default_sink", json!({ "id": 43 }))
        .expect("set default sink");
    mgr.on_action(AUDIO_EXT_ID, "set_default_source", json!({ "id": 56 }))
        .expect("set default source");
    assert_eq!(
        host.pipewire_calls(),
        vec![
            ("set_default_sink".to_owned(), json!(43)),
            ("set_default_source".to_owned(), json!(56)),
        ]
    );

    // Output slider update (125% -> 1.25 on newly active sink 43)
    host.clear_pipewire_calls();
    mgr.on_action(
        AUDIO_EXT_ID,
        "output_volume_commit",
        json!({ "value": 125 }),
    )
    .expect("output slider commit");
    // Input slider update (65% -> 0.65 on newly active source 56)
    mgr.on_action(AUDIO_EXT_ID, "input_volume_commit", json!({ "value": 65 }))
        .expect("input slider commit");
    // Stream volume & mute update
    mgr.on_action(
        AUDIO_EXT_ID,
        "stream_volume_commit",
        json!({ "id": 77, "value": 40 }),
    )
    .expect("stream slider commit");
    mgr.on_action(AUDIO_EXT_ID, "toggle_stream_mute", json!({ "id": 77 }))
        .expect("stream mute toggle");

    assert_eq!(
        host.pipewire_calls(),
        vec![
            ("set_volume".to_owned(), json!([43, 1.25])),
            ("set_volume".to_owned(), json!([56, 0.65])),
            ("set_stream_volume".to_owned(), json!([77, 0.4])),
            ("set_stream_muted".to_owned(), json!([77, true])),
        ]
    );

    // App Streams section is hidden when no streams exist
    let mut no_streams = sample_pipewire_snapshot();
    no_streams["streams"] = json!([]);
    host.set_pipewire_snapshot(no_streams.clone());
    mgr.on_event("pipewire.changed", no_streams);
    let panel_no_streams = mgr
        .render_panel(AUDIO_EXT_ID, &panel_ctx)
        .expect("panel without streams");
    assert!(find_by_key(&panel_no_streams, "audio_streams_section").is_none());
}

#[test]
fn audio_ipc_commands_and_event_noop_filtering() {
    let host = MockAudioBtHost::new();
    let mut mgr = load_extension(Arc::clone(&host), AUDIO_EXT_ID);
    host.clear_ui_commands();
    host.clear_pipewire_calls();

    // open / close / toggle
    let open_res = mgr.on_ipc(AUDIO_EXT_ID, "open", vec![]).expect("ipc open");
    assert_eq!(open_res["open"], json!(true));
    let close_res = mgr
        .on_ipc(AUDIO_EXT_ID, "close", vec![])
        .expect("ipc close");
    assert_eq!(close_res["open"], json!(false));
    let toggle_res = mgr
        .on_ipc(AUDIO_EXT_ID, "toggle", vec![])
        .expect("ipc toggle");
    assert_eq!(toggle_res["open"], json!(true));

    assert_eq!(
        host.ui_commands(),
        vec![
            UiCommand::OpenPanel {
                panel_id: Some(AUDIO_EXT_ID.to_owned()),
                monitor: None,
            },
            UiCommand::ClosePanel {
                panel_id: Some(AUDIO_EXT_ID.to_owned()),
            },
            UiCommand::TogglePanel {
                panel_id: Some(AUDIO_EXT_ID.to_owned()),
                monitor: None,
            },
        ]
    );

    // volume_up, volume_down, mute, refresh
    let up = mgr
        .on_ipc(AUDIO_EXT_ID, "volume_up", vec![])
        .expect("ipc volume_up");
    assert_eq!(up["volume_pct"], json!(55));
    let down = mgr
        .on_ipc(AUDIO_EXT_ID, "volume_down", vec![])
        .expect("ipc volume_down");
    assert_eq!(down["volume_pct"], json!(50));
    let mute = mgr.on_ipc(AUDIO_EXT_ID, "mute", vec![]).expect("ipc mute");
    assert_eq!(mute["muted"], json!(true));
    let refresh = mgr
        .on_ipc(AUDIO_EXT_ID, "refresh", vec![])
        .expect("ipc refresh");
    assert_eq!(refresh["ok"], json!(true));

    // Identical pipewire.changed event returns false (notified is empty!)
    let rev_before = mgr.state_revision();
    let unchanged = mgr.on_event("pipewire.changed", Value::Null);
    assert!(
        unchanged.is_empty(),
        "no-op pipewire.changed must return false and suppress dirtying"
    );
    assert_eq!(mgr.state_revision(), rev_before);

    // Distinct pipewire.changed event notifies & updates
    let mut updated = sample_pipewire_snapshot();
    updated["sinks"][0]["volume"] = json!(0.90);
    updated["sinks"][0]["volume_pct"] = json!(90);
    let changed = mgr.on_event("pipewire.changed", updated.clone());
    assert_eq!(changed, vec![AUDIO_EXT_ID.to_owned()]);
    assert!(mgr.state_revision() > rev_before);

    // Replaying the exact same payload is again a no-op
    let repeat = mgr.on_event("pipewire.changed", updated);
    assert!(repeat.is_empty());
}

// ============================================================================
// runeshell.bluetooth Tests
// ============================================================================

#[test]
fn bluetooth_manifest_and_zero_idle_timers() {
    let manifest_path = ext_dir(BT_EXT_ID).join("manifest.toml");
    let manifest = ExtensionManifest::from_file(&manifest_path).expect("parse bluetooth manifest");
    assert_eq!(manifest.id, BT_EXT_ID);
    assert!(manifest.has_kind(ExtensionKind::BarWidget));
    assert!(manifest.has_kind(ExtensionKind::Panel));
    assert!(manifest.has_capability(Capability::Bluetooth));
    assert!(manifest.has_capability(Capability::Ui));
    assert!(manifest.has_capability(Capability::Ipc));
    assert!(!manifest.has_capability(Capability::Timer));

    let host = MockAudioBtHost::new();
    let mut mgr = load_extension(Arc::clone(&host), BT_EXT_ID);

    assert!(host.ipc_registered().contains(&BT_EXT_ID.to_owned()));
    assert!(
        host.timers_scheduled().is_empty(),
        "runeshell.bluetooth must not schedule idle polling timers"
    );

    let bar = mgr
        .render_bar(BT_EXT_ID, &MonitorCtx::default())
        .expect("bt bar");
    assert!(matches!(bar, ViewNode::BarIconButton { .. }));
    assert!(host.timers_scheduled().is_empty());
}

#[test]
fn bluetooth_bar_states_off_on_connected_and_tooltips() {
    let host = MockAudioBtHost::new();
    let mut mgr = load_extension(Arc::clone(&host), BT_EXT_ID);

    // Connected state: 󰂱, accent color, battery % badge, tooltip lists connected device + battery
    let bar_conn = mgr
        .render_bar(BT_EXT_ID, &MonitorCtx::default())
        .expect("bar connected");
    match &bar_conn {
        ViewNode::BarIconButton {
            props,
            glyph,
            color,
            label,
            ..
        } => {
            assert_eq!(glyph.as_deref(), Some("󰂱"));
            assert_eq!(color.as_deref(), Some("accent"));
            assert_eq!(label.as_deref(), Some("85%"));
            let tip = props.events.tooltip.as_deref().unwrap_or("");
            assert!(tip.contains("Sony WH-1000XM5"), "tooltip: {tip}");
            assert!(tip.contains("85%"), "tooltip: {tip}");
        }
        other => panic!("expected BarIconButton, got {other:?}"),
    }

    // Powered on, zero connected devices: 󰂯 + "Bluetooth · No devices connected"
    let mut idle_snap = sample_bluetooth_snapshot();
    idle_snap["devices"][0]["connected"] = json!(false);
    mgr.on_event("bluetooth.changed", idle_snap.clone());
    let bar_on = mgr
        .render_bar(BT_EXT_ID, &MonitorCtx::default())
        .expect("bar on");
    match &bar_on {
        ViewNode::BarIconButton {
            props,
            glyph,
            label,
            ..
        } => {
            assert_eq!(glyph.as_deref(), Some("󰂯"));
            assert!(label.is_none());
            assert_eq!(
                props.events.tooltip.as_deref(),
                Some("Bluetooth · No devices connected")
            );
        }
        other => panic!("expected BarIconButton, got {other:?}"),
    }

    // Powered off: 󰂲 + "Bluetooth · Off"
    let mut off_snap = idle_snap;
    off_snap["adapters"][0]["powered"] = json!(false);
    mgr.on_event("bluetooth.changed", off_snap);
    let bar_off = mgr
        .render_bar(BT_EXT_ID, &MonitorCtx::default())
        .expect("bar off");
    match &bar_off {
        ViewNode::BarIconButton { props, glyph, .. } => {
            assert_eq!(glyph.as_deref(), Some("󰂲"));
            assert_eq!(props.events.tooltip.as_deref(), Some("Bluetooth · Off"));
        }
        other => panic!("expected BarIconButton, got {other:?}"),
    }

    // Middle-click toggles adapter power on
    host.clear_bluetooth_calls();
    mgr.on_action(BT_EXT_ID, "toggle_power", Value::Null)
        .expect("middle click power");
    assert!(
        host.bluetooth_calls()
            .iter()
            .any(|(m, p)| m == "set_powered" && p == &json!(true))
    );
}

#[test]
fn bluetooth_panel_sections_device_actions_and_pair_trust_connect_sequence() {
    let host = MockAudioBtHost::new();
    let mut mgr = load_extension(Arc::clone(&host), BT_EXT_ID);
    let panel_ctx = PanelCtx {
        width: 350.0,
        max_height: 520.0,
        ..PanelCtx::default()
    };

    let panel = mgr
        .render_panel(BT_EXT_ID, &panel_ctx)
        .expect("bluetooth panel");
    let texts = collect_all_texts(&panel);
    assert!(texts.iter().any(|t| t == "Bluetooth"), "texts: {texts:?}");
    assert!(texts.iter().any(|t| t == "Connected"), "texts: {texts:?}");
    assert!(texts.iter().any(|t| t == "Paired"), "texts: {texts:?}");
    assert!(texts.iter().any(|t| t == "Available"), "texts: {texts:?}");
    assert!(texts.iter().any(|t| t == "Sony WH-1000XM5"));
    assert!(texts.iter().any(|t| t == "Keychron K2"));
    assert!(texts.iter().any(|t| t == "JBL Flip 6"));

    // Verify battery badge & RSSI metadata & device icons
    assert!(find_by_key(&panel, "bt_battery:11:22:33:44:55:66").is_some());
    if let Some(ViewNode::Text { text, .. }) = find_by_key(&panel, "bt_meta:33:44:55:66:77:88") {
        assert!(text.contains("-62 dBm"), "expected RSSI in meta: {text}");
    } else {
        panic!("expected bt_meta for available device");
    }
    if let Some(ViewNode::Icon { source, .. }) = find_by_key(&panel, "bt_icon:11:22:33:44:55:66") {
        assert_eq!(source, &IconSource::Glyph("󰋋".to_owned()));
    } else {
        panic!("expected headphones icon");
    }
    if let Some(ViewNode::Icon { source, .. }) = find_by_key(&panel, "bt_icon:22:33:44:55:66:77") {
        assert_eq!(source, &IconSource::Glyph("󰌌".to_owned()));
    } else {
        panic!("expected keyboard icon");
    }
    if let Some(ViewNode::Icon { source, .. }) = find_by_key(&panel, "bt_icon:33:44:55:66:77:88") {
        assert_eq!(source, &IconSource::Glyph("󰓃".to_owned()));
    } else {
        panic!("expected speaker icon");
    }

    // Disconnect connected device
    host.clear_bluetooth_calls();
    mgr.on_action(
        BT_EXT_ID,
        "disconnect_device",
        json!({ "address": "11:22:33:44:55:66" }),
    )
    .expect("disconnect");
    assert!(
        host.bluetooth_calls()
            .iter()
            .any(|(m, p)| m == "disconnect" && p == &json!("11:22:33:44:55:66"))
    );

    // Connect paired device
    host.clear_bluetooth_calls();
    mgr.on_action(
        BT_EXT_ID,
        "connect_device",
        json!({ "address": "22:33:44:55:66:77" }),
    )
    .expect("connect");
    assert!(
        host.bluetooth_calls()
            .iter()
            .any(|(m, p)| m == "connect" && p == &json!("22:33:44:55:66:77"))
    );

    // Pair & Connect available device: pair -> set_trusted(true) -> connect
    host.clear_bluetooth_calls();
    mgr.on_action(
        BT_EXT_ID,
        "pair_device",
        json!({ "address": "33:44:55:66:77:88" }),
    )
    .expect("pair device");
    let calls: Vec<(String, Value)> = host
        .bluetooth_calls()
        .into_iter()
        .filter(|(m, _)| m != "status")
        .collect();
    assert_eq!(
        calls,
        vec![
            ("pair".to_owned(), json!("33:44:55:66:77:88")),
            ("set_trusted".to_owned(), json!(["33:44:55:66:77:88", true])),
            ("connect".to_owned(), json!("33:44:55:66:77:88")),
        ]
    );

    // Remove / Forget device
    host.clear_bluetooth_calls();
    mgr.on_action(
        BT_EXT_ID,
        "remove_device",
        json!({ "address": "22:33:44:55:66:77" }),
    )
    .expect("remove device");
    assert!(
        host.bluetooth_calls()
            .iter()
            .any(|(m, p)| m == "remove" && p == &json!("22:33:44:55:66:77"))
    );

    // Scan toggle renders pulsing progress indicator while discovering == true
    host.clear_bluetooth_calls();
    mgr.on_action(BT_EXT_ID, "toggle_scan", Value::Null)
        .expect("start scan");
    assert!(
        host.bluetooth_calls()
            .iter()
            .any(|(m, p)| m == "set_discovery" && p == &json!(true))
    );
    let scanning_panel = mgr
        .render_panel(BT_EXT_ID, &panel_ctx)
        .expect("scanning panel");
    match find_by_key(&scanning_panel, "bt_scan_progress") {
        Some(ViewNode::Progress { pulsing, .. }) => assert!(*pulsing),
        other => panic!("expected pulsing bt_scan_progress, got {other:?}"),
    }
}

#[test]
fn bluetooth_empty_states_off_and_unavailable() {
    let host = MockAudioBtHost::new();
    let panel_ctx = PanelCtx {
        width: 350.0,
        max_height: 520.0,
        ..PanelCtx::default()
    };

    // Bluetooth unavailable
    host.set_bluetooth_snapshot(json!({
        "available": false,
        "adapters": [],
        "devices": []
    }));
    let mut mgr = load_extension(Arc::clone(&host), BT_EXT_ID);
    let unavail_panel = mgr
        .render_panel(BT_EXT_ID, &panel_ctx)
        .expect("unavailable panel");
    assert!(find_by_key(&unavail_panel, "bt_unavailable_state").is_some());
    assert!(
        collect_all_texts(&unavail_panel)
            .iter()
            .any(|t| t.contains("Bluetooth unavailable"))
    );

    // Bluetooth off
    let mut off_snap = sample_bluetooth_snapshot();
    off_snap["adapters"][0]["powered"] = json!(false);
    host.set_bluetooth_snapshot(off_snap.clone());
    mgr.on_event("bluetooth.changed", off_snap);
    let off_panel = mgr.render_panel(BT_EXT_ID, &panel_ctx).expect("off panel");
    assert!(find_by_key(&off_panel, "bt_off_state").is_some());
    assert!(find_by_key(&off_panel, "bt_turn_on_btn").is_some());
    assert!(
        collect_all_texts(&off_panel)
            .iter()
            .any(|t| t.contains("Bluetooth is off"))
    );
}

#[test]
fn bluetooth_event_noop_filtering_ipc_discovery_cleanup_and_destroy() {
    let host = MockAudioBtHost::new();
    let mut mgr = load_extension(Arc::clone(&host), BT_EXT_ID);

    // Identical bluetooth.changed event returns false (no-op)
    let rev_before = mgr.state_revision();
    let noop = mgr.on_event("bluetooth.changed", Value::Null);
    assert!(
        noop.is_empty(),
        "no-op bluetooth.changed must return false and suppress dirtying"
    );
    assert_eq!(mgr.state_revision(), rev_before);

    // Real change notifies
    let mut changed_snap = sample_bluetooth_snapshot();
    changed_snap["devices"][0]["battery_pct"] = json!(70);
    host.set_bluetooth_snapshot(changed_snap.clone());
    let notified = mgr.on_event("bluetooth.changed", changed_snap);
    assert_eq!(notified, vec![BT_EXT_ID.to_owned()]);
    assert!(mgr.state_revision() > rev_before);

    // IPC open auto-starts discovery; IPC close stops it cleanly
    host.clear_bluetooth_calls();
    host.clear_ui_commands();
    let open_res = mgr.on_ipc(BT_EXT_ID, "open", vec![]).expect("ipc open");
    assert_eq!(open_res["open"], json!(true));
    assert!(
        host.bluetooth_calls()
            .iter()
            .any(|(m, p)| m == "set_discovery" && p == &json!(true)),
        "opening panel with autoScanOnOpen=true should start discovery"
    );

    host.clear_bluetooth_calls();
    let close_res = mgr.on_ipc(BT_EXT_ID, "close", vec![]).expect("ipc close");
    assert_eq!(close_res["open"], json!(false));
    assert!(
        host.bluetooth_calls()
            .iter()
            .any(|(m, p)| m == "set_discovery" && p == &json!(false)),
        "closing panel should stop auto-started discovery"
    );

    // IPC power, scan, toggle, refresh
    let scan_on = mgr
        .on_ipc(BT_EXT_ID, "scan", vec![json!(true)])
        .expect("ipc scan on");
    assert_eq!(scan_on["discovering"], json!(true));

    let power_off = mgr
        .on_ipc(BT_EXT_ID, "power", vec![json!(false)])
        .expect("ipc power off");
    assert_eq!(power_off["powered"], json!(false));
    let power_on = mgr
        .on_ipc(BT_EXT_ID, "power", vec![json!(true)])
        .expect("ipc power on");
    assert_eq!(power_on["powered"], json!(true));

    let refresh = mgr
        .on_ipc(BT_EXT_ID, "refresh", vec![])
        .expect("ipc refresh");
    assert_eq!(refresh["ok"], json!(true));

    // destroy() (invoked via reload_extension) stops owned discovery cleanly
    mgr.on_ipc(BT_EXT_ID, "open", vec![]).expect("re-open");
    host.clear_bluetooth_calls();
    mgr.reload_extension(BT_EXT_ID)
        .expect("reload triggers destroy");
    assert!(
        host.bluetooth_calls()
            .iter()
            .any(|(m, p)| m == "set_discovery" && p == &json!(false)),
        "destroy() must stop owned discovery"
    );
}

#[test]
fn audio_unavailable_state_renders_gracefully() {
    let host = MockAudioBtHost::new();
    host.set_pipewire_snapshot(json!({
        "available": false,
        "sinks": [],
        "sources": [],
        "streams": []
    }));
    let mut mgr = load_extension(Arc::clone(&host), AUDIO_EXT_ID);

    let bar = mgr
        .render_bar(AUDIO_EXT_ID, &MonitorCtx::default())
        .expect("bar unavailable");
    match &bar {
        ViewNode::BarIconButton { props, glyph, .. } => {
            assert_eq!(glyph.as_deref(), Some("󰖁"));
            assert_eq!(
                props.events.tooltip.as_deref(),
                Some("Sound · PipeWire unavailable")
            );
        }
        other => panic!("expected BarIconButton, got {other:?}"),
    }

    let panel = mgr
        .render_panel(
            AUDIO_EXT_ID,
            &PanelCtx {
                width: 360.0,
                max_height: 520.0,
                ..PanelCtx::default()
            },
        )
        .expect("panel unavailable");
    assert!(find_by_key(&panel, "audio_unavailable_state").is_some());
    assert!(
        collect_all_texts(&panel)
            .iter()
            .any(|t| t.contains("PipeWire unavailable"))
    );
}

#[test]
fn bluetooth_device_type_icons_multi_badge_and_external_discovery() {
    let host = MockAudioBtHost::new();
    host.set_bluetooth_snapshot(json!({
        "available": true,
        "adapters": [
            {
                "path": "/org/bluez/hci0",
                "alias": "desktop",
                "powered": true,
                "discovering": true,
                "discoverable": false
            }
        ],
        "devices": [
            {
                "path": "/org/bluez/hci0/dev_AA",
                "address": "AA:00:00:00:00:01",
                "name": "MX Master 3S",
                "alias": "MX Master 3S",
                "icon": "input-mouse",
                "paired": true,
                "trusted": true,
                "connected": true,
                "blocked": false,
                "battery_pct": 60
            },
            {
                "path": "/org/bluez/hci0/dev_BB",
                "address": "AA:00:00:00:00:02",
                "name": "DualSense Wireless Controller",
                "alias": "DualSense",
                "icon": "input-gaming",
                "paired": true,
                "trusted": true,
                "connected": true,
                "blocked": false,
                "battery_pct": 40
            },
            {
                "path": "/org/bluez/hci0/dev_CC",
                "address": "AA:00:00:00:00:03",
                "name": "Pixel 9",
                "alias": "Pixel 9",
                "icon": "phone",
                "paired": true,
                "trusted": true,
                "connected": false,
                "blocked": false
            },
            {
                "path": "/org/bluez/hci0/dev_DD",
                "address": "AA:00:00:00:00:04",
                "name": "Mystery Gadget",
                "alias": "Mystery Gadget",
                "icon": null,
                "paired": false,
                "trusted": false,
                "connected": false,
                "blocked": false,
                "rssi": -72
            }
        ]
    }));
    let mut mgr = load_extension(Arc::clone(&host), BT_EXT_ID);

    // 2 connected devices -> bar badge shows count "2" and tooltip lists both with battery %
    let bar = mgr
        .render_bar(BT_EXT_ID, &MonitorCtx::default())
        .expect("bar multi connected");
    match &bar {
        ViewNode::BarIconButton {
            props,
            glyph,
            label,
            ..
        } => {
            assert_eq!(glyph.as_deref(), Some("󰂱"));
            assert_eq!(label.as_deref(), Some("2"));
            let tip = props.events.tooltip.as_deref().unwrap_or("");
            assert!(tip.contains("MX Master 3S · 60%"), "tooltip: {tip}");
            assert!(tip.contains("DualSense · 40%"), "tooltip: {tip}");
        }
        other => panic!("expected BarIconButton, got {other:?}"),
    }

    // Panel shows mouse, controller, phone, and generic icons
    let panel = mgr
        .render_panel(
            BT_EXT_ID,
            &PanelCtx {
                width: 350.0,
                max_height: 520.0,
                ..PanelCtx::default()
            },
        )
        .expect("panel icons");
    if let Some(ViewNode::Icon { source, .. }) = find_by_key(&panel, "bt_icon:AA:00:00:00:00:01") {
        assert_eq!(source, &IconSource::Glyph("󰍽".to_owned()));
    } else {
        panic!("expected mouse icon");
    }
    if let Some(ViewNode::Icon { source, .. }) = find_by_key(&panel, "bt_icon:AA:00:00:00:00:02") {
        assert_eq!(source, &IconSource::Glyph("󰊴".to_owned()));
    } else {
        panic!("expected controller icon");
    }
    if let Some(ViewNode::Icon { source, .. }) = find_by_key(&panel, "bt_icon:AA:00:00:00:00:03") {
        assert_eq!(source, &IconSource::Glyph("󰏲".to_owned()));
    } else {
        panic!("expected phone icon");
    }
    if let Some(ViewNode::Icon { source, .. }) = find_by_key(&panel, "bt_icon:AA:00:00:00:00:04") {
        assert_eq!(source, &IconSource::Glyph("󰂯".to_owned()));
    } else {
        panic!("expected generic icon");
    }

    // Discovery was ALREADY running externally before opening panel -> closing must NOT stop it
    host.clear_bluetooth_calls();
    mgr.on_ipc(BT_EXT_ID, "open", vec![]).expect("open");
    mgr.on_ipc(BT_EXT_ID, "close", vec![]).expect("close");
    assert!(
        !host
            .bluetooth_calls()
            .iter()
            .any(|(m, _)| m == "set_discovery"),
        "closing panel must not stop discovery owned by another client"
    );

    // When discovery is started by panel open, host outside-click close (panel_open=false in render_bar) stops it
    let mut idle = sample_bluetooth_snapshot();
    idle["adapters"][0]["discovering"] = json!(false);
    host.set_bluetooth_snapshot(idle.clone());
    mgr.on_event("bluetooth.changed", idle);

    mgr.on_action(BT_EXT_ID, "toggle_panel", json!({ "monitor": "DP-1" }))
        .expect("open via bar click");
    mgr.render_bar(
        BT_EXT_ID,
        &MonitorCtx {
            monitor_name: "DP-1".to_owned(),
            panel_open: true,
            ..MonitorCtx::default()
        },
    );
    host.clear_bluetooth_calls();
    mgr.render_bar(
        BT_EXT_ID,
        &MonitorCtx {
            monitor_name: "DP-1".to_owned(),
            panel_open: false,
            ..MonitorCtx::default()
        },
    );
    assert!(
        host.bluetooth_calls()
            .iter()
            .any(|(m, p)| m == "set_discovery" && p == &json!(false)),
        "closing panel externally should stop owned discovery"
    );
}

#[test]
fn audio_slider_dedup_rollback_cli_ipc_and_styling_tokens() {
    let host = MockAudioBtHost::new();
    let mut mgr = load_extension(Arc::clone(&host), AUDIO_EXT_ID);

    // Per-monitor active highlight tracks monitor_ctx.panel_open, not global panel_open
    let bar_open = mgr
        .render_bar(
            AUDIO_EXT_ID,
            &MonitorCtx {
                monitor_name: "DP-1".to_owned(),
                panel_open: true,
                ..MonitorCtx::default()
            },
        )
        .expect("bar open on DP-1");
    let bar_closed = mgr
        .render_bar(
            AUDIO_EXT_ID,
            &MonitorCtx {
                monitor_name: "HDMI-1".to_owned(),
                panel_open: false,
                ..MonitorCtx::default()
            },
        )
        .expect("bar closed on HDMI-1");
    assert!(matches!(
        bar_open,
        ViewNode::BarIconButton { active: true, .. }
    ));
    assert!(matches!(
        bar_closed,
        ViewNode::BarIconButton { active: false, .. }
    ));

    // Active sink pill uses readable text.inverse on accent bg
    let panel = mgr
        .render_panel(
            AUDIO_EXT_ID,
            &PanelCtx {
                width: 360.0,
                max_height: 520.0,
                ..PanelCtx::default()
            },
        )
        .expect("audio panel");
    match find_by_key(&panel, "sink_active_pill:42") {
        Some(ViewNode::Box {
            props, children, ..
        }) => {
            assert_eq!(props.style.bg.as_deref(), Some("accent"));
            let inner = children.first().expect("active pill text");
            assert_eq!(
                node_props(inner).style.color.as_deref(),
                Some("text.inverse")
            );
        }
        other => panic!("expected sink_active_pill:42 Box, got {other:?}"),
    }

    // Slider on_change + on_commit at the same value issues only ONE PipeWire call
    host.clear_pipewire_calls();
    mgr.on_action(AUDIO_EXT_ID, "output_volume_change", json!({ "value": 80 }))
        .expect("output change");
    mgr.on_action(AUDIO_EXT_ID, "output_volume_commit", json!({ "value": 80 }))
        .expect("output commit");
    mgr.on_action(AUDIO_EXT_ID, "input_volume_change", json!({ "value": 60 }))
        .expect("input change");
    mgr.on_action(AUDIO_EXT_ID, "input_volume_commit", json!({ "value": 60 }))
        .expect("input commit");
    mgr.on_action(
        AUDIO_EXT_ID,
        "stream_volume_change",
        json!({ "id": 77, "value": 55 }),
    )
    .expect("stream change");
    mgr.on_action(
        AUDIO_EXT_ID,
        "stream_volume_commit",
        json!({ "id": 77, "value": 55 }),
    )
    .expect("stream commit");
    assert_eq!(
        host.pipewire_calls(),
        vec![
            ("set_volume".to_owned(), json!([42, 0.8])),
            ("set_volume".to_owned(), json!([55, 0.6])),
            ("set_stream_volume".to_owned(), json!([77, 0.55])),
        ],
        "pointer release on_change + on_commit must deduplicate redundant PipeWire writes"
    );

    // Failed PipeWire mutations must not leave corrupted optimistic state
    host.set_fail_pipewire_method("set_volume", true);
    host.set_fail_pipewire_method("toggle_mute", true);
    host.set_fail_pipewire_method("set_default_sink", true);
    let failed_up = mgr
        .on_ipc(AUDIO_EXT_ID, "volume_up", vec![])
        .expect("ipc failed volume_up");
    assert_eq!(failed_up["ok"], json!(false));
    assert_eq!(failed_up["volume_pct"], json!(80));

    mgr.on_action(AUDIO_EXT_ID, "toggle_output_mute", Value::Null)
        .expect("failed mute");
    mgr.on_action(AUDIO_EXT_ID, "set_default_sink", json!({ "id": 43 }))
        .expect("failed sink switch");
    let status_after_fail = mgr
        .on_ipc(AUDIO_EXT_ID, "status", vec![])
        .expect("status after fail");
    assert_eq!(status_after_fail["output_volume_pct"], json!(80));
    assert_eq!(status_after_fail["output_muted"], json!(false));
    assert_eq!(status_after_fail["default_sink_id"], json!(42));

    host.set_fail_pipewire_method("set_volume", false);
    host.set_fail_pipewire_method("toggle_mute", false);
    host.set_fail_pipewire_method("set_default_sink", false);

    // CLI string arguments in IPC mute & volume_up/volume_down
    host.clear_pipewire_calls();
    let mute_on = mgr
        .on_ipc(AUDIO_EXT_ID, "mute", vec![json!("true")])
        .expect("ipc mute string true");
    assert_eq!(mute_on["ok"], json!(true));
    assert_eq!(mute_on["muted"], json!(true));
    let mute_off = mgr
        .on_ipc(AUDIO_EXT_ID, "mute", vec![json!("false")])
        .expect("ipc mute string false");
    assert_eq!(mute_off["ok"], json!(true));
    assert_eq!(mute_off["muted"], json!(false));

    let up_str = mgr
        .on_ipc(AUDIO_EXT_ID, "volume_up", vec![json!("10")])
        .expect("ipc volume_up string 10");
    assert_eq!(up_str["ok"], json!(true));
    assert_eq!(up_str["volume_pct"], json!(90));

    let down_str = mgr
        .on_ipc(AUDIO_EXT_ID, "volume_down", vec![json!("0.15")])
        .expect("ipc volume_down string 0.15");
    assert_eq!(down_str["ok"], json!(true));
    assert_eq!(down_str["volume_pct"], json!(75));
}

#[test]
fn bluetooth_optimistic_async_bluez_discovery_and_render_bar_race() {
    let host = MockAudioBtHost::new();
    // Simulate real BlueZ async PropertiesChanged: set_discovery/set_powered do NOT immediately mutate snapshot
    host.set_async_bluetooth_mutations(true);
    let mut mgr = load_extension(Arc::clone(&host), BT_EXT_ID);

    // Verify battery badge uses valid "surface" token (never "surface.base")
    let initial_panel = mgr
        .render_panel(
            BT_EXT_ID,
            &PanelCtx {
                width: 350.0,
                max_height: 520.0,
                ..PanelCtx::default()
            },
        )
        .expect("bt panel");
    match find_by_key(&initial_panel, "bt_battery:11:22:33:44:55:66") {
        Some(ViewNode::Box { props, .. }) => {
            assert_eq!(props.style.bg.as_deref(), Some("surface"));
        }
        other => panic!("expected battery badge Box, got {other:?}"),
    }

    // Open panel -> starts discovery optimistically even though snapshot still reports discovering=false
    host.clear_bluetooth_calls();
    mgr.on_action(BT_EXT_ID, "toggle_panel", json!({ "monitor": "DP-1" }))
        .expect("open panel");
    assert!(
        host.bluetooth_calls()
            .iter()
            .any(|(m, p)| m == "set_discovery" && p == &json!(true))
    );
    // set_discovery must NOT immediately poll stale status() afterwards
    assert_eq!(
        host.bluetooth_calls().last(),
        Some(&("set_discovery".to_owned(), json!(true)))
    );

    // Panel renders pulsing scan bar optimistically
    let open_panel = mgr
        .render_panel(
            BT_EXT_ID,
            &PanelCtx {
                width: 350.0,
                max_height: 520.0,
                ..PanelCtx::default()
            },
        )
        .expect("open panel");
    assert!(find_by_key(&open_panel, "bt_scan_progress").is_some());

    // Race check: render_bar with panel_open=false BEFORE host opens popout must NOT stop discovery!
    host.clear_bluetooth_calls();
    let bar_pre = mgr
        .render_bar(
            BT_EXT_ID,
            &MonitorCtx {
                monitor_name: "DP-1".to_owned(),
                panel_open: false,
                ..MonitorCtx::default()
            },
        )
        .expect("pre-open render_bar");
    assert!(matches!(
        bar_pre,
        ViewNode::BarIconButton { active: false, .. }
    ));
    assert!(
        !host
            .bluetooth_calls()
            .iter()
            .any(|(m, _)| m == "set_discovery"),
        "render_bar before host marks panel_open=true must not stop owned discovery"
    );

    // Host opens popout on DP-1 (active=true on DP-1, active=false on HDMI-1)
    let bar_dp1_open = mgr
        .render_bar(
            BT_EXT_ID,
            &MonitorCtx {
                monitor_name: "DP-1".to_owned(),
                panel_open: true,
                ..MonitorCtx::default()
            },
        )
        .expect("DP-1 open");
    let bar_hdmi_closed = mgr
        .render_bar(
            BT_EXT_ID,
            &MonitorCtx {
                monitor_name: "HDMI-1".to_owned(),
                panel_open: false,
                ..MonitorCtx::default()
            },
        )
        .expect("HDMI-1 closed");
    assert!(matches!(
        bar_dp1_open,
        ViewNode::BarIconButton { active: true, .. }
    ));
    assert!(matches!(
        bar_hdmi_closed,
        ViewNode::BarIconButton { active: false, .. }
    ));
    assert!(host.bluetooth_calls().is_empty());

    // Host closes popout on DP-1 (true -> false) -> owned discovery is cleanly stopped even if snapshot was stale!
    mgr.render_bar(
        BT_EXT_ID,
        &MonitorCtx {
            monitor_name: "DP-1".to_owned(),
            panel_open: false,
            ..MonitorCtx::default()
        },
    );
    assert!(
        host.bluetooth_calls()
            .iter()
            .any(|(m, p)| m == "set_discovery" && p == &json!(false)),
        "true -> false host close must stop owned discovery"
    );

    // Optimistic set_powered(false) persists without being overwritten by stale snapshot
    host.clear_bluetooth_calls();
    let pow_res = mgr
        .on_ipc(BT_EXT_ID, "power", vec![json!(false)])
        .expect("ipc power off");
    assert_eq!(pow_res["ok"], json!(true));
    assert_eq!(pow_res["powered"], json!(false));
    assert_eq!(
        host.bluetooth_calls(),
        vec![("set_powered".to_owned(), json!(false))],
        "set_powered must not immediately poll stale status()"
    );
}

#[test]
fn bluetooth_action_error_handling_and_status_banner() {
    let host = MockAudioBtHost::new();
    let mut mgr = load_extension(Arc::clone(&host), BT_EXT_ID);
    let panel_ctx = PanelCtx {
        width: 350.0,
        max_height: 520.0,
        ..PanelCtx::default()
    };

    // Failure in set_trusted during pair_device must abort before connect() and show banner
    host.set_fail_bluetooth_method("set_trusted", true);
    host.clear_bluetooth_calls();
    mgr.on_action(
        BT_EXT_ID,
        "pair_device",
        json!({ "address": "33:44:55:66:77:88" }),
    )
    .expect("pair with trust failure");
    let non_status_calls: Vec<String> = host
        .bluetooth_calls()
        .into_iter()
        .filter(|(m, _)| m != "status")
        .map(|(m, _)| m)
        .collect();
    assert_eq!(
        non_status_calls,
        vec!["pair".to_owned(), "set_trusted".to_owned()],
        "pair_device must not call connect() when set_trusted() fails"
    );

    let panel_trust_err = mgr
        .render_panel(BT_EXT_ID, &panel_ctx)
        .expect("panel with trust error");
    assert!(find_by_key(&panel_trust_err, "bt_status_banner").is_some());
    if let Some(ViewNode::Text { text, .. }) = find_by_key(&panel_trust_err, "bt_status_message") {
        assert!(text.contains("failed to trust"), "status message: {text}");
    } else {
        panic!("expected bt_status_message text");
    }

    // Failure in connect during pair_device surfaces actionable message
    host.set_fail_bluetooth_method("set_trusted", false);
    host.set_fail_bluetooth_method("connect", true);
    mgr.on_action(
        BT_EXT_ID,
        "pair_device",
        json!({ "address": "33:44:55:66:77:88" }),
    )
    .expect("pair with connect failure");
    let panel_conn_err = mgr
        .render_panel(BT_EXT_ID, &panel_ctx)
        .expect("panel with connect error");
    if let Some(ViewNode::Text { text, .. }) = find_by_key(&panel_conn_err, "bt_status_message") {
        assert!(text.contains("failed to connect"), "status message: {text}");
    } else {
        panic!("expected bt_status_message text");
    }

    // Failure in connect_device shows error, then closing panel clears status banner
    mgr.on_action(
        BT_EXT_ID,
        "connect_device",
        json!({ "address": "22:33:44:55:66:77" }),
    )
    .expect("connect failure");
    let panel_dev_err = mgr
        .render_panel(BT_EXT_ID, &panel_ctx)
        .expect("panel with device connect error");
    if let Some(ViewNode::Text { text, .. }) = find_by_key(&panel_dev_err, "bt_status_message") {
        assert!(text.contains("Keychron K2"), "status message: {text}");
    } else {
        panic!("expected bt_status_message text");
    }

    mgr.on_ipc(BT_EXT_ID, "close", vec![]).expect("ipc close");
    let panel_cleared = mgr
        .render_panel(BT_EXT_ID, &panel_ctx)
        .expect("panel after close");
    assert!(
        find_by_key(&panel_cleared, "bt_status_banner").is_none(),
        "closing panel should clear bt_status_banner"
    );
}

#[test]
fn bluetooth_filters_unnamed_mac_and_uuid_ble_beacons_from_available() {
    let host = MockAudioBtHost::new();
    host.set_bluetooth_snapshot(json!({
        "available": true,
        "adapters": [
            {
                "path": "/org/bluez/hci0",
                "alias": "desktop",
                "powered": true,
                "discovering": true,
                "discoverable": false
            }
        ],
        "devices": [
            {
                "path": "/org/bluez/hci0/dev_1",
                "address": "AA:BB:CC:DD:EE:01",
                "name": "",
                "alias": "AA-BB-CC-DD-EE-01",
                "paired": false,
                "trusted": false,
                "connected": false,
                "blocked": false,
                "rssi": -50
            },
            {
                "path": "/org/bluez/hci0/dev_2",
                "address": "AA:BB:CC:DD:EE:02",
                "name": "550e8400-e29b-41d4-a716-446655440000",
                "alias": "550e8400-e29b-41d4-a716-446655440000",
                "paired": false,
                "trusted": false,
                "connected": false,
                "blocked": false,
                "rssi": -55
            },
            {
                "path": "/org/bluez/hci0/dev_3",
                "address": "AA:BB:CC:DD:EE:03",
                "name": "Sony WH-1000XM5",
                "alias": "Sony WH-1000XM5",
                "paired": false,
                "trusted": false,
                "connected": false,
                "blocked": false,
                "rssi": -61
            },
            {
                "path": "/org/bluez/hci0/dev_4",
                "address": "AA:BB:CC:DD:EE:04",
                "name": "",
                "alias": "AA-BB-CC-DD-EE-04",
                "paired": true,
                "trusted": true,
                "connected": false,
                "blocked": false
            }
        ]
    }));

    let mut mgr = load_extension(Arc::clone(&host), BT_EXT_ID);
    let panel = mgr
        .render_panel(
            BT_EXT_ID,
            &PanelCtx {
                width: 322.0,
                max_height: 520.0,
                ..PanelCtx::default()
            },
        )
        .expect("render bluetooth panel");

    assert!(
        find_by_key(&panel, "bt_dev_available:AA:BB:CC:DD:EE:01").is_none(),
        "unnamed MAC-only BLE beacon must be hidden from Available"
    );
    assert!(
        find_by_key(&panel, "bt_dev_available:AA:BB:CC:DD:EE:02").is_none(),
        "UUID-only BLE beacon must be hidden from Available"
    );
    assert!(
        find_by_key(&panel, "bt_dev_available:AA:BB:CC:DD:EE:03").is_some(),
        "named available device must appear in Available"
    );
    assert!(
        find_by_key(&panel, "bt_dev_paired:AA:BB:CC:DD:EE:04").is_some(),
        "paired device must remain visible even if alias is a MAC address"
    );
}
