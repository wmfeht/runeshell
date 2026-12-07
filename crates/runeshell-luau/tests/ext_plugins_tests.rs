use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use runeshell_luau::{
    Capability, ExtensionKind, ExtensionManager, ExtensionStatus, HostBridge, HostError,
    HostResult, Justify, ManifestSource, MonitorCtx, OverlayCtx, OverlayInputMode, PanelCtx,
    ProcessRunOutput, ProcessRunRequest, ProcessSpawnRequest, ServiceDomain, TimerSpec, UiCommand,
    ViewNode, XdgPaths,
};
use serde_json::json;

// ============================================================================
// Binary OpenRGB v0-v4 Packet Builder & Decoder Helpers
// ============================================================================

const PKT_REQUEST_CONTROLLER_COUNT: u32 = 0;
const PKT_REQUEST_CONTROLLER_DATA: u32 = 1;
const PKT_REQUEST_PROTOCOL_VERSION: u32 = 40;
const PKT_SET_CLIENT_NAME: u32 = 50;
const PKT_DEVICE_LIST_UPDATED: u32 = 100;
const PKT_RGBCONTROLLER_UPDATELEDS: u32 = 1050;
const PKT_RGBCONTROLLER_UPDATEMODE: u32 = 1101;
const PKT_RGBCONTROLLER_SAVEMODE: u32 = 1102;

const MODE_FLAG_HAS_SPEED: u32 = 1 << 0;
const MODE_FLAG_HAS_BRIGHTNESS: u32 = 1 << 4;
const MODE_FLAG_HAS_PER_LED_COLOR: u32 = 1 << 5;
const MODE_FLAG_HAS_MODE_SPECIFIC_COLOR: u32 = 1 << 6;
const MODE_FLAG_MANUAL_SAVE: u32 = 1 << 8;

const MODE_COLORS_NONE: u32 = 0;
const MODE_COLORS_PER_LED: u32 = 1;
const MODE_COLORS_MODE_SPECIFIC: u32 = 2;

fn pack_orgb_packet(dev_idx: u32, pkt_id: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(16 + payload.len());
    out.extend_from_slice(b"ORGB");
    out.extend_from_slice(&dev_idx.to_le_bytes());
    out.extend_from_slice(&pkt_id.to_le_bytes());
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

fn unpack_orgb_packet(bytes: &[u8]) -> (u32, u32, Vec<u8>) {
    assert!(bytes.len() >= 16, "packet shorter than 16-byte ORGB header");
    assert_eq!(&bytes[0..4], b"ORGB", "invalid OpenRGB magic");
    let dev_idx = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    let pkt_id = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    let size = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]) as usize;
    assert_eq!(bytes.len(), 16 + size, "payload size mismatch");
    (dev_idx, pkt_id, bytes[16..].to_vec())
}

fn push_orgb_str(buf: &mut Vec<u8>, s: &str) {
    let raw_len = (s.len() + 1) as u16;
    buf.extend_from_slice(&raw_len.to_le_bytes());
    buf.extend_from_slice(s.as_bytes());
    buf.push(0);
}

fn push_orgb_color(buf: &mut Vec<u8>, r: u8, g: u8, b: u8) {
    buf.extend_from_slice(&[r, g, b, 0]);
}

#[derive(Clone)]
struct MockModeSpec {
    name: String,
    value: i32,
    flags: u32,
    speed_min: u32,
    speed_max: u32,
    brightness_min: u32,
    brightness_max: u32,
    colors_min: u32,
    colors_max: u32,
    speed: u32,
    brightness: u32,
    direction: u32,
    color_mode: u32,
    colors: Vec<(u8, u8, u8)>,
}

#[derive(Clone)]
struct MockDeviceSpec {
    dev_type: i32,
    name: String,
    vendor: String,
    active_mode: i32,
    modes: Vec<MockModeSpec>,
    led_count: u16,
    led_colors: Vec<(u8, u8, u8)>,
}

fn encode_controller_data(dev: &MockDeviceSpec, version: u32) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&dev.dev_type.to_le_bytes());
    push_orgb_str(&mut body, &dev.name);
    if version >= 1 {
        push_orgb_str(&mut body, &dev.vendor);
    }
    push_orgb_str(&mut body, "Mock OpenRGB device");
    push_orgb_str(&mut body, "1.0");
    push_orgb_str(&mut body, "SN-001");
    push_orgb_str(&mut body, "HID: /dev/hidraw0");

    body.extend_from_slice(&(dev.modes.len() as u16).to_le_bytes());
    body.extend_from_slice(&dev.active_mode.to_le_bytes());
    for m in &dev.modes {
        push_orgb_str(&mut body, &m.name);
        body.extend_from_slice(&m.value.to_le_bytes());
        body.extend_from_slice(&m.flags.to_le_bytes());
        body.extend_from_slice(&m.speed_min.to_le_bytes());
        body.extend_from_slice(&m.speed_max.to_le_bytes());
        if version >= 3 {
            body.extend_from_slice(&m.brightness_min.to_le_bytes());
            body.extend_from_slice(&m.brightness_max.to_le_bytes());
        }
        body.extend_from_slice(&m.colors_min.to_le_bytes());
        body.extend_from_slice(&m.colors_max.to_le_bytes());
        body.extend_from_slice(&m.speed.to_le_bytes());
        if version >= 3 {
            body.extend_from_slice(&m.brightness.to_le_bytes());
        }
        body.extend_from_slice(&m.direction.to_le_bytes());
        body.extend_from_slice(&m.color_mode.to_le_bytes());
        body.extend_from_slice(&(m.colors.len() as u16).to_le_bytes());
        for &(r, g, b) in &m.colors {
            push_orgb_color(&mut body, r, g, b);
        }
    }

    // One zone with one v4 segment
    body.extend_from_slice(&1u16.to_le_bytes());
    push_orgb_str(&mut body, "Main Zone");
    body.extend_from_slice(&1i32.to_le_bytes()); // linear
    body.extend_from_slice(&(dev.led_count as u32).to_le_bytes());
    body.extend_from_slice(&(dev.led_count as u32).to_le_bytes());
    body.extend_from_slice(&(dev.led_count as u32).to_le_bytes());
    body.extend_from_slice(&0u16.to_le_bytes()); // matrix_len = 0
    if version >= 4 {
        body.extend_from_slice(&1u16.to_le_bytes()); // 1 segment
        push_orgb_str(&mut body, "Seg 0");
        body.extend_from_slice(&1i32.to_le_bytes());
        body.extend_from_slice(&0u32.to_le_bytes());
        body.extend_from_slice(&(dev.led_count as u32).to_le_bytes());
    }

    body.extend_from_slice(&dev.led_count.to_le_bytes());
    for i in 0..dev.led_count {
        push_orgb_str(&mut body, &format!("LED {i}"));
        body.extend_from_slice(&(i as u32).to_le_bytes());
    }

    body.extend_from_slice(&(dev.led_colors.len() as u16).to_le_bytes());
    for &(r, g, b) in &dev.led_colors {
        push_orgb_color(&mut body, r, g, b);
    }

    let total = (body.len() + 4) as u32;
    let mut payload = Vec::with_capacity(body.len() + 4);
    payload.extend_from_slice(&total.to_le_bytes());
    payload.extend_from_slice(&body);
    payload
}

fn sample_openrgb_devices() -> Vec<MockDeviceSpec> {
    vec![
        MockDeviceSpec {
            dev_type: 5, // keyboard
            name: "SteelSeries Apex Pro TKL".to_owned(),
            vendor: "SteelSeries".to_owned(),
            active_mode: 0,
            modes: vec![
                MockModeSpec {
                    name: "Direct".to_owned(),
                    value: 0,
                    flags: MODE_FLAG_HAS_SPEED
                        | MODE_FLAG_HAS_BRIGHTNESS
                        | MODE_FLAG_HAS_PER_LED_COLOR
                        | MODE_FLAG_MANUAL_SAVE,
                    speed_min: 0,
                    speed_max: 100,
                    brightness_min: 0,
                    brightness_max: 100,
                    colors_min: 0,
                    colors_max: 0,
                    speed: 50,
                    brightness: 80,
                    direction: 0,
                    color_mode: MODE_COLORS_PER_LED,
                    colors: vec![],
                },
                MockModeSpec {
                    name: "Static".to_owned(),
                    value: 1,
                    flags: MODE_FLAG_HAS_MODE_SPECIFIC_COLOR | MODE_FLAG_MANUAL_SAVE,
                    speed_min: 0,
                    speed_max: 0,
                    brightness_min: 0,
                    brightness_max: 0,
                    colors_min: 1,
                    colors_max: 1,
                    speed: 0,
                    brightness: 0,
                    direction: 0,
                    color_mode: MODE_COLORS_MODE_SPECIFIC,
                    colors: vec![(0x00, 0xff, 0x00)],
                },
                MockModeSpec {
                    name: "Off".to_owned(),
                    value: 2,
                    flags: 0,
                    speed_min: 0,
                    speed_max: 0,
                    brightness_min: 0,
                    brightness_max: 0,
                    colors_min: 0,
                    colors_max: 0,
                    speed: 0,
                    brightness: 0,
                    direction: 0,
                    color_mode: MODE_COLORS_NONE,
                    colors: vec![],
                },
            ],
            led_count: 3,
            led_colors: vec![(0xff, 0x00, 0x00); 3],
        },
        MockDeviceSpec {
            dev_type: 1, // dram
            name: "Corsair Vengeance".to_owned(),
            vendor: "Corsair".to_owned(),
            active_mode: 0,
            modes: vec![MockModeSpec {
                name: "Direct".to_owned(),
                value: 0,
                flags: MODE_FLAG_HAS_SPEED | MODE_FLAG_HAS_PER_LED_COLOR,
                // Inverted range: 255 = slowest, 0 = fastest
                speed_min: 255,
                speed_max: 0,
                brightness_min: 0,
                brightness_max: 0,
                colors_min: 0,
                colors_max: 0,
                speed: 128,
                brightness: 0,
                direction: 0,
                color_mode: MODE_COLORS_PER_LED,
                colors: vec![],
            }],
            led_count: 2,
            led_colors: vec![(0xff, 0x00, 0x00); 2],
        },
    ]
}

// ============================================================================
// Mock HostBridge (Interactive OpenRGB Binary Server + FS + Hyprland + UI)
// ============================================================================

enum OpenRgbMode {
    RefuseConnect,
    RawReplies(Vec<Result<Vec<u8>, String>>),
    Server {
        protocol_version: u32,
        timeout_version_probe: bool,
        inject_device_list_updated_once: bool,
        devices: Vec<MockDeviceSpec>,
    },
}

struct TestHostState {
    configs: HashMap<String, serde_json::Value>,
    theme_tokens: serde_json::Value,
    ui_commands: Vec<(String, UiCommand)>,
    ipc_registered: Vec<(String, String)>,
    timers: Vec<(String, TimerSpec)>,
    files: HashMap<String, Vec<u8>>,
    watched_files: Vec<(String, String, String)>,
    hyprland_calls: Vec<(String, serde_json::Value)>,
    process_spawns: Vec<ProcessSpawnRequest>,
    openrgb_binary_installed: bool,
    openrgb_mode: OpenRgbMode,
    tcp_sent_packets: Vec<Vec<u8>>,
    tcp_rx_queue: VecDeque<Result<Vec<u8>, String>>,
    tcp_max_chunk: Option<usize>,
    negotiated_version: u32,
}

impl Default for TestHostState {
    fn default() -> Self {
        Self {
            configs: HashMap::new(),
            theme_tokens: json!({
                "accent": "#6b7a8f",
                "bar.bg": "#1a1b26",
                "bar.fg": "#c0caf5",
                "urgent": "#f7768e",
            }),
            ui_commands: Vec::new(),
            ipc_registered: Vec::new(),
            timers: Vec::new(),
            files: HashMap::new(),
            watched_files: Vec::new(),
            hyprland_calls: Vec::new(),
            process_spawns: Vec::new(),
            openrgb_binary_installed: true,
            openrgb_mode: OpenRgbMode::Server {
                protocol_version: 4,
                timeout_version_probe: false,
                inject_device_list_updated_once: false,
                devices: sample_openrgb_devices(),
            },
            tcp_sent_packets: Vec::new(),
            tcp_rx_queue: VecDeque::new(),
            tcp_max_chunk: None,
            negotiated_version: 4,
        }
    }
}

struct TestHostBridge {
    state: Mutex<TestHostState>,
}

impl TestHostBridge {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(TestHostState::default()),
        })
    }

    fn set_config(&self, ext_id: &str, cfg: serde_json::Value) {
        self.state
            .lock()
            .expect("lock")
            .configs
            .insert(ext_id.to_owned(), cfg);
    }

    fn get_config(&self, ext_id: &str) -> serde_json::Value {
        self.state
            .lock()
            .expect("lock")
            .configs
            .get(ext_id)
            .cloned()
            .unwrap_or_else(|| json!({}))
    }

    fn set_file(&self, path: &str, content: &str) {
        self.state
            .lock()
            .expect("lock")
            .files
            .insert(path.to_owned(), content.as_bytes().to_vec());
    }

    fn read_file(&self, path: &str) -> Option<String> {
        self.state
            .lock()
            .expect("lock")
            .files
            .get(path)
            .and_then(|b| String::from_utf8(b.clone()).ok())
    }

    fn set_openrgb_mode(&self, mode: OpenRgbMode) {
        let mut s = self.state.lock().expect("lock");
        s.openrgb_mode = mode;
        s.tcp_rx_queue.clear();
    }

    fn set_tcp_max_chunk(&self, max_chunk: Option<usize>) {
        self.state.lock().expect("lock").tcp_max_chunk = max_chunk;
    }

    fn set_openrgb_binary_installed(&self, installed: bool) {
        self.state.lock().expect("lock").openrgb_binary_installed = installed;
    }

    fn take_sent_packets(&self) -> Vec<(u32, u32, Vec<u8>)> {
        let mut s = self.state.lock().expect("lock");
        std::mem::take(&mut s.tcp_sent_packets)
            .into_iter()
            .map(|raw| unpack_orgb_packet(&raw))
            .collect()
    }

    fn take_ui_commands(&self) -> Vec<(String, UiCommand)> {
        std::mem::take(&mut self.state.lock().expect("lock").ui_commands)
    }

    fn take_hyprland_calls(&self) -> Vec<(String, serde_json::Value)> {
        std::mem::take(&mut self.state.lock().expect("lock").hyprland_calls)
    }

    fn process_spawns(&self) -> Vec<ProcessSpawnRequest> {
        self.state.lock().expect("lock").process_spawns.clone()
    }

    fn watched_files(&self) -> Vec<(String, String, String)> {
        self.state.lock().expect("lock").watched_files.clone()
    }

    fn timers(&self) -> Vec<(String, TimerSpec)> {
        self.state.lock().expect("lock").timers.clone()
    }
}

impl HostBridge for TestHostBridge {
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
        let s = self
            .state
            .lock()
            .map_err(|e| HostError::OperationFailed(e.to_string()))?;
        Ok(s.theme_tokens.clone())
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

    fn fs_watch(&self, ext_id: &str, path: &str, topic: &str) -> HostResult<String> {
        let mut s = self
            .state
            .lock()
            .map_err(|e| HostError::OperationFailed(e.to_string()))?;
        s.watched_files
            .push((ext_id.to_owned(), path.to_owned(), topic.to_owned()));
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
        let s = self
            .state
            .lock()
            .map_err(|e| HostError::OperationFailed(e.to_string()))?;
        if request.program == "which" && request.args.first().map(String::as_str) == Some("openrgb")
        {
            if s.openrgb_binary_installed {
                return Ok(ProcessRunOutput {
                    exit_code: 0,
                    stdout: "/usr/bin/openrgb\n".to_owned(),
                    stderr: String::new(),
                    timed_out: false,
                });
            }
            return Ok(ProcessRunOutput {
                exit_code: 1,
                stdout: String::new(),
                stderr: String::new(),
                timed_out: false,
            });
        }
        Ok(ProcessRunOutput::default())
    }

    fn process_spawn(&self, _ext_id: &str, request: ProcessSpawnRequest) -> HostResult<u32> {
        let mut s = self
            .state
            .lock()
            .map_err(|e| HostError::OperationFailed(e.to_string()))?;
        s.process_spawns.push(request);
        Ok(9001)
    }

    fn socket_tcp_connect(
        &self,
        _ext_id: &str,
        host: &str,
        port: u16,
        _nodelay: bool,
    ) -> HostResult<String> {
        let mut s = self
            .state
            .lock()
            .map_err(|e| HostError::OperationFailed(e.to_string()))?;
        match &s.openrgb_mode {
            OpenRgbMode::RefuseConnect => Err(HostError::OperationFailed(format!(
                "ECONNREFUSED: connection refused to {host}:{port}"
            ))),
            OpenRgbMode::RawReplies(raw) => {
                let queued: VecDeque<Result<Vec<u8>, String>> = raw.iter().cloned().collect();
                s.tcp_rx_queue = queued;
                Ok(format!("tcp://{host}:{port}"))
            }
            OpenRgbMode::Server { .. } => {
                s.tcp_rx_queue.clear();
                Ok(format!("tcp://{host}:{port}"))
            }
        }
    }

    fn socket_tcp_send_bytes(
        &self,
        _ext_id: &str,
        _handle: &str,
        bytes: &[u8],
    ) -> HostResult<usize> {
        let mut s = self
            .state
            .lock()
            .map_err(|e| HostError::OperationFailed(e.to_string()))?;
        s.tcp_sent_packets.push(bytes.to_vec());
        let (dev_idx, pkt_id, payload) = unpack_orgb_packet(bytes);

        let mut replies: Vec<Result<Vec<u8>, String>> = Vec::new();
        let mut new_negotiated = s.negotiated_version;

        if let OpenRgbMode::Server {
            protocol_version,
            timeout_version_probe,
            inject_device_list_updated_once,
            devices,
        } = &mut s.openrgb_mode
        {
            match pkt_id {
                PKT_REQUEST_PROTOCOL_VERSION => {
                    if *timeout_version_probe {
                        new_negotiated = 0;
                        replies.push(Err("timed out waiting for protocol version".to_owned()));
                    } else {
                        let client_ver = if payload.len() >= 4 {
                            u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]])
                        } else {
                            0
                        };
                        let srv_ver = *protocol_version;
                        new_negotiated = client_ver.min(srv_ver);
                        replies.push(Ok(pack_orgb_packet(
                            0,
                            PKT_REQUEST_PROTOCOL_VERSION,
                            &srv_ver.to_le_bytes(),
                        )));
                    }
                }
                PKT_SET_CLIENT_NAME => {}
                PKT_REQUEST_CONTROLLER_COUNT => {
                    if *inject_device_list_updated_once {
                        *inject_device_list_updated_once = false;
                        replies.push(Ok(pack_orgb_packet(0, PKT_DEVICE_LIST_UPDATED, &[])));
                    }
                    let count = devices.len() as u32;
                    replies.push(Ok(pack_orgb_packet(
                        0,
                        PKT_REQUEST_CONTROLLER_COUNT,
                        &count.to_le_bytes(),
                    )));
                }
                PKT_REQUEST_CONTROLLER_DATA => {
                    let ver = if payload.len() >= 4 {
                        u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]])
                    } else {
                        new_negotiated
                    };
                    if let Some(dev) = devices.get(dev_idx as usize) {
                        let data = encode_controller_data(dev, ver);
                        replies.push(Ok(pack_orgb_packet(
                            dev_idx,
                            PKT_REQUEST_CONTROLLER_DATA,
                            &data,
                        )));
                    }
                }
                PKT_RGBCONTROLLER_UPDATELEDS => {
                    if let Some(dev) = devices.get_mut(dev_idx as usize)
                        && payload.len() >= 6
                    {
                        let n = u16::from_le_bytes([payload[4], payload[5]]) as usize;
                        let mut colors = Vec::with_capacity(n);
                        for i in 0..n {
                            let off = 6 + i * 4;
                            if off + 3 <= payload.len() {
                                colors.push((payload[off], payload[off + 1], payload[off + 2]));
                            }
                        }
                        dev.led_colors = colors;
                    }
                }
                PKT_RGBCONTROLLER_UPDATEMODE | PKT_RGBCONTROLLER_SAVEMODE => {
                    if let Some(dev) = devices.get_mut(dev_idx as usize)
                        && payload.len() >= 8
                    {
                        let mode_idx =
                            i32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]]);
                        dev.active_mode = mode_idx;
                    }
                }
                _ => {}
            }
        }

        s.negotiated_version = new_negotiated;
        for rep in replies {
            s.tcp_rx_queue.push_back(rep);
        }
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
        let limit = max_bytes.min(s.tcp_max_chunk.unwrap_or(usize::MAX)).max(1);
        match s.tcp_rx_queue.pop_front() {
            Some(Ok(mut bytes)) => {
                if bytes.len() <= limit {
                    Ok(bytes)
                } else {
                    let rest = bytes.split_off(limit);
                    s.tcp_rx_queue.push_front(Ok(rest));
                    Ok(bytes)
                }
            }
            Some(Err(msg)) => Err(HostError::OperationFailed(msg)),
            None => Ok(Vec::new()),
        }
    }

    fn socket_tcp_close(&self, _ext_id: &str, _handle: &str) -> HostResult<()> {
        Ok(())
    }

    fn service_call(
        &self,
        _ext_id: &str,
        domain: ServiceDomain,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        if domain == ServiceDomain::Hyprland {
            let mut s = self
                .state
                .lock()
                .map_err(|e| HostError::OperationFailed(e.to_string()))?;
            s.hyprland_calls.push((method.to_owned(), params));
            return Ok(json!({ "ok": true }));
        }
        Err(HostError::Unsupported(format!(
            "service.{}.{method}",
            domain.as_str()
        )))
    }
}

// ============================================================================
// Tree Inspection Utilities
// ============================================================================

fn extensions_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("extensions")
}

fn find_node_by_key<'a>(node: &'a ViewNode, target_key: &str) -> Option<&'a ViewNode> {
    let key = match node {
        ViewNode::Row { props, .. }
        | ViewNode::Col { props, .. }
        | ViewNode::Stack { props, .. }
        | ViewNode::Spacer { props, .. }
        | ViewNode::Scroll { props, .. }
        | ViewNode::Grid { props, .. }
        | ViewNode::Box { props, .. }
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
        | ViewNode::Canvas { props, .. } => props.events.key.as_deref(),
    };
    if key == Some(target_key) {
        return Some(node);
    }
    match node {
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. }
        | ViewNode::Box { children, .. } => {
            for c in children {
                if let Some(found) = find_node_by_key(c, target_key) {
                    return Some(found);
                }
            }
        }
        ViewNode::PanelHero { trailing, .. } | ViewNode::SectionHeader { trailing, .. } => {
            if let Some(t) = trailing
                && let Some(found) = find_node_by_key(t, target_key)
            {
                return Some(found);
            }
        }
        _ => {}
    }
    None
}

fn collect_texts(node: &ViewNode, out: &mut Vec<String>) {
    match node {
        ViewNode::Text { text, .. } => out.push(text.clone()),
        ViewNode::Button { label, .. } => out.push(label.clone()),
        ViewNode::Toggle { label, .. } => out.push(label.clone()),
        ViewNode::PanelHero {
            title,
            subtitle,
            trailing,
            ..
        } => {
            out.push(title.clone());
            if let Some(s) = subtitle {
                out.push(s.clone());
            }
            if let Some(t) = trailing {
                collect_texts(t, out);
            }
        }
        ViewNode::SectionHeader {
            title, trailing, ..
        } => {
            out.push(title.clone());
            if let Some(t) = trailing {
                collect_texts(t, out);
            }
        }
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. }
        | ViewNode::Box { children, .. } => {
            for c in children {
                collect_texts(c, out);
            }
        }
        _ => {}
    }
}

fn load_extension(host: Arc<TestHostBridge>, folder: &str) -> (ExtensionManager, String) {
    let mut mgr = ExtensionManager::new(host);
    let ext_dir = extensions_dir().join(folder);
    let id = mgr
        .load_extension_dir(&ext_dir, ManifestSource::Bundled)
        .expect("extension should load cleanly");
    assert_eq!(mgr.extension_status(&id), Some(&ExtensionStatus::Active));
    (mgr, id)
}

// ============================================================================
// WI-21: RuneGB (io.github.ilkaydnc.omargb) Pure-Luau OpenRGB Client & Panel Tests
// ============================================================================

#[test]
fn omargb_manifest_and_openrgb_v4_binary_handshake_and_parsing() {
    let host = TestHostBridge::new();
    let (mut mgr, id) = load_extension(host.clone(), "io.github.ilkaydnc.omargb");
    assert_eq!(id, "io.github.ilkaydnc.omargb");

    let manifest = mgr.extension_manifest(&id).expect("manifest");
    assert_eq!(manifest.name, "RuneGB");
    assert!(manifest.has_kind(ExtensionKind::BarWidget));
    assert!(manifest.has_kind(ExtensionKind::Panel));
    assert!(manifest.has_capability(Capability::SocketTcp));
    assert!(manifest.has_capability(Capability::Process));
    assert!(manifest.has_capability(Capability::Ipc));
    assert_eq!(manifest.settings_schema.len(), 5);
    assert_eq!(manifest.defaults.get("port"), Some(&json!(6742)));
    assert_eq!(manifest.defaults.get("themeSync"), Some(&json!(false)));
    assert_eq!(manifest.defaults.get("vividAccent"), Some(&json!(true)));
    assert_eq!(manifest.defaults.get("autoStartServer"), Some(&json!(true)));

    // Verify exact OpenRGB v4 binary wire sequence sent during init()
    let sent = host.take_sent_packets();
    assert!(
        sent.len() >= 5,
        "expected version, client name, count, and 2 device data requests; got {}",
        sent.len()
    );
    // 1. PKT_REQUEST_PROTOCOL_VERSION (40) with u32(4)
    assert_eq!(sent[0].0, 0);
    assert_eq!(sent[0].1, PKT_REQUEST_PROTOCOL_VERSION);
    assert_eq!(sent[0].2, 4u32.to_le_bytes().to_vec());

    // 2. PKT_SET_CLIENT_NAME (50) with "RuneShell\0"
    assert_eq!(sent[1].0, 0);
    assert_eq!(sent[1].1, PKT_SET_CLIENT_NAME);
    assert_eq!(sent[1].2, b"RuneShell\0".to_vec());

    // 3. PKT_REQUEST_CONTROLLER_COUNT (0)
    assert_eq!(sent[2].0, 0);
    assert_eq!(sent[2].1, PKT_REQUEST_CONTROLLER_COUNT);
    assert!(sent[2].2.is_empty());

    // 4 & 5. PKT_REQUEST_CONTROLLER_DATA (1) for dev 0 and dev 1 with v4 payload
    assert_eq!(sent[3].0, 0);
    assert_eq!(sent[3].1, PKT_REQUEST_CONTROLLER_DATA);
    assert_eq!(sent[3].2, 4u32.to_le_bytes().to_vec());
    assert_eq!(sent[4].0, 1);
    assert_eq!(sent[4].1, PKT_REQUEST_CONTROLLER_DATA);

    // Bar dot: connected & lit red (#ff0000), 1.5px border with 0.85 alpha, tooltip
    let bar = mgr
        .render_bar(&id, &MonitorCtx::default())
        .expect("bar node");
    let dot = find_node_by_key(&bar, "omargb-bar-dot").expect("bar dot");
    match dot {
        ViewNode::Dot {
            fill,
            border_color,
            border_width,
            props,
            ..
        } => {
            assert_eq!(fill.as_deref(), Some("#ff0000"));
            assert_eq!(*border_width, Some(1.5));
            assert_eq!(border_color.as_deref(), Some("#c0caf5d9"));
            assert_eq!(props.events.tooltip.as_deref(), Some("RuneGB · 2 devices"));
        }
        other => panic!("expected ViewNode::Dot, got {other:?}"),
    }

    // Panel renders stripped vendor names ("Apex Pro TKL", "Vengeance"), subtitles, 11 swatches
    let panel = mgr
        .render_panel(&id, &PanelCtx::default())
        .expect("panel node");
    let mut texts = Vec::new();
    collect_texts(&panel, &mut texts);
    assert!(texts.iter().any(|t| t == "RuneGB"));
    assert!(!texts.iter().any(|t| t.contains("OmaRGB")));
    assert!(texts.iter().any(|t| t == "2 devices"));
    assert!(texts.iter().any(|t| t == "Apex Pro TKL"));
    assert!(texts.iter().any(|t| t == "Keyboard · Direct · 3 LEDs"));
    assert!(texts.iter().any(|t| t == "Vengeance"));
    assert!(texts.iter().any(|t| t == "Memory · Direct · 2 LEDs"));
    assert!(texts.iter().any(|t| t == "Follow the theme accent"));
    assert!(find_node_by_key(&panel, "swatch:all:1").is_some());
    assert!(find_node_by_key(&panel, "swatch:all:11").is_some());
}

#[test]
fn omargb_v0_protocol_fallback_and_unsolicited_device_list_updated() {
    let host = TestHostBridge::new();
    host.set_openrgb_mode(OpenRgbMode::Server {
        protocol_version: 0,
        timeout_version_probe: true,
        inject_device_list_updated_once: true,
        devices: sample_openrgb_devices(),
    });
    let (mut mgr, id) = load_extension(host.clone(), "io.github.ilkaydnc.omargb");

    let sent = host.take_sent_packets();
    // In v0 fallback, PKT_REQUEST_CONTROLLER_DATA sends an empty payload (no version u32)
    let dev_data_pkt = sent
        .iter()
        .find(|(_, pkt_id, _)| *pkt_id == PKT_REQUEST_CONTROLLER_DATA)
        .expect("controller data request");
    assert!(
        dev_data_pkt.2.is_empty(),
        "v0 controller data request should have empty payload"
    );

    // Still connected and parsed both devices despite unsolicited PKT_DEVICE_LIST_UPDATED
    let bar = mgr
        .render_bar(&id, &MonitorCtx::default())
        .expect("bar node");
    let dot = find_node_by_key(&bar, "omargb-bar-dot").expect("bar dot");
    match dot {
        ViewNode::Dot { props, .. } => {
            assert_eq!(props.events.tooltip.as_deref(), Some("RuneGB · 2 devices"));
        }
        other => panic!("expected Dot, got {other:?}"),
    }
}

#[test]
fn omargb_write_commands_inverted_speed_and_save_mode() {
    let host = TestHostBridge::new();
    let (mut mgr, id) = load_extension(host.clone(), "io.github.ilkaydnc.omargb");
    let _ = host.take_sent_packets();

    // Expand device 1 (SteelSeries keyboard) and verify Mode dropdown, HSV/Brightness/Speed sliders, Save button
    mgr.on_action(&id, "toggle_expand", json!({ "index": 1 }))
        .expect("expand dev 1");
    let panel = mgr.render_panel(&id, &PanelCtx::default()).expect("panel");
    assert!(find_node_by_key(&panel, "device-mode:1").is_some());
    assert!(find_node_by_key(&panel, "slider-hue:1").is_some());
    assert!(find_node_by_key(&panel, "slider-sat:1").is_some());
    assert!(find_node_by_key(&panel, "slider-val:1").is_some());
    assert!(find_node_by_key(&panel, "slider-brightness:1").is_some());
    assert!(find_node_by_key(&panel, "slider-speed:1").is_some());
    assert!(find_node_by_key(&panel, "save-device:1").is_some());

    // Set brightness (50% of 0..100 -> 50) -> UPDATEMODE (1101)
    mgr.on_action(&id, "set_brightness", json!({ "index": 1, "value": 50 }))
        .expect("set brightness");
    let pkts = host.take_sent_packets();
    assert_eq!(pkts.len(), 1);
    assert_eq!(pkts[0].0, 0);
    assert_eq!(pkts[0].1, PKT_RGBCONTROLLER_UPDATEMODE);

    // Save mode to flash -> SAVEMODE (1102)
    mgr.on_action(&id, "save_device", json!({ "index": 1 }))
        .expect("save device");
    let pkts = host.take_sent_packets();
    assert_eq!(pkts.len(), 1);
    assert_eq!(pkts[0].0, 0);
    assert_eq!(pkts[0].1, PKT_RGBCONTROLLER_SAVEMODE);

    // Inverted speed on device 2 (Corsair DRAM: speedMin=255, speedMax=0):
    // Setting 100% speed must encode raw speed = 0, and 0% must encode raw speed = 255!
    mgr.on_action(&id, "set_speed", json!({ "index": 2, "value": 100 }))
        .expect("set inverted speed");
    let pkts = host.take_sent_packets();
    assert_eq!(pkts.len(), 1);
    assert_eq!(pkts[0].0, 1);
    assert_eq!(pkts[0].1, PKT_RGBCONTROLLER_UPDATEMODE);
    // Parse speed field from encoded v4 mode payload:
    // [total:u32][mode_idx:i32][name_len:u16]["Direct\0":7][value:i32][flags:u32]
    // [speedMin:u32][speedMax:u32][brightMin:u32][brightMax:u32][cMin:u32][cMax:u32][speed:u32]
    let speed_off = 4 + 4 + 2 + 7 + 4 + 4 + 4 + 4 + 4 + 4 + 4 + 4;
    let raw_speed = u32::from_le_bytes([
        pkts[0].2[speed_off],
        pkts[0].2[speed_off + 1],
        pkts[0].2[speed_off + 2],
        pkts[0].2[speed_off + 3],
    ]);
    assert_eq!(raw_speed, 0, "100% on inverted 255..0 range should send 0");

    // Preview slider coalescing (40ms quiet timer)
    mgr.on_action(
        &id,
        "preview_hsv",
        json!({ "index": 1, "field": "h", "value": 120 }),
    )
    .expect("preview hue");
    mgr.on_action(
        &id,
        "preview_hsv",
        json!({ "index": 1, "field": "s", "value": 100 }),
    )
    .expect("preview sat");
    assert!(
        host.take_sent_packets().is_empty(),
        "preview slider moves must be coalesced until 40ms flush timer fires"
    );
    mgr.on_event("omargb.flush_colors", json!({}));
    let flushed = host.take_sent_packets();
    assert_eq!(flushed.len(), 1);
    assert_eq!(flushed[0].1, PKT_RGBCONTROLLER_UPDATELEDS);
}

#[test]
fn omargb_led_accent_theme_sync_and_smart_blackout_stealth() {
    let host = TestHostBridge::new();
    let (mut mgr, id) = load_extension(host.clone(), "io.github.ilkaydnc.omargb");
    let _ = host.take_sent_packets();

    // 1. Stealth blackout device 2 only via per-device power button
    mgr.on_action(&id, "toggle_device_power", json!({ "index": 2 }))
        .expect("blackout dev 2");
    let pkts = host.take_sent_packets();
    assert_eq!(pkts.len(), 1);
    assert_eq!(pkts[0].0, 1);
    assert_eq!(
        pkts[0].1, PKT_RGBCONTROLLER_UPDATELEDS,
        "smart blackout must paint #000000 in color-capable mode, not hardware Off"
    );
    // Verify RGB bytes are 0, 0, 0
    assert_eq!(&pkts[0].2[6..9], &[0, 0, 0]);
    let cfg = host.get_config(&id);
    assert_eq!(
        cfg["off"]["Corsair Vengeance"]["color"],
        json!("#ff0000"),
        "off snapshot must persist prior color"
    );
    assert_eq!(
        cfg["off"]["Corsair Vengeance"]["mode"],
        json!(0),
        "off snapshot must persist prior mode"
    );

    // 2. Enable themeSync and emit theme.changed with muted blue-grey #6b7a8f
    // HSV of #6b7a8f is h=215, s=25, v=56 -> ledAccent lifts to s=70, v=90 -> #4589e6!
    mgr.on_ipc("omargb", "themeSync", vec![json!("true")])
        .expect("enable themeSync");
    mgr.on_event("theme.changed", json!({ "accent": "#6b7a8f" }));
    // Debounced 350ms timer fires
    mgr.on_event("omargb.theme_sync_apply", json!({}));

    let pkts = host.take_sent_packets();
    // Only device 0 (SteelSeries) should be painted; device 1 (Corsair) is in `off` map!
    assert_eq!(pkts.len(), 1, "themeSync must skip devices in off map");
    assert_eq!(pkts[0].0, 0);
    assert_eq!(pkts[0].1, PKT_RGBCONTROLLER_UPDATELEDS);
    let (r, g, b) = (pkts[0].2[6], pkts[0].2[7], pkts[0].2[8]);
    let max_c = r.max(g).max(b) as f64 / 255.0;
    let min_c = r.min(g).min(b) as f64 / 255.0;
    let sat = if max_c > 0.0 {
        (max_c - min_c) / max_c
    } else {
        0.0
    };
    assert!(
        max_c >= 0.89 && sat >= 0.69,
        "ledAccent must lift muted #6b7a8f to v>=90% and s>=70%, got rgb({r},{g},{b})"
    );

    // 3. Master stealth turns remaining device dark -> bar dot becomes transparent + 0.85 border
    let res = mgr
        .on_ipc("omargb", "stealth", vec![json!("true")])
        .expect("stealth on");
    assert_eq!(res, json!("true"));
    let bar = mgr.render_bar(&id, &MonitorCtx::default()).expect("bar");
    let dot = find_node_by_key(&bar, "omargb-bar-dot").expect("bar dot");
    match dot {
        ViewNode::Dot {
            fill, border_color, ..
        } => {
            assert_eq!(fill.as_deref(), Some("transparent"));
            assert_eq!(border_color.as_deref(), Some("#c0caf5d9"));
        }
        other => panic!("expected Dot, got {other:?}"),
    }

    // 4. Toggle stealth off restores both devices from saved snapshots
    let _ = host.take_sent_packets();
    let res = mgr
        .on_ipc("omargb", "toggleStealth", vec![])
        .expect("toggleStealth off");
    assert_eq!(res, json!("false"));
    let restored_pkts = host.take_sent_packets();
    assert!(
        restored_pkts.len() >= 2,
        "restoring stealth should restore saved modes/colors"
    );

    // 5. Neutral accent (s < 5, e.g. #cccccc) passes through ledAccent unchanged
    let _ = host.take_sent_packets();
    mgr.on_event("theme.changed", json!({ "accent": "#cccccc" }));
    mgr.on_event("omargb.theme_sync_apply", json!({}));
    let neutral_pkts = host.take_sent_packets();
    assert_eq!(neutral_pkts.len(), 2);
    assert_eq!(
        &neutral_pkts[0].2[6..9],
        &[0xcc, 0xcc, 0xcc],
        "neutral accent (s < 5) must pass through ledAccent unchanged"
    );
}

#[test]
fn omargb_poll_write_holdoff_and_hardware_off_fallback() {
    // Device with NO color-capable mode must fall back to hardware "Off" mode on blackout
    let host = TestHostBridge::new();
    host.set_config("io.github.ilkaydnc.omargb", json!({ "themeSync": false }));
    host.set_openrgb_mode(OpenRgbMode::Server {
        protocol_version: 4,
        timeout_version_probe: false,
        inject_device_list_updated_once: false,
        devices: vec![MockDeviceSpec {
            dev_type: 11, // light
            name: "NoColor Fan".to_owned(),
            vendor: "Generic".to_owned(),
            active_mode: 0,
            modes: vec![
                MockModeSpec {
                    name: "Rainbow".to_owned(),
                    value: 0,
                    flags: 0,
                    speed_min: 0,
                    speed_max: 0,
                    brightness_min: 0,
                    brightness_max: 0,
                    colors_min: 0,
                    colors_max: 0,
                    speed: 0,
                    brightness: 0,
                    direction: 0,
                    color_mode: MODE_COLORS_NONE,
                    colors: vec![],
                },
                MockModeSpec {
                    name: "Off".to_owned(),
                    value: 1,
                    flags: 0,
                    speed_min: 0,
                    speed_max: 0,
                    brightness_min: 0,
                    brightness_max: 0,
                    colors_min: 0,
                    colors_max: 0,
                    speed: 0,
                    brightness: 0,
                    direction: 0,
                    color_mode: MODE_COLORS_NONE,
                    colors: vec![],
                },
            ],
            led_count: 1,
            led_colors: vec![(0, 0, 0)],
        }],
    });
    let (mut mgr, id) = load_extension(host.clone(), "io.github.ilkaydnc.omargb");
    let _ = host.take_sent_packets();

    mgr.on_action(&id, "toggle_device_power", json!({ "index": 1 }))
        .expect("fallback blackout");
    let pkts = host.take_sent_packets();
    assert_eq!(pkts.len(), 1);
    assert_eq!(
        pkts[0].1, PKT_RGBCONTROLLER_UPDATEMODE,
        "device with no color-capable mode should fall back to hardware Off mode"
    );
    let mode_idx = i32::from_le_bytes([pkts[0].2[4], pkts[0].2[5], pkts[0].2[6], pkts[0].2[7]]);
    assert_eq!(mode_idx, 1);

    // Write holdoff: poll right after write (< 1.0s) must be skipped; poll >= 1.0s refreshes!
    mgr.on_event("omargb.poll", json!({}));
    assert!(
        host.take_sent_packets().is_empty(),
        "diff-poll must respect 1.0s write holdoff"
    );
    mgr.on_event("omargb.poll", json!({ "now_s": 1_000_000_000.0 }));
    let poll_pkts = host.take_sent_packets();
    assert!(
        poll_pkts
            .iter()
            .any(|(_, pkt_id, _)| *pkt_id == PKT_REQUEST_CONTROLLER_COUNT),
        "diff-poll should refresh once holdoff expires"
    );
}

#[test]
fn omargb_disconnected_autostart_and_all_11_ipc_commands() {
    // Part A: Disconnected state & auto-start after 2 ECONNREFUSED failures
    let host = TestHostBridge::new();
    host.set_openrgb_mode(OpenRgbMode::RefuseConnect);
    let (mut mgr, id) = load_extension(host.clone(), "io.github.ilkaydnc.omargb");

    // 1st failure during init -> should NOT auto-start yet
    assert!(
        host.process_spawns().is_empty(),
        "must wait for 2 consecutive refusals before auto-starting openrgb"
    );

    // Bar dot disconnected: transparent + 0.4 border alpha (#c0caf566)
    let bar = mgr.render_bar(&id, &MonitorCtx::default()).expect("bar");
    let dot = find_node_by_key(&bar, "omargb-bar-dot").expect("bar dot");
    match dot {
        ViewNode::Dot {
            fill,
            border_color,
            props,
            ..
        } => {
            assert_eq!(fill.as_deref(), Some("transparent"));
            assert_eq!(border_color.as_deref(), Some("#c0caf566"));
            assert_eq!(
                props.events.tooltip.as_deref(),
                Some("RuneGB · not connected")
            );
        }
        other => panic!("expected Dot, got {other:?}"),
    }

    // Disconnected panel has Start OpenRGB button (when installed)
    let panel = mgr.render_panel(&id, &PanelCtx::default()).expect("panel");
    assert!(find_node_by_key(&panel, "start-openrgb").is_some());

    // 2nd refusal via poll -> spawns detached openrgb --server --server-port 6742 --noautoconnect
    mgr.on_event("omargb.poll", json!({}));
    let spawns = host.process_spawns();
    assert_eq!(spawns.len(), 1);
    assert_eq!(spawns[0].program, "openrgb");
    assert!(spawns[0].detached);
    assert_eq!(
        spawns[0].args,
        vec!["--server", "--server-port", "6742", "--noautoconnect"]
    );

    // 3rd refusal must NOT spawn a second server (one-shot auto-start)
    mgr.on_event("omargb.poll", json!({}));
    assert_eq!(host.process_spawns().len(), 1);

    // Disconnected without openrgb binary shows Install OpenRGB button
    let host_no_bin = TestHostBridge::new();
    host_no_bin.set_openrgb_binary_installed(false);
    host_no_bin.set_openrgb_mode(OpenRgbMode::RefuseConnect);
    let (mut mgr_no_bin, id_no_bin) = load_extension(host_no_bin, "io.github.ilkaydnc.omargb");
    let panel_no_bin = mgr_no_bin
        .render_panel(&id_no_bin, &PanelCtx::default())
        .expect("panel");
    assert!(find_node_by_key(&panel_no_bin, "install-openrgb").is_some());

    // Part B: Connected — exercise all 11 IPC commands + vim shortcuts
    let host2 = TestHostBridge::new();
    let (mut mgr2, id2) = load_extension(host2.clone(), "io.github.ilkaydnc.omargb");
    let _ = host2.take_ui_commands();
    let _ = host2.take_sent_packets();

    assert_eq!(
        mgr2.on_ipc("omargb", "open", vec![]).expect("open"),
        json!("ok")
    );
    assert_eq!(
        mgr2.on_ipc("omargb", "close", vec![]).expect("close"),
        json!("ok")
    );
    assert_eq!(
        mgr2.on_ipc("omargb", "show", vec![]).expect("show"),
        json!("ok")
    );
    assert_eq!(
        mgr2.on_ipc("omargb", "hide", vec![]).expect("hide"),
        json!("ok")
    );
    assert_eq!(
        mgr2.on_ipc("omargb", "toggle", vec![]).expect("toggle"),
        json!("ok")
    );
    assert_eq!(
        mgr2.on_ipc("omargb", "refresh", vec![]).expect("refresh"),
        json!("ok")
    );
    assert_eq!(
        mgr2.on_ipc("omargb", "setAll", vec![json!("#00e5ff")])
            .expect("setAll"),
        json!("ok")
    );
    assert_eq!(
        mgr2.on_ipc("omargb", "applyAccent", vec![])
            .expect("applyAccent"),
        json!("ok")
    );
    assert_eq!(
        mgr2.on_ipc("omargb", "themeSync", vec![json!("true")])
            .expect("themeSync"),
        json!("true")
    );
    assert_eq!(
        mgr2.on_ipc("omargb", "stealth", vec![json!("true")])
            .expect("stealth"),
        json!("true")
    );
    assert_eq!(
        mgr2.on_ipc("omargb", "toggleStealth", vec![])
            .expect("toggleStealth"),
        json!("false")
    );

    let ui_cmds = host2.take_ui_commands();
    assert!(
        ui_cmds
            .iter()
            .any(|(_, c)| matches!(c, UiCommand::OpenPanel { .. }))
    );
    assert!(
        ui_cmds
            .iter()
            .any(|(_, c)| matches!(c, UiCommand::ClosePanel { .. }))
    );
    assert!(
        ui_cmds
            .iter()
            .any(|(_, c)| matches!(c, UiCommand::TogglePanel { .. }))
    );

    // Vim shortcuts: j, k, Enter, l, h, a, t, o, r, s, Esc
    for key in [
        "j", "k", "Enter", "l", "h", "a", "t", "o", "r", "s", "Escape",
    ] {
        mgr2.on_action(&id2, "panel_key", json!({ "key": key }))
            .expect("vim key");
    }
    let post_key_cmds = host2.take_ui_commands();
    assert!(
        post_key_cmds
            .iter()
            .any(|(_, c)| matches!(c, UiCommand::ClosePanel { .. })),
        "Esc key must close panel"
    );
}

// ============================================================================
// WI-22: Key Visualizer HUD + Combo Mode + Settings Tests
// ============================================================================

#[test]
fn key_visualizer_manifest_watches_bar_panel_and_ipc() {
    let host = TestHostBridge::new();
    let (mut mgr, id) = load_extension(host.clone(), "felixzsh.key-visualizer");
    assert_eq!(id, "felixzsh.key-visualizer");

    let manifest = mgr.extension_manifest(&id).expect("manifest");
    assert!(manifest.has_kind(ExtensionKind::BarWidget));
    assert!(manifest.has_kind(ExtensionKind::Panel));
    assert!(manifest.has_kind(ExtensionKind::Overlay));
    assert!(manifest.has_capability(Capability::Fs));
    assert!(manifest.has_capability(Capability::Hyprland));
    assert!(manifest.has_capability(Capability::Ui));
    assert!(manifest.has_capability(Capability::Ipc));
    assert_eq!(manifest.settings_schema.len(), 8);

    // All 4 files must be watched
    let watched = host.watched_files();
    let paths: Vec<&str> = watched.iter().map(|(_, p, _)| p.as_str()).collect();
    assert!(paths.contains(&"/run/user/1000/omarchy-key-visualizer.json"));
    assert!(paths.contains(&"/run/user/1000/omarchy-key-visualizer-super"));
    assert!(paths.contains(&"/home/tester/.config/omarchy/key-visualizer.json"));
    assert!(paths.contains(&"/home/tester/.config/omarchy/key-visualizer.paused"));

    // Bar widget: U+F030C glyph, left & middle toggle panel, right click ignored
    let bar = mgr
        .render_bar(&id, &MonitorCtx::default())
        .expect("bar node");
    match &bar {
        ViewNode::BarIconButton { glyph, props, .. } => {
            assert_eq!(glyph.as_deref(), Some("\u{f030c}"));
            assert!(props.events.on_press.is_some());
            assert!(props.events.on_middle_press.is_some());
            assert!(
                props.events.on_secondary_press.is_none(),
                "right click must be ignored"
            );
        }
        other => panic!("expected BarIconButton, got {other:?}"),
    }

    // Settings panel (250px): switches, filter, 6-preset position dropdown, D-pad, linger, history
    let panel = mgr.render_panel(&id, &PanelCtx::default()).expect("panel");
    assert!(find_node_by_key(&panel, "kv-show-keys").is_some());
    assert!(find_node_by_key(&panel, "kv-combo-mode").is_some());
    assert!(find_node_by_key(&panel, "kv-mode-segmented").is_some());
    assert!(find_node_by_key(&panel, "kv-dpad").is_some());
    match find_node_by_key(&panel, "kv-position-dropdown") {
        Some(ViewNode::Dropdown { options, .. }) => assert_eq!(options.len(), 6),
        other => panic!("expected 6-option position dropdown, got {other:?}"),
    }

    // Setting linger to 0 displays "never hide"
    mgr.on_action(&id, "set_linger_secs", json!({ "value": 0 }))
        .expect("set linger 0");
    let panel0 = mgr.render_panel(&id, &PanelCtx::default()).expect("panel");
    assert!(find_node_by_key(&panel0, "kv-never-hide").is_some());

    // IPC commands: ping, state, paused, pause, resume, toggle, debug, debugState
    assert_eq!(
        mgr.on_ipc("key-visualizer", "ping", vec![]).expect("ping"),
        json!("ok")
    );
    assert_eq!(
        mgr.on_ipc("key-visualizer", "state", vec![])
            .expect("state"),
        json!("closed")
    );
    assert_eq!(
        mgr.on_ipc("key-visualizer", "paused", vec![])
            .expect("paused"),
        json!("false")
    );
    assert_eq!(
        mgr.on_ipc("key-visualizer", "pause", vec![])
            .expect("pause"),
        json!("ok")
    );
    assert_eq!(
        mgr.on_ipc("key-visualizer", "paused", vec![])
            .expect("paused"),
        json!("true")
    );
    assert_eq!(
        host.read_file("/home/tester/.config/omarchy/key-visualizer.paused")
            .as_deref(),
        Some("1")
    );
    assert_eq!(
        mgr.on_ipc("key-visualizer", "resume", vec![])
            .expect("resume"),
        json!("ok")
    );
    assert_eq!(
        host.read_file("/home/tester/.config/omarchy/key-visualizer.paused")
            .as_deref(),
        Some("0")
    );
    assert_eq!(
        mgr.on_ipc("key-visualizer", "toggle", vec![])
            .expect("toggle"),
        json!("ok")
    );
    assert_eq!(
        mgr.on_ipc("key-visualizer", "paused", vec![])
            .expect("paused"),
        json!("true")
    );
    assert_eq!(
        mgr.on_ipc("key-visualizer", "debugState", vec![])
            .expect("debugState"),
        json!("off")
    );
    assert_eq!(
        mgr.on_ipc("key-visualizer", "debug", vec![])
            .expect("debug"),
        json!("on")
    );
    assert_eq!(
        mgr.on_ipc("key-visualizer", "debugState", vec![])
            .expect("debugState"),
        json!("on")
    );
}

#[test]
fn key_visualizer_stack_filtering_modifier_only_and_stale_release() {
    let host = TestHostBridge::new();
    let (mut mgr, id) = load_extension(host.clone(), "felixzsh.key-visualizer");
    let state_path = "/run/user/1000/omarchy-key-visualizer.json";

    // Allow 3 history rows
    mgr.on_action(&id, "set_history_count", json!({ "value": 3 }))
        .expect("history 3");

    // 1. Growing chord: Super -> Super+Ctrl -> Super+Ctrl+C must stay 1 row (no partial rows!)
    let t = 1_700_000_000i64;
    host.set_file(state_path, &format!(r#"{{"keys":["Super"],"t":{t}}}"#));
    mgr.on_event("kv.state", json!({ "now_ms": 1000, "now_sec": t }));
    host.set_file(
        state_path,
        &format!(r#"{{"keys":["Super","Ctrl"],"t":{t}}}"#),
    );
    mgr.on_event("kv.state", json!({ "now_ms": 1050, "now_sec": t }));
    host.set_file(
        state_path,
        &format!(r#"{{"keys":["Super","Ctrl","C"],"t":{t}}}"#),
    );
    mgr.on_event("kv.state", json!({ "now_ms": 1100, "now_sec": t }));
    // Release
    host.set_file(state_path, &format!(r#"{{"keys":[],"t":{t}}}"#));
    mgr.on_event("kv.state", json!({ "now_ms": 1150, "now_sec": t }));

    // 2. Modifier-only chord (Alt) must disappear immediately on release
    host.set_file(state_path, &format!(r#"{{"keys":["Alt"],"t":{t}}}"#));
    mgr.on_event("kv.state", json!({ "now_ms": 1200, "now_sec": t }));
    host.set_file(state_path, &format!(r#"{{"keys":[],"t":{t}}}"#));
    mgr.on_event("kv.state", json!({ "now_ms": 1220, "now_sec": t }));

    // 3. Second real key ("x") -> now 2 rows stacked (bottom-center stacks upward: oldest on top, newest at bottom)
    host.set_file(state_path, &format!(r#"{{"keys":["x"],"t":{t}}}"#));
    mgr.on_event("kv.state", json!({ "now_ms": 1300, "now_sec": t }));

    let overlay = mgr
        .render_overlay(&id, &OverlayCtx::default())
        .expect("overlay should render");
    let ViewNode::Col {
        children: card_rows,
        ..
    } = find_node_by_key(&overlay, "kv-card").expect("kv-card")
    else {
        panic!("expected Col for kv-card");
    };
    assert_eq!(
        card_rows.len(),
        2,
        "modifier-only Alt and partial chords must not occupy history rows"
    );

    // Check monotonic stable entry IDs & opacity fade: older row pos=1 -> 0.78; newest pos=0 -> 1.0
    let (row1_key, row2_key) = match (&card_rows[0], &card_rows[1]) {
        (ViewNode::Row { props: p1, .. }, ViewNode::Row { props: p2, .. }) => {
            assert!((p1.style.opacity.unwrap_or(0.0) - 0.78).abs() < 0.01);
            assert!((p2.style.opacity.unwrap_or(0.0) - 1.0).abs() < 0.01);
            (
                p1.events.key.clone().expect("row 1 key"),
                p2.events.key.clone().expect("row 2 key"),
            )
        }
        other => panic!("expected rows, got {other:?}"),
    };
    assert!(row1_key.starts_with("kv-row:") && row2_key.starts_with("kv-row:"));
    assert_ne!(
        row1_key, row2_key,
        "distinct rows must have unique stable keys"
    );

    // Stale timer_id on kv.history_tick must be ignored!
    mgr.on_event(
        "kv.history_tick",
        json!({ "timer_id": "stale-timer-id", "now_ms": 99_999, "now_sec": t + 99 }),
    );
    assert!(
        mgr.render_overlay(&id, &OverlayCtx::default()).is_some(),
        "stale kv.history_tick timer_id must be ignored"
    );

    // 4. Stale-chord release (>1500ms) followed by linger expiration clears overlay
    mgr.on_event(
        "kv.history_tick",
        json!({ "now_ms": 3000, "now_sec": t + 3 }),
    );
    // After 1000ms linger past release at 3000ms -> 4100ms clears everything
    mgr.on_event(
        "kv.history_tick",
        json!({ "now_ms": 4100, "now_sec": t + 4 }),
    );
    assert!(
        mgr.render_overlay(&id, &OverlayCtx::default()).is_none(),
        "stale chord should release and vanish after lingerMs"
    );

    // 4b. Top-half adaptive downward stacking: newest first (opacity 1.0), older second (0.78),
    //     and entry keys stay pinned to their monotonic entry ID across insertions!
    mgr.on_action(&id, "set_position", json!({ "value": "top-center" }))
        .expect("top-center");
    let t_top = t + 6;
    host.set_file(state_path, &format!(r#"{{"keys":["a"],"t":{t_top}}}"#));
    mgr.on_event("kv.state", json!({ "now_ms": 6000, "now_sec": t_top }));
    host.set_file(state_path, &format!(r#"{{"keys":[],"t":{t_top}}}"#));
    mgr.on_event("kv.state", json!({ "now_ms": 6050, "now_sec": t_top }));
    let ov_a = mgr
        .render_overlay(&id, &OverlayCtx::default())
        .expect("top overlay with a");
    let key_a = match find_node_by_key(&ov_a, "kv-card").expect("kv-card") {
        ViewNode::Col { children, .. } => match &children[0] {
            ViewNode::Row { props, .. } => props.events.key.clone().expect("row a key"),
            other => panic!("expected Row, got {other:?}"),
        },
        other => panic!("expected Col, got {other:?}"),
    };
    host.set_file(state_path, &format!(r#"{{"keys":["b"],"t":{t_top}}}"#));
    mgr.on_event("kv.state", json!({ "now_ms": 6100, "now_sec": t_top }));
    let top_ov = mgr
        .render_overlay(&id, &OverlayCtx::default())
        .expect("top overlay");
    match find_node_by_key(&top_ov, "kv-card").expect("kv-card") {
        ViewNode::Col { children, .. } => {
            assert_eq!(children.len(), 2);
            match (&children[0], &children[1]) {
                (ViewNode::Row { props: p1, .. }, ViewNode::Row { props: p2, .. }) => {
                    assert!((p1.style.opacity.unwrap_or(0.0) - 1.0).abs() < 0.01);
                    assert!((p2.style.opacity.unwrap_or(0.0) - 0.78).abs() < 0.01);
                    assert_eq!(
                        p2.events.key.as_deref(),
                        Some(key_a.as_str()),
                        "older entry 'a' must keep its exact stable kv-row:<id> key when 'b' is inserted"
                    );
                }
                other => panic!("expected top-stacked rows, got {other:?}"),
            }
        }
        other => panic!("expected Col for kv-card, got {other:?}"),
    }
    // Clear before bindings test
    mgr.on_event(
        "kv.history_tick",
        json!({ "now_ms": 9000, "now_sec": t_top + 3 }),
    );
    mgr.on_event(
        "kv.history_tick",
        json!({ "now_ms": 10_500, "now_sec": t_top + 4 }),
    );

    // 5. "bindings" filter ignores plain keys and keeps modifier combos
    mgr.on_action(&id, "set_mode", json!({ "value": "bindings" }))
        .expect("bindings mode");
    let t2 = t + 10;
    host.set_file(state_path, &format!(r#"{{"keys":["a"],"t":{t2}}}"#));
    mgr.on_event("kv.state", json!({ "now_ms": 10_000, "now_sec": t2 }));
    assert!(
        mgr.render_overlay(&id, &OverlayCtx::default()).is_none(),
        "plain key must be filtered out in bindings mode"
    );
    host.set_file(
        state_path,
        &format!(r#"{{"keys":["Super","Space"],"t":{t2}}}"#),
    );
    mgr.on_event("kv.state", json!({ "now_ms": 10_100, "now_sec": t2 }));
    assert!(
        mgr.render_overlay(&id, &OverlayCtx::default()).is_some(),
        "modifier combo must display in bindings mode"
    );
}

#[test]
fn key_visualizer_combo_mode_scoring_and_multiplier_progression() {
    let host = TestHostBridge::new();
    let (mut mgr, id) = load_extension(host.clone(), "felixzsh.key-visualizer");
    let state_path = "/run/user/1000/omarchy-key-visualizer.json";

    mgr.on_action(&id, "toggle_combo_mode", json!({ "checked": true }))
        .expect("enable combo mode");

    let mut now_ms = 1_000i64;
    let t = 1_700_000_000i64;
    let send_chord = |mgr: &mut ExtensionManager, keys: &[&str], ms: &mut i64| {
        let arr = serde_json::to_string(keys).expect("json");
        host.set_file(state_path, &format!(r#"{{"keys":{arr},"t":{t}}}"#));
        mgr.on_event("kv.state", json!({ "now_ms": *ms, "now_sec": t }));
        *ms += 20;
        host.set_file(state_path, &format!(r#"{{"keys":[],"t":{t}}}"#));
        mgr.on_event("kv.state", json!({ "now_ms": *ms, "now_sec": t }));
        *ms += 20;
    };

    // 1. Plain HIT: ["a"] -> +10, SCORE 10
    send_chord(&mut mgr, &["a"], &mut now_ms);
    let overlay = mgr
        .render_overlay(&id, &OverlayCtx::default())
        .expect("overlay");
    let mut texts = Vec::new();
    collect_texts(&overlay, &mut texts);
    assert!(texts.iter().any(|s| s == "SCORE 10"), "got {texts:?}");
    assert!(texts.iter().any(|s| s == "+10"), "got {texts:?}");

    // 2. Modifier-only chord ["Super"] -> ignored (score stays 10, no combo)
    // With historyCount = 2, the prior ["a"] remains visible while ["Super"] vanishes on release.
    mgr.on_action(&id, "set_history_count", json!({ "value": 2 }))
        .expect("history 2");
    send_chord(&mut mgr, &["Super"], &mut now_ms);
    let overlay = mgr
        .render_overlay(&id, &OverlayCtx::default())
        .expect("overlay");
    texts.clear();
    collect_texts(&overlay, &mut texts);
    assert!(texts.iter().any(|s| s == "SCORE 10"));

    // 3. 1-mod 2-key COMBO ["Super", "Space"] -> (20 + 0 + 5) * 1 = +25 -> COMBO 1 · 35
    send_chord(&mut mgr, &["Super", "Space"], &mut now_ms);
    let overlay = mgr
        .render_overlay(&id, &OverlayCtx::default())
        .expect("overlay");
    texts.clear();
    collect_texts(&overlay, &mut texts);
    assert!(texts.iter().any(|s| s == "COMBO 1 · 35"), "got {texts:?}");
    assert!(texts.iter().any(|s| s == "+25"), "got {texts:?}");
    // Tier 0-2 uses in-place trigger-keyed declarative shake sequence on constant `kv-group`
    // (zero ancestor key swaps!) and fixed-height `kv-score-pop-slot` for `kv-score-pop`.
    let ViewNode::Col {
        props: group_props, ..
    } = find_node_by_key(&overlay, "kv-group").expect("constant kv-group container")
    else {
        panic!("expected Col for kv-group");
    };
    let shake_seq = group_props
        .style
        .effect_sequence
        .expect("shake sequence on kv-group");
    assert_eq!(
        shake_seq.preset,
        runeshell_luau::EffectSequencePreset::Shake
    );
    assert_eq!(shake_seq.trigger, Some(1));
    assert!(
        find_node_by_key(&overlay, "kv-shake-1").is_none(),
        "kv-group must stay at a constant tree depth with no kv-shake-* wrapper"
    );
    let ViewNode::Box {
        props: pop_slot_props,
        ..
    } = find_node_by_key(&overlay, "kv-score-pop-slot").expect("fixed-height pop slot")
    else {
        panic!("expected Box for kv-score-pop-slot");
    };
    assert_eq!(pop_slot_props.style.height, Some(18.0));
    let ViewNode::Text {
        props: pop_props, ..
    } = find_node_by_key(&overlay, "kv-score-pop").expect("stable kv-score-pop node")
    else {
        panic!("expected Text for kv-score-pop");
    };
    let pop_seq = pop_props
        .style
        .effect_sequence
        .expect("pop-up sequence on kv-score-pop");
    assert_eq!(pop_seq.preset, runeshell_luau::EffectSequencePreset::PopUp);
    assert_eq!(pop_seq.trigger, Some(2));

    // 4. 2-mod 3-key COMBO ["Super", "Shift", "K"] -> (20 + 15 + 10) * 1 = +45 -> COMBO 2 · 80
    send_chord(&mut mgr, &["Super", "Shift", "K"], &mut now_ms);
    let overlay = mgr
        .render_overlay(&id, &OverlayCtx::default())
        .expect("overlay");
    texts.clear();
    collect_texts(&overlay, &mut texts);
    assert!(texts.iter().any(|s| s == "COMBO 2 · 80"), "got {texts:?}");

    // 5. Verify multiplier progression across streaks 5 (x2), 10 (x3), 15 (x4), 20 (x5), 30 (x6), 40 (x7), 50 (x8)
    let milestones = [
        (5, "COMBO 5 ×2"),
        (10, "COMBO 10 ×3"),
        (15, "COMBO 15 ×4"),
        (20, "COMBO 20 ×5"),
        (30, "COMBO 30 ×6"),
        (40, "COMBO 40 ×7"),
        (50, "COMBO 50 ×8"),
    ];
    let mut current_streak = 2;
    for (target, expected_prefix) in milestones {
        while current_streak < target {
            send_chord(&mut mgr, &["Super", "j"], &mut now_ms);
            current_streak += 1;
        }
        let ov = mgr
            .render_overlay(&id, &OverlayCtx::default())
            .expect("overlay");
        texts.clear();
        collect_texts(&ov, &mut texts);
        assert!(
            texts.iter().any(|s| s.starts_with(expected_prefix)),
            "at streak {target}, expected banner starting with '{expected_prefix}', got {texts:?}"
        );
        if target >= 10 {
            let ViewNode::Box {
                props: banner_props,
                ..
            } = find_node_by_key(&ov, "kv-combo-banner").expect("combo banner")
            else {
                panic!("expected Box for kv-combo-banner");
            };
            assert_eq!(
                banner_props.style.motion,
                Some(runeshell_luau::SpringSpec::Preset("glide".to_owned())),
                "combo banner must use native OKLab glide spring"
            );
            assert!(
                banner_props.style.loop_opacity.is_some(),
                "Tier 2+ combo banner must use native loop_opacity glow pulse"
            );
        }
        if target >= 20 {
            let ViewNode::Col {
                props: group_props, ..
            } = find_node_by_key(&ov, "kv-group").expect("kv-group")
            else {
                panic!("expected Col for kv-group");
            };
            assert_eq!(
                group_props.style.effect_sequence.map(|s| s.preset),
                Some(runeshell_luau::EffectSequencePreset::Jitter),
                "Tier 3 combo group must use native repeating jitter sequence"
            );
        }
    }

    // Verify ZERO every_ms animation timers and ZERO sub-50ms after_ms timers across the entire burst!
    let timers = host.timers();
    assert!(
        !timers
            .iter()
            .any(|(_, t)| matches!(t, TimerSpec::EveryMs { .. })),
        "felixzsh.key-visualizer must not schedule any every_ms timers, got {timers:?}"
    );
    assert!(
        !timers
            .iter()
            .any(|(_, t)| matches!(t, TimerSpec::AfterMs { delay_ms, .. } if *delay_ms < 50)),
        "felixzsh.key-visualizer must not schedule any after_ms < 50ms timers, got {timers:?}"
    );
    assert!(
        timers.iter().any(
            |(_, t)| matches!(t, TimerSpec::AfterMs { topic, .. } if topic == "kv.history_tick")
        ),
        "exact-deadline history expiry must use one-shot after_ms"
    );

    // 6. Combo streak window expiry resets count/multiplier while preserving score
    mgr.on_event("kv.combo_window", json!({}));
    let ov = mgr
        .render_overlay(&id, &OverlayCtx::default())
        .expect("overlay");
    texts.clear();
    collect_texts(&ov, &mut texts);
    assert!(
        texts.iter().any(|s| s.starts_with("SCORE ")),
        "expired combo window should fall back to SCORE banner, got {texts:?}"
    );
}

#[test]
fn key_visualizer_dpad_offset_synthetic_arrow_and_super_drag_bind_swap() {
    let host = TestHostBridge::new();
    let (mut mgr, id) = load_extension(host.clone(), "felixzsh.key-visualizer");
    let state_path = "/run/user/1000/omarchy-key-visualizer.json";
    let super_path = "/run/user/1000/omarchy-key-visualizer-super";
    let config_path = "/home/tester/.config/omarchy/key-visualizer.json";

    // 1. D-pad nudge left (-4, 0) & up (0, -4) -> persists offsets & emits synthetic arrow preview
    mgr.on_action(&id, "nudge", json!({ "dx": -1, "dy": 0 }))
        .expect("nudge left");
    let state_json: serde_json::Value =
        serde_json::from_str(&host.read_file(state_path).expect("state file")).expect("json");
    assert_eq!(state_json["keys"], json!(["←"]));

    mgr.on_action(&id, "nudge", json!({ "dx": 0, "dy": -1 }))
        .expect("nudge up");
    let state_json: serde_json::Value =
        serde_json::from_str(&host.read_file(state_path).expect("state file")).expect("json");
    assert_eq!(state_json["keys"], json!(["↑"]));

    let cfg_json: serde_json::Value =
        serde_json::from_str(&host.read_file(config_path).expect("config file")).expect("json");
    assert_eq!(cfg_json["offsetX"], json!(-4));
    assert_eq!(cfg_json["offsetY"], json!(-4));

    // Choosing a preset position resets offsets to (0, 0)
    mgr.on_action(&id, "set_position", json!({ "value": "top-right" }))
        .expect("set position");
    let cfg_json: serde_json::Value =
        serde_json::from_str(&host.read_file(config_path).expect("config file")).expect("json");
    assert_eq!(cfg_json["position"], json!("top-right"));
    assert_eq!(cfg_json["offsetX"], json!(0));
    assert_eq!(cfg_json["offsetY"], json!(0));

    // 2. SUPER+drag: holding Super switches input mode to "regions" and sets hit_region = true on card
    let _ = host.take_ui_commands();
    let _ = host.take_hyprland_calls();
    host.set_file(super_path, "1");
    mgr.on_event("kv.super", json!({}));

    let ui_cmds = host.take_ui_commands();
    assert!(
        ui_cmds.iter().any(|(_, c)| matches!(
            c,
            UiCommand::SetInputMode {
                mode: OverlayInputMode::Regions
            }
        )),
        "holding Super while overlay is visible must switch input mode to regions"
    );

    let overlay = mgr
        .render_overlay(&id, &OverlayCtx::default())
        .expect("overlay");
    match find_node_by_key(&overlay, "kv-card") {
        Some(ViewNode::Col { props, .. }) => assert!(
            props.events.hit_region,
            "kv-card must expose hit_region = true when Super is held"
        ),
        other => panic!("expected kv-card Col, got {other:?}"),
    }

    // Hovering card while Super is held unbinds SUPER + mouse:272/273 via hyprland.eval
    mgr.on_action(&id, "card_hover", json!({ "hovered": true }))
        .expect("card hover");
    let hypr_calls = host.take_hyprland_calls();
    assert_eq!(hypr_calls.len(), 1);
    assert_eq!(hypr_calls[0].0, "eval");
    let unbind_cmd = hypr_calls[0].1.as_str().expect("eval string");
    assert!(unbind_cmd.contains("hl.unbind('SUPER + mouse:272')"));
    assert!(unbind_cmd.contains("hl.unbind('SUPER + mouse:273')"));

    // Drag card (+40, +24) and release -> persists offsetX=40, offsetY=24 to key-visualizer.json
    mgr.on_action(&id, "card_drag", json!({ "phase": "start" }))
        .expect("drag start");
    mgr.on_action(
        &id,
        "card_drag",
        json!({ "phase": "move", "dx": 40, "dy": 24 }),
    )
    .expect("drag move");
    mgr.on_action(&id, "card_drag", json!({ "phase": "end" }))
        .expect("drag end");
    let cfg_json: serde_json::Value =
        serde_json::from_str(&host.read_file(config_path).expect("config file")).expect("json");
    assert_eq!(cfg_json["offsetX"], json!(40));
    assert_eq!(cfg_json["offsetY"], json!(24));

    // Releasing Super rebinds SUPER + mouse:272/273 and restores click-through input mode ("none")
    let _ = host.take_ui_commands();
    let _ = host.take_hyprland_calls();
    host.set_file(super_path, "0");
    mgr.on_event("kv.super", json!({}));

    let hypr_rebind = host.take_hyprland_calls();
    assert_eq!(hypr_rebind.len(), 1);
    assert_eq!(hypr_rebind[0].0, "eval");
    let rebind_cmd = hypr_rebind[0].1.as_str().expect("eval string");
    assert!(rebind_cmd.contains("hl.bind('SUPER + mouse:272'"));
    assert!(rebind_cmd.contains("hl.bind('SUPER + mouse:273'"));

    let ui_after = host.take_ui_commands();
    assert!(
        ui_after.iter().any(|(_, c)| matches!(
            c,
            UiCommand::SetInputMode {
                mode: OverlayInputMode::None
            }
        )),
        "releasing Super must restore click-through input mode"
    );
}

// ============================================================================
// Regression Tests: Live-Integration Edge Cases & Protocol Hardening
// ============================================================================

#[test]
fn omargb_chunked_rx_zero_devices_and_corrupt_packet_resilience() {
    // 1. Fragmented TCP reads (5 bytes per recv) reassemble cleanly across full v4 handshake + 2 devices
    let host_frag = TestHostBridge::new();
    host_frag.set_tcp_max_chunk(Some(5));
    let (mut mgr_frag, id_frag) = load_extension(host_frag, "io.github.ilkaydnc.omargb");
    let bar = mgr_frag
        .render_bar(&id_frag, &MonitorCtx::default())
        .expect("bar");
    match find_node_by_key(&bar, "omargb-bar-dot") {
        Some(ViewNode::Dot { fill, props, .. }) => {
            assert_eq!(fill.as_deref(), Some("#ff0000"));
            assert_eq!(props.events.tooltip.as_deref(), Some("RuneGB · 2 devices"));
        }
        other => panic!("expected lit Dot after fragmented TCP reassembly, got {other:?}"),
    }

    // 2. 0-device OpenRGB server connects cleanly with transparent dot + 0.85 border and empty-state text
    let host_empty = TestHostBridge::new();
    host_empty.set_openrgb_mode(OpenRgbMode::Server {
        protocol_version: 4,
        timeout_version_probe: false,
        inject_device_list_updated_once: false,
        devices: Vec::new(),
    });
    let (mut mgr_empty, id_empty) = load_extension(host_empty, "io.github.ilkaydnc.omargb");
    let bar_empty = mgr_empty
        .render_bar(&id_empty, &MonitorCtx::default())
        .expect("bar");
    match find_node_by_key(&bar_empty, "omargb-bar-dot") {
        Some(ViewNode::Dot {
            fill,
            border_color,
            props,
            ..
        }) => {
            assert_eq!(fill.as_deref(), Some("transparent"));
            assert_eq!(border_color.as_deref(), Some("#c0caf5d9"));
            assert_eq!(props.events.tooltip.as_deref(), Some("RuneGB · 0 devices"));
        }
        other => panic!("expected transparent connected Dot, got {other:?}"),
    }
    let panel_empty = mgr_empty
        .render_panel(&id_empty, &PanelCtx::default())
        .expect("panel");
    let mut texts = Vec::new();
    collect_texts(&panel_empty, &mut texts);
    assert!(texts.iter().any(|t| t == "No devices found"));

    // 3. Corrupt OpenRGB packets: bad magic, >4 MiB payload cap, truncated payload
    let mut bad_magic = vec![b'N', b'O', b'P', b'E'];
    bad_magic.extend_from_slice(&[0u8; 12]);

    let mut oversized_hdr = Vec::with_capacity(16);
    oversized_hdr.extend_from_slice(b"ORGB");
    oversized_hdr.extend_from_slice(&0u32.to_le_bytes());
    oversized_hdr.extend_from_slice(&PKT_REQUEST_PROTOCOL_VERSION.to_le_bytes());
    oversized_hdr.extend_from_slice(&(4u32 * 1024 * 1024 + 1).to_le_bytes());

    let mut truncated_pkt = Vec::with_capacity(20);
    truncated_pkt.extend_from_slice(b"ORGB");
    truncated_pkt.extend_from_slice(&0u32.to_le_bytes());
    truncated_pkt.extend_from_slice(&PKT_REQUEST_PROTOCOL_VERSION.to_le_bytes());
    truncated_pkt.extend_from_slice(&100u32.to_le_bytes());
    truncated_pkt.extend_from_slice(&[1, 2, 3, 4]);

    for (label, raw) in [
        ("bad magic", bad_magic),
        ("oversized >4MiB", oversized_hdr),
        ("truncated payload", truncated_pkt),
    ] {
        let host_corrupt = TestHostBridge::new();
        host_corrupt.set_openrgb_mode(OpenRgbMode::RawReplies(vec![Ok(raw)]));
        let (mut mgr_c, id_c) = load_extension(host_corrupt, "io.github.ilkaydnc.omargb");
        assert_eq!(
            mgr_c.extension_status(&id_c),
            Some(&ExtensionStatus::Active),
            "{label} must not crash extension"
        );
        let bar_c = mgr_c
            .render_bar(&id_c, &MonitorCtx::default())
            .expect("bar");
        match find_node_by_key(&bar_c, "omargb-bar-dot") {
            Some(ViewNode::Dot { props, .. }) => {
                assert_eq!(
                    props.events.tooltip.as_deref(),
                    Some("RuneGB · not connected"),
                    "{label} must drop connection cleanly"
                );
            }
            other => panic!("expected disconnected Dot for {label}, got {other:?}"),
        }
    }
}

#[test]
fn omargb_dropdown_collision_key_action_and_set_all_cancels_preview() {
    let host = TestHostBridge::new();
    let (mut mgr, id) = load_extension(host.clone(), "io.github.ilkaydnc.omargb");
    let _ = host.take_sent_packets();

    // 1. Expand device 1 and verify dropdown payload uses `device_index` (not colliding `index`)
    mgr.on_action(&id, "toggle_expand", json!({ "index": 1 }))
        .expect("expand");
    let panel = mgr.render_panel(&id, &PanelCtx::default()).expect("panel");
    match find_node_by_key(&panel, "device-mode:1") {
        Some(ViewNode::Dropdown {
            on_change: Some(act),
            ..
        }) => {
            assert_eq!(act.handler, "set_mode");
            let payload = act.payload.as_ref().expect("dropdown payload");
            assert_eq!(payload.get("device_index"), Some(&json!(1)));
            assert!(
                payload.get("index").is_none(),
                "dropdown action payload must not use `index` key that luau_renderer overwrites"
            );
        }
        other => panic!("expected mode dropdown with on_change, got {other:?}"),
    }

    // Simulate luau_renderer merging `{ value, label, index }` on top of `{ device_index: 1 }`
    mgr.on_action(
        &id,
        "set_mode",
        json!({
            "device_index": 1,
            "index": 2,
            "value": "1",
            "label": "Static"
        }),
    )
    .expect("set_mode merged payload");
    let pkts = host.take_sent_packets();
    assert_eq!(pkts.len(), 1);
    assert_eq!(
        pkts[0].0, 0,
        "must target device 0 (rowIndex 1 via device_index), not colliding option index 2"
    );
    assert_eq!(pkts[0].1, PKT_RGBCONTROLLER_UPDATEMODE);
    let mode_idx = i32::from_le_bytes([pkts[0].2[4], pkts[0].2[5], pkts[0].2[6], pkts[0].2[7]]);
    assert_eq!(mode_idx, 1);

    // 2. LuauPanelSurface dispatches keyboard shortcuts with action_id = "key"
    let _ = host.take_ui_commands();
    let _ = host.take_sent_packets();
    mgr.on_action(&id, "key", json!({ "key": "a" }))
        .expect("key 'a' applyAccent");
    assert!(
        !host.take_sent_packets().is_empty(),
        "action_id 'key' with 'a' must apply accent"
    );
    mgr.on_action(&id, "key", json!({ "key": "Escape" }))
        .expect("key 'Escape'");
    assert!(
        host.take_ui_commands()
            .iter()
            .any(|(_, c)| matches!(c, UiCommand::ClosePanel { .. })),
        "action_id 'key' with 'Escape' must close panel"
    );

    // 3. setAll cancels queued 40ms HSV preview colors so delayed flush cannot overwrite setAll
    let _ = host.take_sent_packets();
    mgr.on_action(
        &id,
        "preview_hsv",
        json!({ "index": 1, "field": "h", "value": 0 }),
    )
    .expect("queue preview");
    mgr.on_action(&id, "set_all", json!({ "color": "#00e5ff" }))
        .expect("set_all");
    let set_all_pkts = host.take_sent_packets();
    assert_eq!(set_all_pkts.len(), 2);
    // Now fire the stale 40ms flush timer — must send ZERO packets!
    mgr.on_event("omargb.flush_colors", json!({}));
    assert!(
        host.take_sent_packets().is_empty(),
        "setAll must clear pending preview colors so flush_colors cannot overwrite it"
    );
}

#[test]
fn runegb_panel_fits_card_width_and_aligns_sections_and_expanded_controls() {
    let host = TestHostBridge::new();
    let (mut mgr, id) = load_extension(host, "io.github.ilkaydnc.omargb");

    // Expand device 1 so both collapsed and expanded geometry are checked.
    mgr.on_action(&id, "toggle_expand", json!({ "index": 1 }))
        .expect("expand device 1");

    for inner_width in [350.0_f32, 290.0_f32, 160.0_f32] {
        let expected_inner = inner_width.max(160.0);
        let expected_controls = (expected_inner - 26.0).max(120.0);
        assert!(
            26.0 + expected_controls <= expected_inner,
            "expanded controls must fit inside inner width {expected_inner}"
        );
        let ctx = PanelCtx {
            width: inner_width,
            max_height: 600.0,
            ..PanelCtx::default()
        };
        let panel = mgr.render_panel(&id, &ctx).expect("panel node");

        // 1. Root scroll must not add redundant outer padding and must use panelCtx inner bounds directly.
        match &panel {
            ViewNode::Scroll { props, .. } => {
                assert_eq!(props.events.key.as_deref(), Some("omargb-panel"));
                assert!(
                    props.style.padding.is_none(),
                    "panel_card_frame already supplies outer card padding"
                );
                assert_eq!(props.style.width, Some(expected_inner));
                assert_eq!(props.style.max_height, Some(600.0));
            }
            other => panic!("expected root ViewNode::Scroll, got {other:?}"),
        }

        // 2. Hero title is RuneGB and trailing master-stealth toggle has compact explicit width.
        match find_node_by_key(&panel, "omargb-hero") {
            Some(ViewNode::PanelHero {
                title, trailing, ..
            }) => {
                assert_eq!(title, "RuneGB");
                match trailing.as_deref() {
                    Some(ViewNode::Toggle { props, .. }) => {
                        assert_eq!(props.events.key.as_deref(), Some("master-stealth"));
                        assert!(
                            props.style.width.is_some_and(|w| w <= 40.0),
                            "hero trailing toggle must have compact explicit width so it does not overflow"
                        );
                    }
                    other => panic!("expected master-stealth Toggle trailing hero, got {other:?}"),
                }
            }
            other => panic!("expected PanelHero, got {other:?}"),
        }

        // 3. Theme-sync row and device headers stay flush with inner_width (no inward drift),
        //    and the flex label sets min_width = 0 so narrow widths truncate cleanly.
        match find_node_by_key(&panel, "theme-sync-row") {
            Some(ViewNode::Col {
                props, children, ..
            }) => {
                assert_eq!(props.style.width, Some(expected_inner));
                assert!(props.style.padding.is_none());
                match children.first() {
                    Some(ViewNode::Row {
                        children: row_children,
                        ..
                    }) => match row_children.first() {
                        Some(ViewNode::Text {
                            text,
                            props: text_props,
                            ..
                        }) => {
                            assert_eq!(text, "Follow the theme accent");
                            assert_eq!(text_props.style.min_width, Some(0.0));
                        }
                        other => panic!("expected theme-sync label Text, got {other:?}"),
                    },
                    other => panic!("expected theme-sync header Row, got {other:?}"),
                }
            }
            other => panic!("expected theme-sync-row Col, got {other:?}"),
        }
        match find_node_by_key(&panel, "theme-sync-toggle") {
            Some(ViewNode::Toggle { props, .. }) => {
                assert!(
                    props.style.width.is_some_and(|w| w <= 40.0),
                    "theme-sync toggle switch must have compact explicit width"
                );
            }
            other => panic!("expected theme-sync-toggle, got {other:?}"),
        }

        match find_node_by_key(&panel, "device-header:1") {
            Some(ViewNode::Row { props, .. }) => {
                assert_eq!(props.style.width, Some(expected_inner));
                let pad = props.style.padding.expect("vertical padding");
                assert_eq!(
                    pad.left, 0.0,
                    "device row must align flush with section headers"
                );
                assert_eq!(pad.right, 0.0, "device row must align flush on right edge");
            }
            other => panic!("expected device-header:1 Row, got {other:?}"),
        }

        // Refresh button and per-device power button share identical compact width for vertical alignment.
        let refresh_w = match find_node_by_key(&panel, "refresh-devices") {
            Some(ViewNode::Button { props, .. }) => props.style.width,
            other => panic!("expected refresh-devices Button, got {other:?}"),
        };
        let power_w = match find_node_by_key(&panel, "device-power:1") {
            Some(ViewNode::Button { props, .. }) => props.style.width,
            other => panic!("expected device-power:1 Button, got {other:?}"),
        };
        assert_eq!(refresh_w, Some(28.0));
        assert_eq!(power_w, refresh_w);

        // 4. Swatch rows (both all-devices and expanded per-device) never overflow their available width.
        for (swatch_row_key, available) in [
            ("swatch:all:row", expected_inner),
            ("swatch:dev:1:row", expected_controls),
        ] {
            match find_node_by_key(&panel, swatch_row_key) {
                Some(ViewNode::Row {
                    props, children, ..
                }) => {
                    assert_eq!(props.style.width, Some(available));
                    let gap = props.style.gap.unwrap_or(0.0);
                    let dot_total: f32 = children
                        .iter()
                        .map(|c| match c {
                            ViewNode::Dot { diameter, .. } => *diameter,
                            other => panic!("expected Dot in `{swatch_row_key}`, got {other:?}"),
                        })
                        .sum();
                    let min_row_w = dot_total + gap * children.len().saturating_sub(1) as f32;
                    assert!(
                        min_row_w <= available,
                        "`{swatch_row_key}` min width {min_row_w} exceeds available {available}"
                    );
                }
                other => panic!("expected `{swatch_row_key}` Row, got {other:?}"),
            }
        }

        // 5. Expanded device controls fit strictly within inner_width - 26px indent.
        for key in [
            "device-mode:1",
            "swatch:dev:1:row",
            "slider-hue:1",
            "slider-sat:1",
            "slider-val:1",
            "slider-brightness:1",
            "slider-speed:1",
            "save-device:1",
        ] {
            let node = find_node_by_key(&panel, key)
                .unwrap_or_else(|| panic!("expected expanded node `{key}`"));
            let w = match node {
                ViewNode::Dropdown { props, .. }
                | ViewNode::Row { props, .. }
                | ViewNode::Slider { props, .. }
                | ViewNode::Button { props, .. } => props.style.width,
                other => panic!("unexpected node type for `{key}`: {other:?}"),
            };
            assert_eq!(
                w,
                Some(expected_controls),
                "`{key}` must fit strictly inside expanded controls width"
            );
        }
    }
}

#[test]
fn key_visualizer_malformed_json_partial_chord_anchor_and_rune_drag() {
    let host = TestHostBridge::new();
    let (mut mgr, id) = load_extension(host.clone(), "felixzsh.key-visualizer");
    let state_path = "/run/user/1000/omarchy-key-visualizer.json";
    let super_path = "/run/user/1000/omarchy-key-visualizer-super";
    let config_path = "/home/tester/.config/omarchy/key-visualizer.json";

    // 1. Malformed JSON in runtime state and config files never crashes extension
    for bad in ["{not valid json", "", "null", "[1,2,3]"] {
        host.set_file(state_path, bad);
        mgr.on_event(
            "kv.state",
            json!({ "now_ms": 500, "now_sec": 1_700_000_000 }),
        );
        host.set_file(config_path, bad);
        mgr.on_event("kv.config", json!({}));
        assert_eq!(mgr.extension_status(&id), Some(&ExtensionStatus::Active));
    }

    // 2. Partial chord release combo scoring:
    //    ["Super", "Space"] -> ["Super"] -> [] scores COMBO 1 (+25) and drops "Super" on release
    //    ["Shift"] -> ["a"] -> [] drops "Shift" immediately and scores HIT (+10) -> total 35
    mgr.on_action(&id, "toggle_combo_mode", json!({ "checked": true }))
        .expect("combo on");
    mgr.on_action(&id, "set_history_count", json!({ "value": 3 }))
        .expect("history 3");
    let t = 1_700_000_000i64;
    host.set_file(
        state_path,
        &format!(r#"{{"keys":["Super","Space"],"t":{t}}}"#),
    );
    mgr.on_event("kv.state", json!({ "now_ms": 1000, "now_sec": t }));
    // Partial release: Space up while Super still held -> completes ["Super","Space"]!
    host.set_file(state_path, &format!(r#"{{"keys":["Super"],"t":{t}}}"#));
    mgr.on_event("kv.state", json!({ "now_ms": 1030, "now_sec": t }));
    // Final release: Super up -> drops modifier-only "Super"
    host.set_file(state_path, &format!(r#"{{"keys":[],"t":{t}}}"#));
    mgr.on_event("kv.state", json!({ "now_ms": 1060, "now_sec": t }));

    let ov1 = mgr
        .render_overlay(&id, &OverlayCtx::default())
        .expect("overlay after partial release");
    let mut texts = Vec::new();
    collect_texts(&ov1, &mut texts);
    assert!(
        texts.iter().any(|s| s == "COMBO 1 · 25"),
        "partial release Super+Space -> Super must score COMBO 1 (+25), got {texts:?}"
    );
    let ViewNode::Col {
        children: ov1_rows, ..
    } = find_node_by_key(&ov1, "kv-card").expect("kv-card")
    else {
        panic!("expected Col for kv-card");
    };
    assert_eq!(
        ov1_rows.len(),
        1,
        "trailing modifier-only Super must be dropped on release"
    );

    // Transition ["Shift"] -> ["a"] -> [] drops Shift and scores HIT (+10 -> 35)
    host.set_file(state_path, &format!(r#"{{"keys":["Shift"],"t":{t}}}"#));
    mgr.on_event("kv.state", json!({ "now_ms": 1100, "now_sec": t }));
    host.set_file(state_path, &format!(r#"{{"keys":["a"],"t":{t}}}"#));
    mgr.on_event("kv.state", json!({ "now_ms": 1130, "now_sec": t }));
    host.set_file(state_path, &format!(r#"{{"keys":[],"t":{t}}}"#));
    mgr.on_event("kv.state", json!({ "now_ms": 1160, "now_sec": t }));

    let ov2 = mgr
        .render_overlay(&id, &OverlayCtx::default())
        .expect("overlay after Shift -> a");
    texts.clear();
    collect_texts(&ov2, &mut texts);
    assert!(
        texts.iter().any(|s| s == "COMBO 1 · 35"),
        "Shift -> a should drop Shift and score HIT +10, got {texts:?}"
    );
    let ViewNode::Col {
        children: ov2_rows, ..
    } = find_node_by_key(&ov2, "kv-card").expect("kv-card")
    else {
        panic!("expected Col for kv-card");
    };
    assert_eq!(ov2_rows.len(), 2, "Shift must not occupy a history row");

    // 3. Bottom-center D-pad nudge UP (offsetY = -4) stays bottom-anchored (never teleports to top!)
    mgr.on_action(&id, "set_position", json!({ "value": "bottom-center" }))
        .expect("bottom-center");
    mgr.on_action(&id, "nudge", json!({ "dx": 0, "dy": -1 }))
        .expect("nudge up 4px");
    let ov_nudge = mgr
        .render_overlay(&id, &OverlayCtx::default())
        .expect("overlay after nudge");
    match &ov_nudge {
        ViewNode::Col { props, .. } => {
            assert_eq!(
                props.style.justify,
                Some(Justify::End),
                "nudging up 4px from bottom-center must stay bottom-anchored"
            );
            let pad = props.style.padding.expect("padding");
            assert!((pad.top - 0.0).abs() < 0.01);
            assert!(
                (pad.bottom - 71.0).abs() < 0.01,
                "got pad.bottom={}",
                pad.bottom
            );
        }
        other => panic!("expected root Col, got {other:?}"),
    }

    // 4. Rune drag phases: "down" -> cumulative "move" -> "up", plus cancelled drag revert
    host.set_file(super_path, "1");
    mgr.on_event("kv.super", json!({}));
    mgr.on_action(&id, "card_drag", json!({ "phase": "down" }))
        .expect("drag down");
    mgr.on_action(
        &id,
        "card_drag",
        json!({ "phase": "move", "dx": 10, "dy": 6 }),
    )
    .expect("drag move 1");
    // Second cumulative move from drag origin (0, -4): origin + (40, 24) = (40, 20)
    mgr.on_action(
        &id,
        "card_drag",
        json!({ "phase": "move", "dx": 40, "dy": 24 }),
    )
    .expect("drag move 2");
    mgr.on_action(
        &id,
        "card_drag",
        json!({ "phase": "up", "dx": 40, "dy": 24, "cancelled": false }),
    )
    .expect("drag up");
    let cfg_json: serde_json::Value =
        serde_json::from_str(&host.read_file(config_path).expect("config")).expect("json");
    assert_eq!(cfg_json["offsetX"], json!(40));
    assert_eq!(cfg_json["offsetY"], json!(20));

    // Cancelled drag reverts to drag origin (40, 20) and restores input mode to Regions
    let _ = host.take_ui_commands();
    mgr.on_action(&id, "card_drag", json!({ "phase": "down" }))
        .expect("drag2 down");
    mgr.on_action(
        &id,
        "card_drag",
        json!({ "phase": "move", "dx": 150, "dy": -120 }),
    )
    .expect("drag2 move");
    mgr.on_action(
        &id,
        "card_drag",
        json!({ "phase": "up", "dx": 150, "dy": -120, "cancelled": true }),
    )
    .expect("drag2 cancelled up");

    let cfg_after_cancel: serde_json::Value =
        serde_json::from_str(&host.read_file(config_path).expect("config")).expect("json");
    assert_eq!(
        cfg_after_cancel["offsetX"],
        json!(40),
        "cancelled drag must revert offsetX to origin"
    );
    assert_eq!(
        cfg_after_cancel["offsetY"],
        json!(20),
        "cancelled drag must revert offsetY to origin"
    );
    let cancel_ui = host.take_ui_commands();
    assert!(
        cancel_ui.iter().any(|(_, c)| matches!(
            c,
            UiCommand::SetInputMode {
                mode: OverlayInputMode::Regions
            }
        )),
        "ending/cancelling drag while Super held must restore Regions input mode"
    );
}

#[test]
fn regression_key_visualizer_panel_layout_bounds_dpad_and_untruncated_labels() {
    let host = TestHostBridge::new();
    let (mut mgr, id) = load_extension(host, "felixzsh.key-visualizer");

    // 1. Validate standard widths (222px inner of 250px card, 250px, 280px, 320px)
    for panel_w in [222.0_f32, 250.0_f32, 280.0_f32, 320.0_f32] {
        let panel = mgr
            .render_panel(
                &id,
                &PanelCtx {
                    width: panel_w,
                    font_scale: 1.0,
                    ..PanelCtx::default()
                },
            )
            .expect("key-visualizer panel");

        // Root uses panel_ctx.width with NO redundant outer padding
        match &panel {
            ViewNode::Col { props, .. } => {
                assert_eq!(props.style.width, Some(panel_w));
                assert!(
                    props.style.padding.is_none(),
                    "key-visualizer root must not duplicate panel_card_frame padding"
                );
            }
            other => panic!("expected root Col, got {other:?}"),
        }

        // Filter row fits inline with a bounded segmented width strictly leaving room for "Filter" + gap
        match find_node_by_key(&panel, "kv-filter-row") {
            Some(ViewNode::Row { props, .. }) => {
                assert_eq!(props.style.width, Some(panel_w));
            }
            other => {
                panic!("expected inline Row for kv-filter-row at width {panel_w}, got {other:?}")
            }
        }
        match find_node_by_key(&panel, "kv-mode-segmented") {
            Some(ViewNode::Segmented { props, options, .. }) => {
                assert_eq!(options.len(), 2);
                let seg_w = props
                    .style
                    .width
                    .expect("segmented control inside Row must set explicit bounded width");
                assert!(
                    seg_w + 52.0 + 8.0 <= panel_w + 0.01,
                    "segmented width ({seg_w}) + Filter label + gap overflows {panel_w}"
                );
            }
            other => panic!("expected Segmented, got {other:?}"),
        }

        // D-pad is centered with compact directional buttons whose arrows are centered
        match find_node_by_key(&panel, "kv-dpad") {
            Some(ViewNode::Row { props, .. }) => {
                assert_eq!(props.style.width, Some(panel_w));
                assert_eq!(props.style.justify, Some(Justify::Center));
            }
            other => panic!("expected centered Row for kv-dpad, got {other:?}"),
        }
        for (btn_key, expect_square) in [
            ("kv-dpad-left", true),
            ("kv-dpad-right", true),
            ("kv-dpad-up", false),
            ("kv-dpad-down", false),
        ] {
            match find_node_by_key(&panel, btn_key) {
                Some(ViewNode::Button { props, .. }) => {
                    assert_eq!(
                        props.style.justify,
                        Some(Justify::Center),
                        "{btn_key} arrow must be horizontally centered"
                    );
                    let bw = props.style.width.expect("dpad button width");
                    let bh = props.style.height.expect("dpad button height");
                    assert!(bw <= 42.0, "{btn_key} width {bw} should be compact");
                    if expect_square {
                        assert!(
                            (bw - bh).abs() < 0.01,
                            "{btn_key} should be square ({bw}x{bh})"
                        );
                    }
                }
                other => panic!("expected Button for {btn_key}, got {other:?}"),
            }
        }

        // Linger & History labels live above steppers (never truncated beside the stepper!)
        match find_node_by_key(&panel, "kv-linger-label") {
            Some(ViewNode::Text { text, .. }) => assert_eq!(text, "Linger (seconds)"),
            other => panic!("expected kv-linger-label Text above stepper, got {other:?}"),
        }
        match find_node_by_key(&panel, "kv-history-label") {
            Some(ViewNode::Text { text, .. }) => assert_eq!(text, "History (count)"),
            other => panic!("expected kv-history-label Text above stepper, got {other:?}"),
        }
        for field_key in ["kv-linger-field", "kv-history-field"] {
            match find_node_by_key(&panel, field_key) {
                Some(ViewNode::NumberField { props, label, .. }) => {
                    assert!(
                        label.is_none(),
                        "{field_key} should keep its label in the header above so it never truncates"
                    );
                    let fw = props
                        .style
                        .width
                        .expect("number_field should have explicit bounded width");
                    assert!(fw <= 128.0 && fw < panel_w);
                }
                other => panic!("expected NumberField for {field_key}, got {other:?}"),
            }
        }
    }

    // 2. Narrow width (200px) gracefully stacks Filter label above full-width segmented control
    let narrow_panel = mgr
        .render_panel(
            &id,
            &PanelCtx {
                width: 200.0,
                font_scale: 1.0,
                ..PanelCtx::default()
            },
        )
        .expect("narrow panel");
    assert!(
        matches!(
            find_node_by_key(&narrow_panel, "kv-filter-row"),
            Some(ViewNode::Col { .. })
        ),
        "narrow width must stack Filter caption above segmented control to prevent clipping"
    );
    match find_node_by_key(&narrow_panel, "kv-mode-segmented") {
        Some(ViewNode::Segmented { props, .. }) => {
            assert_eq!(props.style.width, Some(200.0));
        }
        other => panic!("expected full-width Segmented in stacked filter, got {other:?}"),
    }

    // 3. Linger = 0 shows "never hide" beside the compact bounded stepper without overflow
    mgr.on_action(&id, "set_linger_secs", json!({ "value": 0 }))
        .expect("set linger 0");
    let zero_panel = mgr
        .render_panel(
            &id,
            &PanelCtx {
                width: 222.0,
                font_scale: 1.0,
                ..PanelCtx::default()
            },
        )
        .expect("linger=0 panel");
    assert!(find_node_by_key(&zero_panel, "kv-never-hide").is_some());
    match find_node_by_key(&zero_panel, "kv-linger-field") {
        Some(ViewNode::NumberField { props, .. }) => {
            let fw = props.style.width.expect("bounded linger stepper width");
            assert!(
                fw <= 120.0,
                "linger stepper ({fw}) must leave room for 'never hide' within 222px"
            );
        }
        other => panic!("expected kv-linger-field, got {other:?}"),
    }
}
