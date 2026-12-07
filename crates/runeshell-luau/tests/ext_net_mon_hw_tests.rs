use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use runeshell_luau::{
    BarSlotKind, CanvasOp, ExtensionManager, ExtensionStatus, HostBridge, HostError, HostResult,
    MonitorCtx, PanelCtx, ProcessRunOutput, ProcessRunRequest, ProcessSpawnRequest, ServiceDomain,
    SettingFieldKind, TimerSpec, UiCommand, ViewNode, XdgPaths,
};
use serde_json::json;

fn extensions_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("extensions")
}

// ============================================================================
// MockHostBridge tailored for Network, Monitor, Power & MV7+ Extensions
// ============================================================================

#[derive(Default)]
struct MockState {
    configs: HashMap<String, serde_json::Value>,
    files: HashMap<String, Vec<u8>>,
    ui_commands: Vec<(String, UiCommand)>,
    ipc_registered: Vec<(String, String)>,
    timers: Vec<(String, TimerSpec)>,
    timers_cancelled: Vec<(String, String)>,
    service_calls: Vec<(String, ServiceDomain, String, serde_json::Value)>,
    process_runs: Vec<ProcessRunRequest>,
    process_spawns: Vec<ProcessSpawnRequest>,

    network_snapshot: serde_json::Value,
    network_stats: serde_json::Value,
    hyprland_monitors: serde_json::Value,
    monitor_state_stdout: String,
    monitor_state_exit_code: i32,
    hyprctl_monitors_stdout: String,
    text_size_stdout: String,
    upower_state: serde_json::Value,
    power_profile_active: String,
    power_profile_list: Vec<String>,
    pipewire_nodes: serde_json::Value,
    mv7_status_stdout: String,
    mv7_permission_denied: bool,
}

#[derive(Default)]
struct MockHost {
    state: Mutex<MockState>,
}

impl MockHost {
    fn new() -> Arc<Self> {
        let host = Arc::new(Self::default());
        {
            let mut s = host.state.lock().expect("lock mock state");
            s.network_snapshot = json!({
                "available": true,
                "wireless_enabled": true,
                "connectivity": "full",
                "active_kind": "wifi",
                "active_iface": "wlan0",
                "active_ssid": "HomeFiber",
                "signal_strength": 88,
                "ipv4_address": "192.168.1.42",
                "gateway": "192.168.1.1",
                "ping_ms": 11.4,
                "packet_loss_pct": 0.0,
                "devices": [
                    {
                        "object_path": "/org/freedesktop/NetworkManager/Devices/2",
                        "iface": "wlan0",
                        "kind": "wifi",
                        "state": 100,
                        "connected": true,
                        "ipv4_address": "192.168.1.42",
                        "gateway": "192.168.1.1"
                    }
                ],
                "access_points": [
                    {
                        "ssid": "HomeFiber",
                        "bssid": "AA:BB:CC:DD:EE:01",
                        "strength": 88,
                        "frequency_mhz": 5180,
                        "band": "5ghz",
                        "secured": true,
                        "active": true,
                        "known": true
                    },
                    {
                        "ssid": "CafeGuest",
                        "bssid": "AA:BB:CC:DD:EE:02",
                        "strength": 54,
                        "frequency_mhz": 2437,
                        "band": "2.4ghz",
                        "secured": true,
                        "active": false,
                        "known": false
                    }
                ],
                "stats": {
                    "iface": "wlan0",
                    "rx_bytes": 104857600,
                    "tx_bytes": 20971520,
                    "rx_bytes_per_sec": 2621440.0,
                    "tx_bytes_per_sec": 524288.0
                }
            });
            s.network_stats = json!({
                "iface": "wlan0",
                "rx_bytes": 105906176,
                "tx_bytes": 21495808,
                "rx_bytes_per_sec": 1048576.0,
                "tx_bytes_per_sec": 262144.0
            });
            s.hyprland_monitors = json!([
                {
                    "id": 0,
                    "name": "eDP-1",
                    "width": 2560,
                    "height": 1440,
                    "scale": 1.6,
                    "active_workspace_id": 1,
                    "focused": true
                }
            ]);
            s.monitor_state_stdout = json!({
                "text_size": 12,
                "mirror": false,
                "monitors": [
                    {
                        "id": 0,
                        "name": "eDP-1",
                        "description": "Built-in Display",
                        "internal": true,
                        "focused": true,
                        "width": 2560,
                        "height": 1440,
                        "refresh": 120,
                        "scale": 1.6,
                        "x": 0,
                        "y": 0,
                        "transform": 0,
                        "brightness": 70,
                        "ppi": 210,
                        "modes": [
                            { "width": 2560, "height": 1440, "refresh": 60 },
                            { "width": 2560, "height": 1440, "refresh": 120 },
                            { "width": 1920, "height": 1080, "refresh": 60 }
                        ]
                    }
                ]
            })
            .to_string();
            s.upower_state = json!({
                "available": true,
                "on_battery": false,
                "battery": {
                    "is_present": false,
                    "percentage": 0.0,
                    "state": "unknown",
                    "time_to_empty": 0,
                    "time_to_full": 0,
                    "energy": 0.0,
                    "energy_rate": 0.0,
                    "energy_full": 0.0,
                    "energy_full_design": 0.0,
                    "capacity": 100.0
                },
                "power_profiles": {
                    "available": true,
                    "active_profile": "balanced",
                    "profiles": ["power-saver", "balanced", "performance"]
                },
                "charge_limit_enabled": false,
                "charge_limit_percent": 80,
                "usage_24h": []
            });
            s.power_profile_active = "balanced".to_owned();
            s.power_profile_list = vec![
                "power-saver".to_owned(),
                "balanced".to_owned(),
                "performance".to_owned(),
            ];
            s.pipewire_nodes = json!([]);
            s.mv7_status_stdout = json!({
                "muted": false,
                "mode": "manual",
                "gain": 21.5,
                "tone": 10,
                "hpf": "75",
                "denoiser": true,
                "popper_stopper": true,
                "limiter": true,
                "compressor": "medium",
                "reverb": {
                    "enabled": true,
                    "type": "studio",
                    "intensity": 30,
                    "monitor": true
                },
                "monitor_mix": {
                    "mic": 65,
                    "playback": 45
                }
            })
            .to_string();
        }
        host
    }

    fn with_state<R>(&self, f: impl FnOnce(&mut MockState) -> R) -> R {
        let mut guard = self.state.lock().expect("lock mock state");
        f(&mut guard)
    }
}

impl HostBridge for MockHost {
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

    fn timer_cancel(&self, ext_id: &str, timer_id: &str) -> HostResult<bool> {
        let mut s = self
            .state
            .lock()
            .map_err(|e| HostError::OperationFailed(e.to_string()))?;
        s.timers_cancelled
            .push((ext_id.to_owned(), timer_id.to_owned()));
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

    fn fs_exists(&self, _ext_id: &str, path: &str) -> HostResult<bool> {
        let s = self
            .state
            .lock()
            .map_err(|e| HostError::OperationFailed(e.to_string()))?;
        Ok(s.files.contains_key(path))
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
        let mut s = self
            .state
            .lock()
            .map_err(|e| HostError::OperationFailed(e.to_string()))?;
        let prog = request.program.clone();
        let args = request.args.clone();
        s.process_runs.push(request);

        if prog == "omarchy-monitor-state" {
            return Ok(ProcessRunOutput {
                exit_code: s.monitor_state_exit_code,
                stdout: s.monitor_state_stdout.clone(),
                stderr: String::new(),
                timed_out: false,
            });
        }
        if prog == "hyprctl" && args.first().map(String::as_str) == Some("monitors") {
            return Ok(ProcessRunOutput {
                exit_code: if s.hyprctl_monitors_stdout.is_empty() {
                    1
                } else {
                    0
                },
                stdout: s.hyprctl_monitors_stdout.clone(),
                stderr: String::new(),
                timed_out: false,
            });
        }
        if prog == "omarchy-display-text-size" && args.is_empty() {
            return Ok(ProcessRunOutput {
                exit_code: 0,
                stdout: s.text_size_stdout.clone(),
                stderr: String::new(),
                timed_out: false,
            });
        }
        if prog == "omarchy-audio-mv7plus" {
            if s.mv7_permission_denied {
                return Ok(ProcessRunOutput {
                    exit_code: 1,
                    stdout: String::new(),
                    stderr: "hidraw: permission denied (missing udev rule)".to_owned(),
                    timed_out: false,
                });
            }
            if args.iter().any(|a| a == "status") {
                return Ok(ProcessRunOutput {
                    exit_code: 0,
                    stdout: s.mv7_status_stdout.clone(),
                    stderr: String::new(),
                    timed_out: false,
                });
            }
            return Ok(ProcessRunOutput {
                exit_code: 0,
                stdout: "{}".to_owned(),
                stderr: String::new(),
                timed_out: false,
            });
        }

        Ok(ProcessRunOutput {
            exit_code: 0,
            stdout: String::new(),
            stderr: String::new(),
            timed_out: false,
        })
    }

    fn process_spawn(&self, _ext_id: &str, request: ProcessSpawnRequest) -> HostResult<u32> {
        let mut s = self
            .state
            .lock()
            .map_err(|e| HostError::OperationFailed(e.to_string()))?;
        s.process_spawns.push(request);
        Ok(9001)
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

        match (domain, method) {
            (ServiceDomain::Network, "status") => Ok(s.network_snapshot.clone()),
            (ServiceDomain::Network, "stats") => Ok(s.network_stats.clone()),
            (ServiceDomain::Network, "check_connectivity") => {
                Ok(s.network_snapshot["connectivity"].clone())
            }
            (ServiceDomain::Network, "scan" | "disconnect" | "set_radio") => Ok(json!(true)),
            (
                ServiceDomain::Network,
                "connect" | "forget" | "set_band" | "set_dns" | "open_captive_portal",
            ) => Ok(json!("ok")),
            (ServiceDomain::Hyprland, "monitors") => Ok(s.hyprland_monitors.clone()),
            (ServiceDomain::UPower, "state") => Ok(s.upower_state.clone()),
            (ServiceDomain::UPower, "set_charge_limit" | "top_up_once") => Ok(json!("ok")),
            (ServiceDomain::PowerProfiles, "active") => Ok(json!(s.power_profile_active)),
            (ServiceDomain::PowerProfiles, "list") => Ok(json!(s.power_profile_list)),
            (ServiceDomain::PowerProfiles, "set") => {
                if let Some(p) = params.as_str() {
                    s.power_profile_active = p.to_owned();
                }
                Ok(json!(s.power_profile_active))
            }
            (ServiceDomain::PipeWire, "nodes") => Ok(s.pipewire_nodes.clone()),
            _ => Ok(json!(null)),
        }
    }
}

// ============================================================================
// ViewNode Tree Inspection Helpers
// ============================================================================

fn walk_nodes<'a>(node: &'a ViewNode, out: &mut Vec<&'a ViewNode>) {
    out.push(node);
    match node {
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. }
        | ViewNode::Box { children, .. } => {
            for child in children {
                walk_nodes(child, out);
            }
        }
        ViewNode::PanelHero {
            trailing: Some(t), ..
        }
        | ViewNode::SectionHeader {
            trailing: Some(t), ..
        } => {
            walk_nodes(t, out);
        }
        _ => {}
    }
}

fn find_by_key<'a>(root: &'a ViewNode, target_key: &str) -> Option<&'a ViewNode> {
    let mut nodes = Vec::new();
    walk_nodes(root, &mut nodes);
    nodes.into_iter().find(|n| node_key(n) == Some(target_key))
}

fn node_key(node: &ViewNode) -> Option<&str> {
    match node {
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
    }
}

fn collect_all_texts(root: &ViewNode) -> Vec<String> {
    let mut nodes = Vec::new();
    walk_nodes(root, &mut nodes);
    let mut texts = Vec::new();
    for n in nodes {
        match n {
            ViewNode::Text { text, .. } => texts.push(text.clone()),
            ViewNode::Button { label, .. } => texts.push(label.clone()),
            ViewNode::Toggle { label, .. } => texts.push(label.clone()),
            ViewNode::PanelHero {
                title, subtitle, ..
            } => {
                texts.push(title.clone());
                if let Some(sub) = subtitle {
                    texts.push(sub.clone());
                }
            }
            ViewNode::SectionHeader { title, .. } => texts.push(title.clone()),
            ViewNode::MenuRow { label, .. } => texts.push(label.clone()),
            _ => {}
        }
    }
    texts
}

fn load_all_extensions(host: Arc<MockHost>) -> ExtensionManager {
    let mut mgr = ExtensionManager::with_dirs(host, Some(extensions_dir()), None);
    let errors = mgr.discover_and_load();
    assert!(
        errors.is_empty(),
        "expected zero load errors for bundled extensions, got: {errors:?}"
    );
    for id in [
        "omarchy.network",
        "omarchy.monitor",
        "omarchy.power",
        "omarchy.mv7plus",
    ] {
        assert_eq!(
            mgr.extension_status(id),
            Some(&ExtensionStatus::Active),
            "extension '{id}' must be Active"
        );
    }
    mgr
}

// ============================================================================
// WI-18: omarchy.network tests
// ============================================================================

#[test]
fn network_bar_icon_states_passphrase_ip_copy_band_and_dns() {
    let host = MockHost::new();
    let mut mgr = load_all_extensions(host.clone());
    let mon = MonitorCtx::default();

    // 1. Initial Wi-Fi 88% -> top tier glyph 󰤨
    let bar = mgr
        .render_bar("omarchy.network", &mon)
        .expect("network bar renders");
    match bar {
        ViewNode::BarIconButton {
            glyph,
            slot,
            color,
            props,
            ..
        } => {
            assert_eq!(glyph.as_deref(), Some("󰤨"));
            assert_eq!(slot, BarSlotKind::Icon);
            assert_eq!(color, None);
            assert_eq!(props.events.tooltip.as_deref(), Some("HomeFiber · 88%"));
        }
        other => panic!("expected BarIconButton, got {other:?}"),
    }

    // 2. Ethernet preferred over Wi-Fi + Captive Portal urgent styling & tooltip
    mgr.on_event(
        "network.changed",
        json!({
            "connectivity": "portal",
            "active_kind": "wifi",
            "devices": [
                { "iface": "eth0", "kind": "ethernet", "connected": true, "speed_mbps": 1000, "ipv4_address": "10.0.0.5", "gateway": "10.0.0.1" },
                { "iface": "wlan0", "kind": "wifi", "connected": true, "ipv4_address": "192.168.1.42" }
            ]
        }),
    );
    let portal_bar = mgr
        .render_bar("omarchy.network", &mon)
        .expect("ethernet portal bar");
    match portal_bar {
        ViewNode::BarIconButton {
            glyph,
            color,
            props,
            ..
        } => {
            assert_eq!(glyph.as_deref(), Some("󰈂"));
            assert_eq!(color.as_deref(), Some("urgent"));
            assert_eq!(props.events.tooltip.as_deref(), Some("Sign in to network"));
        }
        other => panic!("expected BarIconButton, got {other:?}"),
    }

    // Panel shows Captive Portal banner in portal state
    let panel_ctx = PanelCtx::default();
    let portal_panel = mgr
        .render_panel("omarchy.network", &panel_ctx)
        .expect("network portal panel");
    assert!(
        find_by_key(&portal_panel, "captive_portal_banner").is_some(),
        "captive portal banner must render when connectivity == portal"
    );

    // 3. Disconnected icon state (󰤮)
    mgr.on_event(
        "network.changed",
        json!({
            "connectivity": "none",
            "active_kind": "disconnected",
            "devices": []
        }),
    );
    let disc_bar = mgr.render_bar("omarchy.network", &mon).expect("disc bar");
    match disc_bar {
        ViewNode::BarIconButton { glyph, .. } => assert_eq!(glyph.as_deref(), Some("󰤮")),
        other => panic!("expected BarIconButton, got {other:?}"),
    }

    // Restore connected Wi-Fi snapshot with limited connectivity -> restricted glyph 󰤩
    mgr.on_event(
        "network.changed",
        json!({
            "connectivity": "limited",
            "active_kind": "wifi",
            "active_iface": "wlan0",
            "active_ssid": "HomeFiber",
            "signal_strength": 65,
            "ipv4_address": "192.168.1.42",
            "gateway": "192.168.1.1",
            "devices": []
        }),
    );
    let lim_bar = mgr
        .render_bar("omarchy.network", &mon)
        .expect("limited wifi bar");
    match lim_bar {
        ViewNode::BarIconButton {
            glyph,
            color,
            props,
            ..
        } => {
            assert_eq!(glyph.as_deref(), Some("󰤩"));
            assert_eq!(color.as_deref(), Some("urgent"));
            assert_eq!(props.events.tooltip.as_deref(), Some("Limited access"));
        }
        other => panic!("expected BarIconButton, got {other:?}"),
    }

    // 4. Toggle panel triggers UI toggle + Wi-Fi scan
    mgr.on_action(
        "omarchy.network",
        "toggle_panel",
        json!({ "monitor": "DP-1" }),
    )
    .expect("toggle network panel");
    host.with_state(|s| {
        assert!(s.ui_commands.iter().any(|(id, cmd)| {
            id == "omarchy.network" && matches!(cmd, UiCommand::TogglePanel { .. })
        }));
        assert!(
            s.service_calls
                .iter()
                .any(|(_, dom, m, _)| *dom == ServiceDomain::Network && m == "scan")
        );
    });

    // 5. Click-to-copy IP & Gateway
    mgr.on_action(
        "omarchy.network",
        "copy_text",
        json!({ "field": "ip", "text": "192.168.1.42" }),
    )
    .expect("copy IP");
    host.with_state(|s| {
        assert!(s.ui_commands.iter().any(|(id, cmd)| {
            id == "omarchy.network"
                && matches!(cmd, UiCommand::ClipboardCopy { text } if text == "192.168.1.42")
        }));
    });

    // 6. Wi-Fi band & DNS selection
    mgr.on_action("omarchy.network", "set_band", json!({ "band": "5ghz" }))
        .expect("set band");
    mgr.on_action(
        "omarchy.network",
        "set_dns",
        json!({ "mode": "cloudflare" }),
    )
    .expect("set dns");
    host.with_state(|s| {
        assert!(s.service_calls.iter().any(|(_, dom, m, p)| {
            *dom == ServiceDomain::Network && m == "set_band" && p["band"] == "5ghz"
        }));
        assert!(s.service_calls.iter().any(|(_, dom, m, p)| {
            *dom == ServiceDomain::Network && m == "set_dns" && p["mode"] == "cloudflare"
        }));
    });

    // 7. Inline WPA passphrase prompt with secret toggle eye (󰈈 / 󰈉) + submit
    mgr.on_action(
        "omarchy.network",
        "select_ap",
        json!({
            "ssid": "CafeGuest",
            "bssid": "AA:BB:CC:DD:EE:02",
            "secured": true,
            "known": false,
            "eap": false
        }),
    )
    .expect("open passphrase prompt");
    let prompt_panel = mgr
        .render_panel("omarchy.network", &panel_ctx)
        .expect("panel with prompt");
    match find_by_key(&prompt_panel, "wifi_passphrase").expect("passphrase field") {
        ViewNode::TextField { secret, .. } => assert!(*secret, "passphrase must default to secret"),
        other => panic!("expected TextField, got {other:?}"),
    }
    match find_by_key(&prompt_panel, "toggle_password_eye").expect("eye button") {
        ViewNode::Button { icon, .. } => assert_eq!(icon.as_deref(), Some("󰈈")),
        other => panic!("expected Button, got {other:?}"),
    }

    mgr.on_action("omarchy.network", "toggle_password_visibility", json!(null))
        .expect("reveal password");
    let revealed_panel = mgr
        .render_panel("omarchy.network", &panel_ctx)
        .expect("panel revealed");
    match find_by_key(&revealed_panel, "wifi_passphrase").expect("passphrase field") {
        ViewNode::TextField { secret, .. } => assert!(!*secret, "eye toggle reveals passphrase"),
        other => panic!("expected TextField, got {other:?}"),
    }
    match find_by_key(&revealed_panel, "toggle_password_eye").expect("eye button") {
        ViewNode::Button { icon, .. } => assert_eq!(icon.as_deref(), Some("󰈉")),
        other => panic!("expected Button, got {other:?}"),
    }

    mgr.on_action("omarchy.network", "password_change", json!("s3cr3t-pass"))
        .expect("type password");
    mgr.on_action("omarchy.network", "password_submit", json!(null))
        .expect("submit password");
    host.with_state(|s| {
        assert!(s.service_calls.iter().any(|(_, dom, m, p)| {
            *dom == ServiceDomain::Network
                && m == "connect"
                && p["ssid"] == "CafeGuest"
                && p["password"] == "s3cr3t-pass"
        }));
    });

    // 8. All 5 Wi-Fi signal tiers + forget Wi-Fi + keyboard nav + IPC status check
    for (strength, expected_glyph) in [(10, "󰤯"), (30, "󰤟"), (55, "󰤢"), (75, "󰤥"), (95, "󰤨")]
    {
        mgr.on_event(
            "network.changed",
            json!({
                "connectivity": "full",
                "active_kind": "wifi",
                "active_ssid": "HomeFiber",
                "signal_strength": strength,
                "devices": []
            }),
        );
        match mgr
            .render_bar("omarchy.network", &mon)
            .expect("wifi tier bar")
        {
            ViewNode::BarIconButton { glyph, .. } => {
                assert_eq!(glyph.as_deref(), Some(expected_glyph));
            }
            other => panic!("expected BarIconButton, got {other:?}"),
        }
    }

    mgr.on_action(
        "omarchy.network",
        "forget_wifi",
        json!({ "ssid": "HomeFiber" }),
    )
    .expect("forget wifi");
    mgr.on_action("omarchy.network", "open_captive_portal", json!(null))
        .expect("open captive portal");
    mgr.on_action("omarchy.network", "panel_key", json!({ "key": "w" }))
        .expect("keyboard radio toggle");
    host.with_state(|s| {
        assert!(s.service_calls.iter().any(|(_, dom, m, p)| {
            *dom == ServiceDomain::Network && m == "forget" && p == "HomeFiber"
        }));
        assert!(s.service_calls.iter().any(|(_, dom, m, _)| {
            *dom == ServiceDomain::Network && m == "open_captive_portal"
        }));
        assert!(
            s.service_calls
                .iter()
                .any(|(_, dom, m, _)| { *dom == ServiceDomain::Network && m == "set_radio" })
        );
    });

    let ipc_res = mgr
        .on_ipc("omarchy.network", "status", vec![])
        .expect("network ipc status");
    assert_eq!(ipc_res["band"], "5ghz");
    assert_eq!(ipc_res["dns"], "cloudflare");
}

// ============================================================================
// WI-19: omarchy.monitor tests
// ============================================================================

#[test]
fn monitor_wheel_brightness_exact_scale_filter_layout_canvas_and_rotation() {
    let host = MockHost::new();
    let mut mgr = load_all_extensions(host.clone());
    let mon_ctx = MonitorCtx::default();
    let panel_ctx = PanelCtx::default();

    // 1. Single monitor renders 󰍹
    let single_bar = mgr
        .render_bar("omarchy.monitor", &mon_ctx)
        .expect("single monitor bar");
    match single_bar {
        ViewNode::BarIconButton { glyph, slot, .. } => {
            assert_eq!(glyph.as_deref(), Some("󰍹"));
            assert_eq!(slot, BarSlotKind::Icon);
        }
        other => panic!("expected BarIconButton, got {other:?}"),
    }

    // 2. Wheel adjusts focused brightness ±5% without immediate re-read of omarchy-monitor-state
    let runs_before = host.with_state(|s| s.process_runs.len());
    mgr.on_action("omarchy.monitor", "wheel_brightness", json!({ "delta": 1 }))
        .expect("wheel brightness up");
    host.with_state(|s| {
        let new_runs = &s.process_runs[runs_before..];
        assert!(
            new_runs.iter().any(|r| r.program == "omarchy-brightness-display"
                && r.args
                    == vec![
                        "--no-osd".to_owned(),
                        "--monitor".to_owned(),
                        "eDP-1".to_owned(),
                        "75%".to_owned()
                    ]),
            "wheel up must invoke omarchy-brightness-display with --no-osd --monitor eDP-1 75%, got: {new_runs:?}"
        );
        assert!(
            !new_runs
                .iter()
                .any(|r| r.program == "omarchy-monitor-state"),
            "must NOT immediately re-read omarchy-monitor-state after brightness write"
        );
    });

    // 3. Exact fractional scale divisor filtering on 2560x1440:
    //    Valid: 1, 1.25, 1.6, 2, 4. Filtered out: 3 (2560 % 3 != 0).
    let panel = mgr
        .render_panel("omarchy.monitor", &panel_ctx)
        .expect("monitor panel");
    assert!(find_by_key(&panel, "scale:1").is_some());
    assert!(find_by_key(&panel, "scale:1.25").is_some());
    assert!(find_by_key(&panel, "scale:1.6").is_some());
    assert!(find_by_key(&panel, "scale:2").is_some());
    assert!(
        find_by_key(&panel, "scale:3").is_none(),
        "3x scale must be filtered out for 2560x1440 (2560 % 3 != 0)"
    );
    assert!(find_by_key(&panel, "scale:4").is_some());

    // 4. 7-stop text size slider ([9,10,11,12,14,16,20]px) -> stop 6 = 16px
    mgr.on_action("omarchy.monitor", "text_size_commit", json!({ "value": 6 }))
        .expect("text size stop 6");
    host.with_state(|s| {
        assert!(s.process_runs.iter().any(|r| {
            r.program == "omarchy-display-text-size" && r.args == vec!["16".to_owned()]
        }));
    });

    // 5. Switch to multi-monitor -> bar glyph becomes 󰍺 & layout_map canvas draws both displays
    host.with_state(|s| {
        s.hyprland_monitors = json!([
            { "id": 0, "name": "eDP-1", "width": 2560, "height": 1440, "scale": 1.6, "active_workspace_id": 1, "focused": true },
            { "id": 1, "name": "DP-2", "width": 3840, "height": 2160, "scale": 2.0, "active_workspace_id": 2, "focused": false }
        ]);
        s.monitor_state_stdout = json!({
            "text_size": 16,
            "mirror": false,
            "monitors": [
                { "id": 0, "name": "eDP-1", "description": "Built-in", "internal": true, "focused": true, "width": 2560, "height": 1440, "refresh": 120, "scale": 1.6, "x": 0, "y": 0, "transform": 0, "brightness": 75 },
                { "id": 1, "name": "DP-2", "description": "Studio Display", "internal": false, "focused": false, "width": 3840, "height": 2160, "refresh": 60, "scale": 2.0, "x": 1600, "y": 0, "transform": 0, "brightness": 85 }
            ]
        })
        .to_string();
    });
    mgr.on_event("hyprland.monitoradded", json!({ "name": "DP-2" }));

    let multi_bar = mgr
        .render_bar("omarchy.monitor", &mon_ctx)
        .expect("multi monitor bar");
    match multi_bar {
        ViewNode::BarIconButton { glyph, .. } => assert_eq!(glyph.as_deref(), Some("󰍺")),
        other => panic!("expected BarIconButton, got {other:?}"),
    }

    let multi_panel = mgr
        .render_panel("omarchy.monitor", &panel_ctx)
        .expect("multi monitor panel");
    match find_by_key(&multi_panel, "monitor_layout_canvas").expect("layout map canvas") {
        ViewNode::Canvas {
            width, height, ops, ..
        } => {
            assert!(*width > 0.0 && *height > 0.0);
            let rect_count = ops
                .iter()
                .filter(|op| matches!(op, CanvasOp::Rect { .. }))
                .count();
            assert!(
                rect_count >= 3,
                "canvas should draw background rect + 2 monitor rects, got {rect_count}"
            );
        }
        other => panic!("expected Canvas, got {other:?}"),
    }

    // 6. Ctrl+l snaps monitor layout and runs omarchy-hyprland-monitor-layout
    mgr.on_action(
        "omarchy.monitor",
        "panel_key",
        json!({ "key": "l", "ctrl": true }),
    )
    .expect("ctrl+l snap");
    host.with_state(|s| {
        assert!(
            s.process_runs
                .iter()
                .any(|r| r.program == "omarchy-hyprland-monitor-layout")
        );
    });

    // 7. Press 'r' to open quarter-turn rotation menu & select 90° (transform=1)
    mgr.on_action("omarchy.monitor", "panel_key", json!({ "key": "r" }))
        .expect("open rotation menu");
    let rot_panel = mgr
        .render_panel("omarchy.monitor", &panel_ctx)
        .expect("panel with rotation menu");
    assert!(find_by_key(&rot_panel, "rotation_menu").is_some());
    assert!(find_by_key(&rot_panel, "rotate:0").is_some());
    assert!(find_by_key(&rot_panel, "rotate:1").is_some());
    assert!(find_by_key(&rot_panel, "rotate:2").is_some());
    assert!(find_by_key(&rot_panel, "rotate:3").is_some());

    mgr.on_action(
        "omarchy.monitor",
        "set_rotation",
        json!({ "monitor": "eDP-1", "transform": 1 }),
    )
    .expect("apply 90° rotation");
    mgr.on_action(
        "omarchy.monitor",
        "layout_drag",
        json!({ "dx": 40, "dy": 0, "phase": "end" }),
    )
    .expect("drag layout commit");
    mgr.on_action(
        "omarchy.monitor",
        "set_mirror_mode",
        json!({ "value": "mirror" }),
    )
    .expect("mirror toggle");
    host.with_state(|s| {
        assert!(s.process_runs.iter().any(|r| {
            r.program == "omarchy-hyprland-monitor-rotate"
                && r.args == vec!["--monitor".to_owned(), "eDP-1".to_owned(), "90".to_owned()]
        }));
        assert!(s.process_runs.iter().any(|r| {
            r.program == "omarchy-hyprland-monitor-internal-mirror"
                && r.args == vec!["on".to_owned()]
        }));
    });

    // 8. IPC status check
    let ipc_status = mgr
        .on_ipc("omarchy.monitor", "status", vec![])
        .expect("monitor ipc status");
    assert_eq!(ipc_status["count"], 2);
    assert_eq!(ipc_status["text_size_px"], 16);
    assert_eq!(ipc_status["mirror"], true);
}

// ============================================================================
// WI-20A: omarchy.power tests
// ============================================================================

#[test]
fn power_desktop_autohide_vs_laptop_usage_chart_profile_and_percentage_toggle() {
    let host = MockHost::new();
    let mut mgr = load_all_extensions(host.clone());
    let mon_ctx = MonitorCtx::default();
    let panel_ctx = PanelCtx::default();

    // 0. Manifest schema check for showPercentage
    let power_manifest = mgr
        .extension_manifest("omarchy.power")
        .expect("power manifest");
    assert_eq!(
        power_manifest.defaults.get("showPercentage"),
        Some(&json!(false))
    );
    assert!(
        power_manifest
            .settings_schema
            .iter()
            .any(|f| { f.key == "showPercentage" && matches!(f.kind, SettingFieldKind::Bool) })
    );

    // 1. Desktop without battery (!is_present) -> auto-hidden (returns None)
    assert!(
        mgr.render_bar("omarchy.power", &mon_ctx).is_none(),
        "omarchy.power must return None on desktop without battery"
    );

    // 2. Laptop battery present + usage.json with 24h samples & low S0ix sleep warning
    let usage_json = json!({
        "samples": [
            { "timestamp_secs": 1700000000, "percentage": 95.0, "charging": false },
            { "timestamp_secs": 1700003600, "percentage": 88.0, "charging": false },
            { "timestamp_secs": 1700007200, "percentage": 82.0, "charging": false },
            { "timestamp_secs": 1700010800, "percentage": 85.0, "charging": true }
        ],
        "last_sleep": {
            "drain_pct": 6.0,
            "duration_secs": 28800,
            "s0ix_residency_pct": 62.0
        }
    })
    .to_string();
    host.with_state(|s| {
        s.files.insert(
            "/home/tester/.local/state/omarchy/battery/usage.json".to_owned(),
            usage_json.into_bytes(),
        );
        s.upower_state = json!({
            "available": true,
            "on_battery": false,
            "battery": {
                "is_present": true,
                "percentage": 85.0,
                "state": "charging",
                "time_to_empty": 0,
                "time_to_full": 2700,
                "energy": 48.0,
                "energy_rate": 24.5,
                "energy_full": 56.5,
                "energy_full_design": 60.0,
                "capacity": 94.0
            },
            "power_profiles": {
                "available": true,
                "active_profile": "balanced",
                "profiles": ["power-saver", "balanced", "performance"]
            },
            "charge_limit_enabled": true,
            "charge_limit_percent": 80,
            "usage_24h": []
        });
    });

    mgr.on_event("upower.changed", json!(null));

    // Bar renders charging glyph with NO percentage label by default (showPercentage = false)
    let bar_default = mgr
        .render_bar("omarchy.power", &mon_ctx)
        .expect("laptop power bar renders");
    match bar_default {
        ViewNode::BarIconButton { glyph, label, .. } => {
            assert!(glyph.is_some());
            assert_eq!(label, None, "showPercentage defaults to false");
        }
        other => panic!("expected BarIconButton, got {other:?}"),
    }

    // 3. Right-click toggles & persists showPercentage -> inline "85%"
    mgr.on_action("omarchy.power", "toggle_show_percentage", json!(null))
        .expect("toggle showPercentage");
    host.with_state(|s| {
        assert_eq!(s.configs["omarchy.power"]["showPercentage"], true);
    });
    let bar_pct = mgr
        .render_bar("omarchy.power", &mon_ctx)
        .expect("power bar with percentage");
    match bar_pct {
        ViewNode::BarIconButton { label, .. } => assert_eq!(label.as_deref(), Some("85%")),
        other => panic!("expected BarIconButton, got {other:?}"),
    }

    // 4. Panel renders pulsing Progress with tick, S0ix <80% warning, and 24h ui.canvas chart
    let panel = mgr
        .render_panel("omarchy.power", &panel_ctx)
        .expect("power panel renders");
    match find_by_key(&panel, "battery_progress").expect("progress bar") {
        ViewNode::Progress {
            fraction,
            tick,
            pulsing,
            ..
        } => {
            assert!((*fraction - 0.85).abs() < 0.01);
            assert!(
                tick.is_some_and(|t| (t - 0.80).abs() < 0.01),
                "charge limit tick must be at 0.80"
            );
            assert!(*pulsing, "charging progress bar must pulse");
        }
        other => panic!("expected Progress, got {other:?}"),
    }

    match find_by_key(&panel, "battery_usage_chart").expect("24h chart canvas") {
        ViewNode::Canvas { ops, .. } => {
            let rects = ops
                .iter()
                .filter(|op| matches!(op, CanvasOp::Rect { .. }))
                .count();
            assert!(
                rects >= 5,
                "expected background + 4 hourly bars from usage.json, got {rects}"
            );
        }
        other => panic!("expected Canvas, got {other:?}"),
    }

    let texts = collect_all_texts(&panel);
    assert!(
        texts.iter().any(|t| t.contains("Low S0ix residency")),
        "expected yellow S0ix <80% warning text in stats grid, got: {texts:?}"
    );

    // 5. Switch power profile, toggle charge limit & top-up once, check IPC
    mgr.on_action(
        "omarchy.power",
        "set_power_profile",
        json!({ "value": "performance" }),
    )
    .expect("switch profile");
    mgr.on_action("omarchy.power", "top_up_once", json!(null))
        .expect("top up once");
    mgr.on_action(
        "omarchy.power",
        "toggle_charge_limit",
        json!({ "checked": false }),
    )
    .expect("disable charge limit");
    host.with_state(|s| {
        assert_eq!(s.power_profile_active, "performance");
        assert!(s.service_calls.iter().any(|(_, dom, m, p)| {
            *dom == ServiceDomain::PowerProfiles && m == "set" && p == "performance"
        }));
        assert!(
            s.service_calls
                .iter()
                .any(|(_, dom, m, _)| *dom == ServiceDomain::UPower && m == "top_up_once")
        );
        assert!(
            s.service_calls
                .iter()
                .any(|(_, dom, m, _)| *dom == ServiceDomain::UPower && m == "set_charge_limit")
        );
    });

    let ipc_power = mgr
        .on_ipc("omarchy.power", "status", vec![])
        .expect("power ipc status");
    assert_eq!(ipc_power["active_profile"], "performance");
    assert_eq!(ipc_power["showPercentage"], true);
}

// ============================================================================
// WI-20B: omarchy.mv7plus tests
// ============================================================================

#[test]
fn mv7plus_autohide_zero_polling_then_connected_dsp_controls_and_mute() {
    let host = MockHost::new();
    let mut mgr = load_all_extensions(host.clone());
    let mon_ctx = MonitorCtx::default();
    let panel_ctx = PanelCtx::default();

    // 1. Disconnected -> auto-hidden (None) AND zero omarchy-audio-mv7plus invocations!
    assert!(
        mgr.render_bar("omarchy.mv7plus", &mon_ctx).is_none(),
        "omarchy.mv7plus must return None when absent"
    );
    host.with_state(|s| {
        assert!(
            !s.process_runs
                .iter()
                .any(|r| r.program == "omarchy-audio-mv7plus"),
            "must perform zero CLI polling when MV7+ is disconnected"
        );
    });

    // 2. Hotplug Shure MV7+ via PipeWire -> appears with live glyph  & Manual · 21.5 dB tooltip
    let mv7_nodes = json!([
        {
            "id": 42,
            "name": "alsa_input.usb-Shure_Inc_Shure_MV7_-00.mono-fallback",
            "description": "Shure MV7+ Podcast Microphone",
            "media_class": "Audio/Source",
            "state": "idle",
            "is_mv7plus": true
        }
    ]);
    host.with_state(|s| {
        s.pipewire_nodes = mv7_nodes.clone();
    });
    mgr.on_event("pipewire.changed", mv7_nodes);

    let live_bar = mgr
        .render_bar("omarchy.mv7plus", &mon_ctx)
        .expect("mv7plus connected bar");
    match live_bar {
        ViewNode::BarIconButton {
            glyph,
            color,
            props,
            ..
        } => {
            assert_eq!(glyph.as_deref(), Some(""));
            assert_eq!(color, None);
            assert_eq!(props.events.tooltip.as_deref(), Some("Manual · 21.5 dB"));
        }
        other => panic!("expected BarIconButton, got {other:?}"),
    }

    // 3. Panel renders full DSP controls (mode, gain, tone, HPF, denoiser, popper, limiter, compressor, reverb, monitor mix, presets)
    let panel = mgr
        .render_panel("omarchy.mv7plus", &panel_ctx)
        .expect("mv7plus panel");
    for key in [
        "mv7_mode_segmented",
        "mv7_gain_slider",
        "mv7_tone_slider",
        "mv7_hpf_dropdown",
        "mv7_denoiser_toggle",
        "mv7_popper_toggle",
        "mv7_limiter_toggle",
        "mv7_compressor_segmented",
        "mv7_reverb_toggle",
        "mv7_reverb_type_segmented",
        "mv7_reverb_intensity_slider",
        "mv7_reverb_monitor_toggle",
        "mv7_monitor_mic_slider",
        "mv7_monitor_playback_slider",
        "mv7_preset_neutral",
        "mv7_preset_factory",
    ] {
        assert!(
            find_by_key(&panel, key).is_some(),
            "missing MV7+ DSP control '{key}'"
        );
    }

    // 4. Right/Middle click optimistically toggles hardware mute ( + urgent + "Muted" tooltip)
    mgr.on_action("omarchy.mv7plus", "toggle_mute", json!(null))
        .expect("toggle mute");
    let muted_bar = mgr
        .render_bar("omarchy.mv7plus", &mon_ctx)
        .expect("mv7plus muted bar");
    match muted_bar {
        ViewNode::BarIconButton {
            glyph,
            color,
            props,
            ..
        } => {
            assert_eq!(glyph.as_deref(), Some(""));
            assert_eq!(color.as_deref(), Some("urgent"));
            assert_eq!(props.events.tooltip.as_deref(), Some("Muted"));
        }
        other => panic!("expected BarIconButton, got {other:?}"),
    }
    host.with_state(|s| {
        assert!(s.process_runs.iter().any(|r| {
            r.program == "omarchy-audio-mv7plus"
                && r.args == vec!["--json".to_owned(), "mute".to_owned(), "on".to_owned()]
        }));
    });

    // 5. Permission denied error surfaces udev hint banner in panel
    host.with_state(|s| {
        s.mv7_permission_denied = true;
    });
    mgr.on_action("omarchy.mv7plus", "refresh", json!(null))
        .expect("refresh with permission error");
    let err_panel = mgr
        .render_panel("omarchy.mv7plus", &panel_ctx)
        .expect("mv7plus permission hint panel");
    assert!(
        find_by_key(&err_panel, "mv7_permission_hint").is_some(),
        "udev permission hint banner must appear on hidraw permission error"
    );

    // 6. Auto mode tooltip, Factory preset, IPC status, and disconnect auto-hide
    host.with_state(|s| {
        s.mv7_permission_denied = false;
    });
    mgr.on_action("omarchy.mv7plus", "toggle_mute", json!(null))
        .expect("unmute");
    mgr.on_action("omarchy.mv7plus", "set_mode", json!({ "value": "auto" }))
        .expect("switch to auto mode");
    match mgr
        .render_bar("omarchy.mv7plus", &mon_ctx)
        .expect("auto bar")
    {
        ViewNode::BarIconButton { glyph, props, .. } => {
            assert_eq!(glyph.as_deref(), Some(""));
            assert_eq!(props.events.tooltip.as_deref(), Some("Auto Level"));
        }
        other => panic!("expected BarIconButton, got {other:?}"),
    }

    mgr.on_action(
        "omarchy.mv7plus",
        "apply_preset",
        json!({ "preset": "neutral" }),
    )
    .expect("apply neutral preset");
    let ipc_status = mgr
        .on_ipc("omarchy.mv7plus", "status", vec![])
        .expect("mv7plus ipc status");
    assert_eq!(ipc_status["connected"], true);
    assert_eq!(ipc_status["dsp"]["mode"], "manual");
    assert_eq!(ipc_status["dsp"]["hpf"], "off");

    // Unplug MV7+ -> hides cleanly again
    host.with_state(|s| {
        s.pipewire_nodes = json!([]);
    });
    mgr.on_event("pipewire.changed", json!([]));
    assert!(
        mgr.render_bar("omarchy.mv7plus", &mon_ctx).is_none(),
        "MV7+ must auto-hide again after USB disconnect"
    );
}

// ============================================================================
// Live-Integration Regression Tests (Review Fixes 1..7)
// ============================================================================

#[test]
fn panel_surface_key_action_works_across_all_four_extensions() {
    let host = MockHost::new();
    host.with_state(|s| {
        s.upower_state["battery"]["is_present"] = json!(true);
        s.upower_state["battery"]["percentage"] = json!(75.0);
        s.upower_state["battery"]["state"] = json!("discharging");
        s.pipewire_nodes = json!([
            {
                "id": 42,
                "name": "alsa_input.usb-Shure_Inc_Shure_MV7_-00.mono-fallback",
                "description": "Shure MV7+",
                "media_class": "Audio/Source",
                "state": "idle",
                "is_mv7plus": true
            }
        ]);
    });
    let mut mgr = load_all_extensions(host.clone());

    // 1. omarchy.network handles action_id == "key" (Escape closes panel, 'r' scans)
    mgr.on_action("omarchy.network", "key", json!({ "key": "r" }))
        .expect("network key r");
    mgr.on_action("omarchy.network", "key", json!({ "key": "Escape" }))
        .expect("network key Escape");
    host.with_state(|s| {
        assert!(
            s.service_calls
                .iter()
                .any(|(_, dom, m, _)| *dom == ServiceDomain::Network && m == "scan")
        );
        assert!(s.ui_commands.iter().any(|(id, cmd)| {
            id == "omarchy.network" && matches!(cmd, UiCommand::ClosePanel { .. })
        }));
    });

    // 2. omarchy.monitor handles action_id == "key" ('r' toggles rotation menu, Escape closes it)
    let panel_ctx = PanelCtx::default();
    mgr.on_action("omarchy.monitor", "key", json!({ "key": "r" }))
        .expect("monitor key r");
    let p_open = mgr
        .render_panel("omarchy.monitor", &panel_ctx)
        .expect("monitor panel");
    assert!(find_by_key(&p_open, "rotation_menu").is_some());
    mgr.on_action("omarchy.monitor", "key", json!({ "key": "Escape" }))
        .expect("monitor key Escape closes rotation menu");
    let p_closed = mgr
        .render_panel("omarchy.monitor", &panel_ctx)
        .expect("monitor panel");
    assert!(find_by_key(&p_closed, "rotation_menu").is_none());

    // 3. omarchy.power handles action_id == "key" ('3' switches to performance, Escape closes panel)
    mgr.on_action("omarchy.power", "key", json!({ "key": "3" }))
        .expect("power key 3");
    mgr.on_action("omarchy.power", "key", json!({ "key": "Escape" }))
        .expect("power key Escape");
    host.with_state(|s| {
        assert_eq!(s.power_profile_active, "performance");
        assert!(s.ui_commands.iter().any(|(id, cmd)| {
            id == "omarchy.power" && matches!(cmd, UiCommand::ClosePanel { .. })
        }));
    });

    // 4. omarchy.mv7plus handles action_id == "key" ('m' toggles mute, Escape closes panel)
    mgr.on_action("omarchy.mv7plus", "key", json!({ "key": "m" }))
        .expect("mv7 key m");
    mgr.on_action("omarchy.mv7plus", "key", json!({ "key": "Escape" }))
        .expect("mv7 key Escape");
    let st = mgr
        .on_ipc("omarchy.mv7plus", "status", vec![])
        .expect("mv7 status");
    assert_eq!(st["dsp"]["muted"], true);
    host.with_state(|s| {
        assert!(s.ui_commands.iter().any(|(id, cmd)| {
            id == "omarchy.mv7plus" && matches!(cmd, UiCommand::ClosePanel { .. })
        }));
    });
}

#[test]
fn monitor_multistep_drag_cancel_rightclick_hit_test_and_no_hyprland_spam() {
    let host = MockHost::new();
    host.with_state(|s| {
        s.hyprland_monitors = json!([
            { "id": 0, "name": "eDP-1", "width": 1920, "height": 1080, "scale": 1.0, "active_workspace_id": 1, "focused": true },
            { "id": 1, "name": "DP-2", "width": 1920, "height": 1080, "scale": 1.0, "active_workspace_id": 2, "focused": false }
        ]);
        s.monitor_state_stdout = json!({
            "text_size": 12,
            "mirror": false,
            "monitors": [
                { "id": 0, "name": "eDP-1", "description": "Built-in", "internal": true, "focused": true, "width": 1920, "height": 1080, "refresh": 60, "scale": 1.0, "x": 0, "y": 0, "transform": 0, "brightness": 80 },
                { "id": 1, "name": "DP-2", "description": "External", "internal": false, "focused": false, "width": 1920, "height": 1080, "refresh": 60, "scale": 1.0, "x": 1920, "y": 0, "transform": 0, "brightness": 80 }
            ]
        })
        .to_string();
    });
    let mut mgr = load_all_extensions(host.clone());

    // Verify hyprland.changed and hyprland.focusedmon do NOT shell out to omarchy-monitor-state
    let state_calls_before = host.with_state(|s| {
        s.process_runs
            .iter()
            .filter(|r| r.program == "omarchy-monitor-state")
            .count()
    });
    mgr.on_event("hyprland.changed", json!({}));
    host.with_state(|s| {
        s.hyprland_monitors[0]["focused"] = json!(false);
        s.hyprland_monitors[1]["focused"] = json!(true);
    });
    mgr.on_event("hyprland.focusedmon", json!({ "monitor": "DP-2" }));
    let state_calls_after = host.with_state(|s| {
        s.process_runs
            .iter()
            .filter(|r| r.program == "omarchy-monitor-state")
            .count()
    });
    assert_eq!(
        state_calls_before, state_calls_after,
        "hyprland.changed and hyprland.focusedmon must NOT run omarchy-monitor-state"
    );
    let focused_status = mgr
        .on_ipc("omarchy.monitor", "status", vec![])
        .expect("monitor status");
    assert_eq!(focused_status["monitors"][0]["focused"], false);
    assert_eq!(focused_status["monitors"][1]["focused"], true);

    // Canvas is 352x148, two 1920x1080 monitors side-by-side -> DP-2 is in the right half (~x=250, y=74)
    // Right-click on DP-2 in toggle_rotate_menu must hit-test and select monitor index 2
    mgr.on_action(
        "omarchy.monitor",
        "toggle_rotate_menu",
        json!({ "x": 250, "y": 74 }),
    )
    .expect("right click DP-2");
    let st_rot = mgr
        .on_ipc("omarchy.monitor", "status", vec![])
        .expect("status after right click");
    assert_eq!(
        st_rot["selected_index"], 2,
        "right-click on DP-2 must hit-test and select monitor 2"
    );

    // Multi-step cumulative drag on eDP-1 (left half ~x=90, y=74) followed by cancelled = true -> restores (0, 0)
    mgr.on_action(
        "omarchy.monitor",
        "layout_drag",
        json!({ "phase": "down", "start_x": 90, "start_y": 74, "x": 90, "y": 74, "dx": 0, "dy": 0, "cancelled": false }),
    )
    .expect("drag down");
    mgr.on_action(
        "omarchy.monitor",
        "layout_drag",
        json!({ "phase": "move", "dx": 20, "dy": 30, "cancelled": false }),
    )
    .expect("drag move 1");
    mgr.on_action(
        "omarchy.monitor",
        "layout_drag",
        json!({ "phase": "move", "dx": 40, "dy": 60, "cancelled": false }),
    )
    .expect("drag move 2");
    mgr.on_action(
        "omarchy.monitor",
        "layout_drag",
        json!({ "phase": "up", "dx": 40, "dy": 60, "cancelled": true }),
    )
    .expect("drag cancel");
    let st_cancelled = mgr
        .on_ipc("omarchy.monitor", "status", vec![])
        .expect("status after cancel");
    assert_eq!(st_cancelled["selected_index"], 1);
    assert_eq!(st_cancelled["monitors"][0]["x"], 0);
    assert_eq!(st_cancelled["monitors"][0]["y"], 0);
    host.with_state(|s| {
        assert!(
            !s.process_runs
                .iter()
                .any(|r| r.program == "omarchy-hyprland-monitor-layout"),
            "cancelled drag must not run omarchy-hyprland-monitor-layout"
        );
    });

    // Multi-step cumulative drag: down -> move(dx=10) -> move(dx=20) -> up(dx=20, dy=40)
    // Cumulative dx=20 must NOT double-add dx=10 + dx=20 + dx=20!
    mgr.on_action(
        "omarchy.monitor",
        "layout_drag",
        json!({ "phase": "down", "start_x": 250, "start_y": 74, "dx": 0, "dy": 0, "cancelled": false }),
    )
    .expect("drag down DP-2");
    mgr.on_action(
        "omarchy.monitor",
        "layout_drag",
        json!({ "phase": "move", "dx": 0, "dy": 30, "cancelled": false }),
    )
    .expect("drag move DP-2 step 1");
    let mid_y = mgr
        .on_ipc("omarchy.monitor", "status", vec![])
        .expect("mid status")["monitors"][1]["y"]
        .as_i64()
        .expect("mid y");
    mgr.on_action(
        "omarchy.monitor",
        "layout_drag",
        json!({ "phase": "move", "dx": 0, "dy": 30, "cancelled": false }),
    )
    .expect("drag move DP-2 repeat same cumulative dy");
    let mid_y_repeat = mgr
        .on_ipc("omarchy.monitor", "status", vec![])
        .expect("mid repeat status")["monitors"][1]["y"]
        .as_i64()
        .expect("mid y repeat");
    assert_eq!(
        mid_y, mid_y_repeat,
        "repeated move with identical cumulative dy must produce identical coordinate (no compounding)"
    );
    mgr.on_action(
        "omarchy.monitor",
        "layout_drag",
        json!({ "phase": "up", "dx": 0, "dy": 40, "cancelled": false }),
    )
    .expect("drag up DP-2");
    host.with_state(|s| {
        assert!(
            s.process_runs
                .iter()
                .any(|r| r.program == "omarchy-hyprland-monitor-layout"),
            "phase == 'up' must finalize and run omarchy-hyprland-monitor-layout"
        );
    });
}

#[test]
fn slider_debounce_and_commit_deduplication_for_monitor_and_mv7plus() {
    let host = MockHost::new();
    host.with_state(|s| {
        s.pipewire_nodes = json!([
            {
                "id": 42,
                "name": "alsa_input.usb-Shure_Inc_Shure_MV7_-00.mono-fallback",
                "description": "Shure MV7+",
                "media_class": "Audio/Source",
                "state": "idle",
                "is_mv7plus": true
            }
        ]);
    });
    let mut mgr = load_all_extensions(host.clone());

    // 1. Monitor brightness slider: rapid *_change events do not spawn subprocess immediately
    mgr.on_action(
        "omarchy.monitor",
        "brightness_change",
        json!({ "value": 55 }),
    )
    .expect("brightness change 1");
    mgr.on_action(
        "omarchy.monitor",
        "brightness_change",
        json!({ "value": 60 }),
    )
    .expect("brightness change 2");
    host.with_state(|s| {
        assert!(
            !s.process_runs
                .iter()
                .any(|r| r.program == "omarchy-brightness-display"),
            "brightness_change must debounce rather than run subprocess synchronously"
        );
        assert!(
            s.timers_cancelled
                .iter()
                .any(|(ext, _)| ext == "omarchy.monitor"),
            "second brightness_change must cancel previous debounce timer"
        );
    });
    // Debounce timer expires -> writes 60% once
    mgr.on_event("monitor.slider_flush:brightness:eDP-1", json!(null));
    // Releasing slider fires brightness_commit with the same 60% -> deduplicated (still 1 call)
    mgr.on_action(
        "omarchy.monitor",
        "brightness_commit",
        json!({ "value": 60 }),
    )
    .expect("brightness commit same value");
    host.with_state(|s| {
        let writes: Vec<&ProcessRunRequest> = s
            .process_runs
            .iter()
            .filter(|r| r.program == "omarchy-brightness-display")
            .collect();
        assert_eq!(
            writes.len(),
            1,
            "commit with already-written value must be deduplicated, got: {writes:?}"
        );
        assert_eq!(
            writes[0].args,
            vec![
                "--no-osd".to_owned(),
                "--monitor".to_owned(),
                "eDP-1".to_owned(),
                "60%".to_owned()
            ]
        );
    });

    // 2. MV7+ gain slider: rapid gain_change debounced -> gain_commit flushes once, second commit deduped
    mgr.on_action("omarchy.mv7plus", "gain_change", json!({ "value": 24.0 }))
        .expect("mv7 gain change 1");
    mgr.on_action("omarchy.mv7plus", "gain_change", json!({ "value": 26.5 }))
        .expect("mv7 gain change 2");
    host.with_state(|s| {
        assert!(
            !s.process_runs
                .iter()
                .any(|r| r.program == "omarchy-audio-mv7plus"
                    && r.args.iter().any(|a| a == "gain")),
            "gain_change must debounce subprocess write"
        );
    });
    mgr.on_action("omarchy.mv7plus", "gain_commit", json!({ "value": 26.5 }))
        .expect("mv7 gain commit");
    mgr.on_action("omarchy.mv7plus", "gain_commit", json!({ "value": 26.5 }))
        .expect("mv7 duplicate gain commit");
    host.with_state(|s| {
        let gain_writes: Vec<&ProcessRunRequest> = s
            .process_runs
            .iter()
            .filter(|r| r.program == "omarchy-audio-mv7plus" && r.args.iter().any(|a| a == "gain"))
            .collect();
        assert_eq!(
            gain_writes.len(),
            1,
            "gain_commit must execute once and dedupe repeat commits, got: {gain_writes:?}"
        );
    });
}

#[test]
fn network_timer_cleanup_disconnect_stats_power_top_up_and_malformed_resilience() {
    let host = MockHost::new();
    let mut mgr = load_all_extensions(host.clone());
    let mut mon_ctx = MonitorCtx::default();

    // 1. Network IPC toggle starts stats timer; backdrop dismiss (render_bar panel_open=false) cancels it
    mgr.on_ipc("omarchy.network", "toggle", vec![])
        .expect("network ipc toggle open");
    host.with_state(|s| {
        assert!(s.timers.iter().any(|(ext, spec)| {
            ext == "omarchy.network"
                && matches!(spec, TimerSpec::EveryMs { topic, .. } if topic == "network.stats_tick")
        }));
    });
    mon_ctx.panel_open = false;
    mgr.render_bar("omarchy.network", &mon_ctx);
    host.with_state(|s| {
        assert!(
            s.timers_cancelled
                .iter()
                .any(|(ext, _)| ext == "omarchy.network"),
            "backdrop dismiss (panel_open = false) must cancel network stats timer"
        );
    });

    // Global panel_open sync & cross-monitor dismiss/toggle:
    // 1) Opening on DP-1 and receiving global panel_open=true on DP-2 keeps stats_timer_id active.
    // 2) Backdrop dismiss (panel_open=false on any monitor, e.g. DP-2 after DP-1 unplug) closes
    //    and cancels stats_timer_id unconditionally.
    // 3) Re-copying cancels prior copied_timer_id cleanly.
    let cancel_count_before = host.with_state(|s| s.timers_cancelled.len());
    mgr.on_action(
        "omarchy.network",
        "toggle_panel",
        json!({ "monitor": "DP-1" }),
    )
    .expect("toggle open on DP-1");
    let dp2_open = MonitorCtx {
        monitor_name: "DP-2".to_owned(),
        panel_open: true,
        ..MonitorCtx::default()
    };
    mgr.render_bar("omarchy.network", &dp2_open);
    assert_eq!(
        host.with_state(|s| s.timers_cancelled.len()),
        cancel_count_before,
        "global panel_open=true on secondary monitor must keep stats timer active"
    );

    let dp2_closed = MonitorCtx {
        monitor_name: "DP-2".to_owned(),
        panel_open: false,
        ..MonitorCtx::default()
    };
    mgr.render_bar("omarchy.network", &dp2_closed);
    assert_eq!(
        host.with_state(|s| s.timers_cancelled.len()),
        cancel_count_before + 1,
        "panel_open=false on any monitor must close and cancel stats_timer_id unconditionally"
    );

    // Cross-monitor toggle_panel closes cleanly without desync.
    mgr.on_action(
        "omarchy.network",
        "toggle_panel",
        json!({ "monitor": "DP-1" }),
    )
    .expect("re-open on DP-1");
    let cancel_before_cross_toggle = host.with_state(|s| s.timers_cancelled.len());
    mgr.on_action(
        "omarchy.network",
        "toggle_panel",
        json!({ "monitor": "DP-2" }),
    )
    .expect("close from DP-2");
    assert_eq!(
        host.with_state(|s| s.timers_cancelled.len()),
        cancel_before_cross_toggle + 1,
        "toggle_panel from another monitor must close and cancel stats_timer_id"
    );

    mgr.on_action(
        "omarchy.network",
        "copy_text",
        json!({ "text": "10.0.0.1", "field": "ip" }),
    )
    .expect("first copy");
    let cancel_after_first_copy = host.with_state(|s| s.timers_cancelled.len());
    mgr.on_action(
        "omarchy.network",
        "copy_text",
        json!({ "text": "10.0.0.2", "field": "gw" }),
    )
    .expect("second copy");
    assert_eq!(
        host.with_state(|s| s.timers_cancelled.len()),
        cancel_after_first_copy + 1,
        "re-copying must cancel prior copied_timer_id"
    );

    // Disconnect clears stale ping / loss / stats so panel does not display old rates
    mgr.on_event(
        "network.changed",
        json!({
            "connectivity": "none",
            "active_kind": "disconnected",
            "devices": []
        }),
    );
    let disc_panel = mgr
        .render_panel("omarchy.network", &PanelCtx::default())
        .expect("disconnected network panel");
    let disc_texts = collect_all_texts(&disc_panel);
    assert!(
        !disc_texts.iter().any(|t| t.contains("MB/s")),
        "stale RX/TX rates must be cleared on disconnect, got: {disc_texts:?}"
    );

    // 2. Power: IPC toggle guarded when desktop (!is_present)
    let desktop_toggle = mgr
        .on_ipc("omarchy.power", "toggle", vec![])
        .expect("power ipc toggle on desktop");
    assert_eq!(desktop_toggle["is_present"], false);
    assert_eq!(desktop_toggle["open"], false);

    // Laptop with charge limit enabled: top_up_once false re-arms charge limit; fully-charged auto-resets
    mgr.on_event(
        "upower.changed",
        json!({
            "battery": { "is_present": true, "percentage": 80.0, "state": "charging" },
            "charge_limit_enabled": true,
            "charge_limit_percent": 80
        }),
    );
    mgr.on_action("omarchy.power", "top_up_once", json!({ "checked": true }))
        .expect("enable top_up_once");
    mgr.on_action("omarchy.power", "top_up_once", json!({ "checked": false }))
        .expect("disable top_up_once re-arms limit");
    host.with_state(|s| {
        assert!(
            s.service_calls
                .iter()
                .any(|(_, dom, m, p)| *dom == ServiceDomain::UPower
                    && m == "set_charge_limit"
                    && p == &json!([true, 80]))
        );
    });
    mgr.on_action("omarchy.power", "top_up_once", json!({ "checked": true }))
        .expect("re-enable top_up_once");
    mgr.on_event(
        "upower.changed",
        json!({ "battery": { "is_present": true, "percentage": 100.0, "state": "fully-charged" } }),
    );
    let power_panel = mgr
        .render_panel("omarchy.power", &PanelCtx::default())
        .expect("power panel after full");
    match find_by_key(&power_panel, "top_up_once_toggle").expect("top_up_once toggle") {
        ViewNode::Toggle { checked, .. } => {
            assert!(!*checked, "top_up_once must auto-reset on fully-charged")
        }
        other => panic!("expected Toggle, got {other:?}"),
    }

    // 3. Malformed JSON & nil payloads never crash any extension into Error state
    host.with_state(|s| {
        s.monitor_state_stdout = "{not valid json!!!".to_owned();
        s.mv7_status_stdout = "[broken".to_owned();
        s.files.insert(
            "/home/tester/.local/state/omarchy/battery/usage.json".to_owned(),
            b"{{{invalid".to_vec(),
        );
        s.pipewire_nodes = json!([{ "id": 7, "name": "mv7+", "description": "MV7+" }]);
    });
    mgr.on_event("hyprland.configreloaded", json!(null));
    mgr.on_event("pipewire.changed", json!(null));
    mgr.on_action("omarchy.network", "panel_key", json!(null))
        .expect("network nil payload");
    mgr.on_action("omarchy.monitor", "layout_drag", json!(null))
        .expect("monitor nil payload");
    mgr.on_action("omarchy.power", "set_power_profile", json!(null))
        .expect("power nil payload");
    mgr.on_action("omarchy.mv7plus", "gain_commit", json!(null))
        .expect("mv7 nil payload");

    for id in [
        "omarchy.network",
        "omarchy.monitor",
        "omarchy.power",
        "omarchy.mv7plus",
    ] {
        assert_eq!(
            mgr.extension_status(id),
            Some(&ExtensionStatus::Active),
            "extension '{id}' must stay Active after malformed JSON and nil payloads"
        );
    }
}

#[test]
fn network_panel_layout_fits_within_inner_width_and_equal_stat_tiles() {
    let host = MockHost::new();
    host.with_state(|s| {
        s.network_snapshot = json!({
            "available": true,
            "wireless_enabled": true,
            "connectivity": "full",
            "active_kind": "ethernet",
            "active_iface": "enp5s0",
            "ethernet_speed_mbps": 1000,
            "ipv4_address": "192.168.88.248",
            "gateway": "192.168.88.1",
            "devices": [
                {
                    "iface": "enp5s0",
                    "kind": "ethernet",
                    "connected": true,
                    "speed_mbps": 1000,
                    "ipv4_address": "192.168.88.248",
                    "gateway": "192.168.88.1"
                }
            ],
            "access_points": [
                {
                    "ssid": "MikroTik-6B468A",
                    "bssid": "AA:BB:CC:DD:EE:01",
                    "strength": 57,
                    "frequency_mhz": 5180,
                    "band": "5ghz",
                    "secured": true,
                    "active": true,
                    "known": true
                },
                {
                    "ssid": "MikroTik-6B468A-IoT",
                    "bssid": "AA:BB:CC:DD:EE:02",
                    "strength": 94,
                    "frequency_mhz": 2437,
                    "band": "2.4ghz",
                    "secured": true,
                    "active": false,
                    "known": false
                }
            ],
            "stats": {
                "iface": "enp5s0",
                "rx_bytes": 42_734_924_595_u64,
                "tx_bytes": 10_737_418_240_u64,
                "rx_bytes_per_sec": 0.0,
                "tx_bytes_per_sec": 0.0
            }
        });
    });

    let mut mgr = load_all_extensions(host);
    let panel_ctx = PanelCtx {
        width: 352.0,
        ..PanelCtx::default()
    };
    let expected_inner_w = panel_ctx.width;
    let panel = mgr
        .render_panel("omarchy.network", &panel_ctx)
        .expect("network panel renders");

    // 1. Root col matches panel_ctx.width directly, with no double padding or bg
    match &panel {
        ViewNode::Col { props, .. } => {
            assert_eq!(props.events.key.as_deref(), Some("network_panel_root"));
            assert_eq!(props.style.width, Some(expected_inner_w));
            assert_eq!(
                props.style.padding, None,
                "panel_card_frame already applies outer padding"
            );
            assert_eq!(
                props.style.bg, None,
                "panel_card_frame already paints outer card background"
            );
        }
        other => panic!("expected root Col, got {other:?}"),
    }

    // 2. Hero header fits strictly within inner_width and Wi-Fi toggle has compact explicit width
    match find_by_key(&panel, "network_hero").expect("network_hero") {
        ViewNode::Row { props, .. } => {
            assert_eq!(props.style.width, Some(expected_inner_w));
        }
        other => panic!("expected Row for network_hero, got {other:?}"),
    }
    match find_by_key(&panel, "wifi_radio_toggle").expect("wifi_radio_toggle") {
        ViewNode::Toggle { props, label, .. } => {
            assert_eq!(label, "Wi-Fi");
            let toggle_w = props
                .style
                .width
                .expect("wifi_radio_toggle must carry explicit compact width");
            assert!(
                toggle_w <= 96.0,
                "wifi_radio_toggle width {toggle_w} must stay compact inside header"
            );
        }
        other => panic!("expected Toggle for wifi_radio_toggle, got {other:?}"),
    }

    // 3. 4 metric tiles (Ping, Loss, RX, TX) are equal-width spanning full inner_width
    match find_by_key(&panel, "network_stats_grid").expect("network_stats_grid") {
        ViewNode::Grid {
            props,
            columns,
            col_gap,
            children,
            ..
        } => {
            assert_eq!(*columns, 4);
            assert_eq!(props.style.width, Some(expected_inner_w));
            assert_eq!(children.len(), 4);
            let gap = col_gap.unwrap_or(6.0);
            let expected_tile_w = (expected_inner_w - gap * 3.0) / 4.0;
            for (idx, child) in children.iter().enumerate() {
                match child {
                    ViewNode::Col { props, .. } => {
                        let w = props
                            .style
                            .width
                            .expect("each stat tile must specify equal width");
                        assert!(
                            (w - expected_tile_w).abs() < 0.01,
                            "stat tile {idx} width {w} != expected {expected_tile_w}"
                        );
                    }
                    other => panic!("expected Col stat card, got {other:?}"),
                }
            }
        }
        other => panic!("expected Grid for network_stats_grid, got {other:?}"),
    }

    // 4. Addr pills, Band pills, DNS pills, and Scroll list fit strictly within inner_width,
    //    while AP rows inside wifi_list_scroll reserve a 10px right scrollbar gutter.
    for key in [
        "network_addr_row",
        "wifi_band_pills",
        "dns_pills",
        "wifi_list_scroll",
    ] {
        let node = find_by_key(&panel, key).unwrap_or_else(|| panic!("missing node {key}"));
        let style_w = match node {
            ViewNode::Row { props, .. } | ViewNode::Scroll { props, .. } => props.style.width,
            _ => None,
        };
        assert_eq!(
            style_w,
            Some(expected_inner_w),
            "node '{key}' width must match inner_width {expected_inner_w}"
        );
    }
    let expected_ap_row_w = expected_inner_w - 10.0;
    for key in ["ap:MikroTik-6B468A", "ap:MikroTik-6B468A-IoT"] {
        let node = find_by_key(&panel, key).unwrap_or_else(|| panic!("missing node {key}"));
        let style_w = match node {
            ViewNode::Row { props, .. } => props.style.width,
            _ => None,
        };
        assert_eq!(
            style_w,
            Some(expected_ap_row_w),
            "AP row '{key}' width must match inner_width - 10 ({expected_ap_row_w})"
        );
    }
}

#[test]
fn monitor_panel_real_omarchy_state_layout_and_cli_commands() {
    let host = MockHost::new();
    let displays_json = json!([
        {
            "name": "DP-3",
            "make": "LG Electronics",
            "model": "UltraGear 32",
            "enabled": true,
            "focused": true,
            "width": 3840,
            "height": 2160,
            "physicalWidth": 700,
            "physicalHeight": 390,
            "refreshRate": 144.05,
            "scale": 1.0,
            "x": 0,
            "y": 0,
            "transform": 0,
            "mirrorOf": "none",
            "availableModes": [
                "4096x2160@60.00Hz",
                "3840x2160@240.08Hz",
                "3840x2160@144.05Hz",
                "3840x2160@95.03Hz",
                "3840x2160@60.00Hz",
                "2560x1440@144.00Hz",
                "1920x1080@60.00Hz"
            ],
            "brightness": null
        }
    ])
    .to_string();
    // Exact 9-line format produced by `/usr/share/omarchy/bin/omarchy-monitor-state`
    let real_nine_line_state = format!("\n\nDP-3\n\n\nDP-3\n1\n{displays_json}\n\n");

    host.with_state(|s| {
        s.hyprland_monitors = json!([
            {
                "id": 0,
                "name": "DP-3",
                "width": 3840,
                "height": 2160,
                "scale": 1.0,
                "active_workspace_id": 1,
                "focused": true
            }
        ]);
        s.monitor_state_stdout = real_nine_line_state;
        s.text_size_stdout =
            "text size: 14 px\ngtk text-scaling-factor: 1.1818\nterminal font: 11 pt\n".to_owned();
    });

    let mut mgr = load_all_extensions(host.clone());
    let panel_ctx = PanelCtx {
        width: 352.0,
        ..PanelCtx::default()
    };
    let expected_inner_w = panel_ctx.width;
    let panel = mgr
        .render_panel("omarchy.monitor", &panel_ctx)
        .expect("monitor panel renders");

    // 1. Root container matches panel_ctx.width directly without redundant outer padding or bg
    match &panel {
        ViewNode::Col { props, .. } => {
            assert_eq!(props.events.key.as_deref(), Some("monitor_panel_root"));
            assert_eq!(props.style.width, Some(expected_inner_w));
            assert_eq!(props.style.padding, None);
            assert_eq!(props.style.bg, None);
        }
        other => panic!("expected root Col, got {other:?}"),
    }

    // 2. Hero title uses model name and subtitle shows real resolution, 144 Hz, and PPI
    let texts = collect_all_texts(&panel);
    assert!(
        texts.iter().any(|t| t == "UltraGear 32"),
        "hero title must use display model, got: {texts:?}"
    );
    assert!(
        texts
            .iter()
            .any(|t| t == "3840×2160 · 144 Hz · 140 ppi" || t == "3840×2160 · 144 Hz · 139 ppi"),
        "hero subtitle must include real 3840×2160 · 144 Hz · ppi, got: {texts:?}"
    );

    // 3. Brightness slider is hidden when monitor reports brightness: null (no DDC/CI)
    assert!(
        find_by_key(&panel, "brightness_slider").is_none(),
        "brightness slider must be hidden when monitor reports null brightness"
    );

    // 4. Text Size slider reads 14px from omarchy-display-text-size and renders "14px" (not stop index "5")
    match find_by_key(&panel, "text_size_value").expect("text_size_value") {
        ViewNode::Text { text, .. } => assert_eq!(text, "14px"),
        other => panic!("expected Text for text_size_value, got {other:?}"),
    }
    match find_by_key(&panel, "text_size_slider").expect("text_size_slider") {
        ViewNode::Slider {
            label,
            unit,
            value,
            props,
            ..
        } => {
            assert_eq!(
                *label, None,
                "slider must omit built-in label so it never prints raw stop index"
            );
            assert_eq!(*unit, None);
            assert_eq!(*value, 5.0, "14px is stop index 5 in [9,10,11,12,14,16,20]");
            assert_eq!(props.style.width, Some(expected_inner_w));
        }
        other => panic!("expected Slider for text_size_slider, got {other:?}"),
    }

    // 5. Resolution pills exclude CTA-861 DCI 4K (4096x2160) & sort highest-to-lowest: 4K, 1440p, 1080p
    assert!(
        find_by_key(&panel, "res:4096x2160").is_none(),
        "CTA-861 4096x2160 must not hijack 16:9 aspect ratio or create a duplicate 4K pill"
    );
    match find_by_key(&panel, "resolution_pills").expect("resolution_pills") {
        ViewNode::Row {
            children, props, ..
        } => {
            assert_eq!(props.style.width, Some(expected_inner_w));
            let labels: Vec<&str> = children
                .iter()
                .filter_map(|c| match c {
                    ViewNode::Button { label, .. } => Some(label.as_str()),
                    _ => None,
                })
                .collect();
            assert_eq!(labels, vec!["4K", "1440p", "1080p"]);
        }
        other => panic!("expected Row for resolution_pills, got {other:?}"),
    }

    // 6. Refresh Rate pills parsed from availableModes & sorted highest-to-lowest: 240, 144, 95, 60 Hz
    match find_by_key(&panel, "refresh_pills").expect("refresh_pills") {
        ViewNode::Row {
            children, props, ..
        } => {
            assert_eq!(props.style.width, Some(expected_inner_w));
            let labels: Vec<&str> = children
                .iter()
                .filter_map(|c| match c {
                    ViewNode::Button { label, .. } => Some(label.as_str()),
                    _ => None,
                })
                .collect();
            assert_eq!(labels, vec!["240 Hz", "144 Hz", "95 Hz", "60 Hz"]);
        }
        other => panic!("expected Row for refresh_pills, got {other:?}"),
    }

    // 7. Arrangement canvas matches inner_width cleanly
    match find_by_key(&panel, "monitor_layout_canvas").expect("monitor_layout_canvas") {
        ViewNode::Canvas { width, .. } => assert_eq!(*width, expected_inner_w),
        other => panic!("expected Canvas, got {other:?}"),
    }

    // 8. Dispatching real Omarchy CLI commands for scale, resolution, refresh rate, and rotation
    mgr.on_action(
        "omarchy.monitor",
        "set_scale",
        json!({ "monitor": "DP-3", "scale": "1.6", "value": 1.6 }),
    )
    .expect("set_scale");
    mgr.on_action(
        "omarchy.monitor",
        "set_resolution",
        json!({ "monitor": "DP-3", "width": 2560, "height": 1440 }),
    )
    .expect("set_resolution");
    mgr.on_action(
        "omarchy.monitor",
        "set_refresh",
        json!({ "monitor": "DP-3", "width": 3840, "height": 2160, "refresh": 240.08, "rate_str": "240.08" }),
    )
    .expect("set_refresh");
    mgr.on_action(
        "omarchy.monitor",
        "set_rotation",
        json!({ "monitor": "DP-3", "transform": 3, "degrees": 270 }),
    )
    .expect("set_rotation");

    host.with_state(|s| {
        assert!(
            s.process_runs.iter().any(|r| {
                r.program == "omarchy-hyprland-monitor-scaling"
                    && r.args == vec!["--monitor".to_owned(), "DP-3".to_owned(), "1.6".to_owned()]
            }),
            "set_scale must pass --monitor DP-3 1.6, got: {:?}",
            s.process_runs
        );
        assert!(
            s.process_runs.iter().any(|r| {
                r.program == "omarchy-hyprland-monitor-resolution"
                    && r.args
                        == vec![
                            "--monitor".to_owned(),
                            "DP-3".to_owned(),
                            "2560x1440".to_owned(),
                        ]
            }),
            "set_resolution must pass --monitor DP-3 2560x1440 (no @rate), got: {:?}",
            s.process_runs
        );
        assert!(
            s.process_runs.iter().any(|r| {
                r.program == "omarchy-hyprland-monitor-resolution"
                    && r.args
                        == vec![
                            "--monitor".to_owned(),
                            "DP-3".to_owned(),
                            "3840x2160@240.08".to_owned(),
                        ]
            }),
            "set_refresh must pass exact mode rate --monitor DP-3 3840x2160@240.08, got: {:?}",
            s.process_runs
        );
        assert!(
            s.process_runs.iter().any(|r| {
                r.program == "omarchy-hyprland-monitor-rotate"
                    && r.args == vec!["--monitor".to_owned(), "DP-3".to_owned(), "270".to_owned()]
            }),
            "set_rotation must pass degrees --monitor DP-3 270, got: {:?}",
            s.process_runs
        );
    });

    // 9. Fallback to `hyprctl monitors -j` when omarchy-monitor-state fails
    host.with_state(|s| {
        s.monitor_state_exit_code = 1;
        s.monitor_state_stdout.clear();
        s.hyprctl_monitors_stdout = json!([
            {
                "id": 0,
                "name": "DP-3",
                "model": "UltraGear 32",
                "width": 3840,
                "height": 2160,
                "refreshRate": 240.08,
                "scale": 1.6,
                "x": 0,
                "y": 0,
                "transform": 1,
                "focused": true,
                "disabled": false,
                "availableModes": ["3840x2160@240.08Hz", "3840x2160@144.05Hz", "3840x2160@60.00Hz"]
            }
        ])
        .to_string();
    });
    mgr.on_event("hyprland.configreloaded", json!(null));
    let fallback_panel = mgr
        .render_panel("omarchy.monitor", &panel_ctx)
        .expect("fallback monitor panel");
    let fallback_texts = collect_all_texts(&fallback_panel);
    assert!(
        fallback_texts.iter().any(|t| t.contains("240 Hz")),
        "hyprctl monitors -j fallback must populate 240 Hz, got: {fallback_texts:?}"
    );
    match find_by_key(&fallback_panel, "rotate_btn").expect("rotate_btn") {
        ViewNode::Button { label, .. } => assert_eq!(label, "90°"),
        other => panic!("expected Button for rotate_btn, got {other:?}"),
    }
}
