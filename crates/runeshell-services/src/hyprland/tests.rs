use std::io::{Read, Write};
use std::os::unix::net::UnixListener;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use super::*;

#[test]
fn parses_hyprland_json_payloads_and_computes_logical_size() {
    let ws = parse_workspaces_json(
        r#"[
            {"id": -99, "name": "special:scratch", "windows": 1, "monitor": "WL-1"},
            {"id": 2, "name": "2", "windows": 3, "monitor": "WL-1"},
            {"id": 1, "name": "1", "windows": 0, "monitor": "WL-1"}
        ]"#,
    )
    .expect("workspaces");
    assert_eq!(ws.len(), 2);
    assert_eq!(ws[0].id, 2);
    assert_eq!(ws[0].windows, 3);

    let active_ws = parse_active_workspace_json(r#"{"id": 2, "name": "2"}"#).expect("active ws");
    assert_eq!(active_ws, 2);

    let empty_win = parse_active_window_json("{}").expect("empty window");
    assert!(empty_win.is_none());

    let win = parse_active_window_json(
        r#"{"address":"0xabc","class":"foot","title":"bash","workspace":{"id":2,"name":"2"}}"#,
    )
    .expect("active window")
    .expect("present");
    assert_eq!(win.class, "foot");
    assert_eq!(win.title, "bash");
    assert_eq!(win.workspace_id, 2);

    let monitors = parse_monitors_json(
        r#"[
            {"id":0,"name":"WL-1","width":2880,"height":1800,"scale":2.0,"activeWorkspace":{"id":2},"specialWorkspace":{"address":"","type":"","name":""},"focused":true}
        ]"#,
    )
    .expect("monitors");
    assert_eq!(monitors.len(), 1);
    assert_eq!(monitors[0].active_workspace_id, 2);
    assert_eq!(monitors[0].logical_size(), (1440.0, 900.0));
}

#[test]
fn parses_clients_and_devices_json_payloads() {
    let clients = parse_clients_json(
        r#"[
            {
                "address": "0x55a1",
                "mapped": true,
                "hidden": false,
                "at": [10, 40],
                "size": [1200, 800],
                "workspace": {"id": 2, "name": "2"},
                "floating": false,
                "monitor": 0,
                "class": "ghostty",
                "title": "cargo test",
                "initialClass": "com.mitchellh.ghostty",
                "initialTitle": "ghostty",
                "pid": 4242,
                "pinned": false,
                "fullscreen": 2,
                "fullscreenClient": 0
            },
            {
                "address": "0x55a2",
                "mapped": true,
                "hidden": false,
                "at": [0, 0],
                "size": [1920, 1080],
                "workspace": {"id": 3, "name": "3"},
                "floating": true,
                "monitor": 1,
                "class": "mpv",
                "title": "video",
                "pid": 4243,
                "pinned": true,
                "fullscreen": true,
                "fullscreenClient": false
            }
        ]"#,
    )
    .expect("parse clients");
    assert_eq!(clients.len(), 2);
    assert_eq!(clients[0].address, "0x55a1");
    assert_eq!(clients[0].workspace_id, 2);
    assert_eq!(clients[0].fullscreen, 2);
    assert_eq!(clients[0].initial_class, "com.mitchellh.ghostty");
    assert_eq!(clients[1].fullscreen, 2);
    assert_eq!(clients[1].fullscreen_client, 0);
    assert!(clients[1].pinned);

    let devices = parse_devices_json(
        r#"{
            "keyboards": [
                {
                    "address": "0xkb1",
                    "name": "at-translated-set-2-keyboard",
                    "rules": "evdev",
                    "model": "pc105",
                    "layout": "us,de",
                    "variant": ",",
                    "options": "grp:alt_shift_toggle",
                    "active_keymap": "English (US)",
                    "main": true
                }
            ],
            "mice": [
                { "address": "0xm1", "name": "logitech-g-pro" }
            ]
        }"#,
    )
    .expect("parse devices");
    assert_eq!(devices.keyboards.len(), 1);
    assert_eq!(devices.keyboards[0].layout, "us,de");
    assert_eq!(devices.keyboards[0].active_keymap, "English (US)");
    assert!(devices.keyboards[0].main);
    assert_eq!(devices.mice.len(), 1);
    assert_eq!(devices.mice[0].name, "logitech-g-pro");
}

#[test]
fn filters_all_relevant_hyprland_socket2_events() {
    let relevant = [
        "workspacev2>>2,2\n",
        "moveworkspacev2>>2,2,DP-1\n",
        "changeworkspaceid>>2,3\n",
        "focusedmon>>DP-1,2\n",
        "activewindow>>foot,bash\n",
        "openwindow>>0x1,2,foot,bash\n",
        "closewindow>>0x1\n",
        "windowtitle>>0x1\n",
        "fullscreen>>1\n",
        "activespecial>>special:qconsole,DP-1\n",
        "activelayout>>at-translated-set-2,English\n",
        "screencast>>1,0\n",
        "configreloaded>>\n",
        "monitoradded>>DP-2\n",
        "monitorremoved>>DP-2\n",
    ];
    for line in relevant {
        assert!(is_relevant_event(line), "expected relevant: {line}");
    }

    assert!(!is_relevant_event("bell>>0x1\n"));
    assert!(!is_relevant_event("submap>>resize\n"));
    assert!(!is_relevant_event("malformed-line"));
}

#[test]
fn queries_mock_hyprland_command_socket_including_extended_methods() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sock = dir.path().join(".socket.sock");
    let event_sock = dir.path().join(".socket2.sock");
    let listener = UnixListener::bind(&sock).expect("bind mock hyprland socket");

    let server = thread::spawn(move || {
        for _ in 0..17 {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut cmd = [0u8; 256];
            let n = stream.read(&mut cmd).expect("read cmd");
            let text = std::str::from_utf8(&cmd[..n]).expect("utf8");
            let reply = match text {
                "j/workspaces" => {
                    r#"[{"id":1,"name":"1","windows":1,"monitor":"DP-1","hasfullscreen":true},{"id":2,"name":"2","windows":0,"monitor":"DP-2","hasfullscreen":false}]"#
                }
                "j/activeworkspace" => r#"{"id":1,"name":"1"}"#,
                "j/activewindow" => {
                    r#"{"address":"0x1","class":"kitty","title":"shell","workspace":{"id":1}}"#
                }
                "j/monitors" => {
                    r#"[
                        {"id":0,"name":"DP-1","width":2560,"height":1440,"scale":1.0,"activeWorkspace":{"address":"1","id":1,"type":"normal","name":"1"},"specialWorkspace":{"id":-98,"name":"special:qconsole"},"focused":true},
                        {"id":1,"name":"DP-2","width":1920,"height":1080,"scale":1.0,"activeWorkspace":{"address":"2","id":2,"type":"normal","name":"2"},"specialWorkspace":{"address":"","type":"","name":""},"focused":false}
                    ]"#
                }
                r#"dispatch hl.dsp.focus({ workspace = "3" })"# => "ok",
                "j/clients" => {
                    r#"[{"address":"0x1","mapped":true,"hidden":false,"at":[0,0],"size":[100,100],"workspace":{"id":1,"name":"1"},"floating":false,"monitor":0,"class":"kitty","title":"shell","pid":10,"pinned":false,"fullscreen":2}]"#
                }
                r#"dispatch hl.dsp.focus({ window = "address:0x1" })"# => "ok",
                "j/devices" => {
                    r#"{"keyboards":[{"address":"0xkb","name":"main-kbd","layout":"us,fr","active_keymap":"English (US)","main":true}],"mice":[]}"#
                }
                "j/getoption decoration:rounding" => r#"{"option":"decoration:rounding","int":0}"#,
                "j/getoption general:gaps_out" => {
                    r#"{"option":"general:gaps_out","custom":"8 8 8 8"}"#
                }
                "j/getoption animations:enabled" => r#"{"option":"animations:enabled","int":1}"#,
                "j/getoption general:col.active_border" => {
                    r#"{"option":"general:col.active_border","custom":"rgba(3ee0e8ee)"}"#
                }
                "j/getoption general:border_size" => r#"{"option":"general:border_size","int":2}"#,
                "switchxkblayout main-kbd next" => "ok",
                "eval return 42" => "42",
                r#"dispatch hl.dsp.workspace.toggle_special("qconsole")"# => "ok",
                other => panic!("unexpected mock query: {other}"),
            };
            stream.write_all(reply.as_bytes()).expect("write reply");
        }
    });

    let client = HyprlandClient::from_paths("test-sig", sock, event_sock);
    let snap = client.snapshot();
    assert!(snap.connected);
    assert_eq!(snap.active_workspace_id, 1);
    assert_eq!(snap.workspaces.len(), 2);
    assert_eq!(snap.active_window.as_ref().expect("window").class, "kitty");
    assert_eq!(snap.monitors.len(), 2);
    assert!(snap.is_monitor_fullscreen("DP-1"));
    assert!(!snap.is_monitor_fullscreen("DP-2"));
    assert_eq!(
        snap.active_special_for_monitor("DP-1"),
        Some("special:qconsole")
    );
    assert_eq!(snap.active_special_for_monitor("DP-2"), None);
    assert!(snap.has_active_special("special:qconsole"));
    assert!(!snap.has_active_special("special:other"));

    client.dispatch_workspace(3).expect("dispatch workspace");

    let clients = client.clients().expect("clients");
    assert_eq!(clients.len(), 1);
    assert_eq!(clients[0].address, "0x1");

    client.focus_window("0x1").expect("focus raw addr");
    client
        .focus_window("address:0x1")
        .expect("focus prefixed addr");

    let devices = client.devices().expect("devices");
    assert_eq!(devices.keyboards.len(), 1);
    assert_eq!(devices.keyboards[0].name, "main-kbd");

    let geom = client.geometry();
    assert!((geom.corner_radius - 0.0).abs() < 1e-6);
    assert!((geom.gaps_out - 8.0).abs() < 1e-6);
    assert!(geom.animations_enabled);
    assert_eq!(geom.active_border.as_deref(), Some("rgba(3ee0e8ee)"));
    assert_eq!(geom.active_border_size, Some(2));

    client
        .switch_xkb_layout("main-kbd", "next")
        .expect("switch_xkb_layout");
    let eval_out = client.eval("return 42").expect("eval");
    assert_eq!(eval_out, "42");
    client
        .dispatch("togglespecialworkspace qconsole")
        .expect("dispatch");

    server.join().expect("server thread");
}

#[test]
fn coalesces_burst_events_from_socket2_into_single_batch() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("tokio runtime");

    let dir = tempfile::tempdir().expect("tempdir");
    let cmd_sock = dir.path().join(".socket.sock");
    let event_sock = dir.path().join(".socket2.sock");
    let listener = UnixListener::bind(&event_sock).expect("bind mock event socket");

    let emitter = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept event client");
        let burst = concat!(
            "workspacev2>>2,2\n",
            "focusedmon>>DP-1,2\n",
            "activewindow>>foot,bash\n",
            "bell>>ignored\n",
            "fullscreen>>1\n",
            "configreloaded>>\n",
        );
        stream.write_all(burst.as_bytes()).expect("write burst");
        stream.flush().expect("flush");
        // Keep stream open longer than the 20ms coalesce window so timer triggers flush.
        thread::sleep(Duration::from_millis(120));
    });

    let client = HyprlandClient::from_paths("test-coalesce", cmd_sock, event_sock);
    let running = Arc::new(AtomicBool::new(true));
    let (tx, rx) = mpsc::channel();
    let task = client.spawn_event_listener_async(rt.handle(), Arc::clone(&running), move |batch| {
        let _ = tx.send(batch);
    });

    let batch = rx
        .recv_timeout(Duration::from_secs(2))
        .expect("receive coalesced batch");
    assert_eq!(batch.count, 5);
    assert!(batch.config_reloaded);
    assert!(batch.events.contains("workspacev2"));
    assert!(batch.events.contains("fullscreen"));
    assert!(batch.events.contains("configreloaded"));
    assert!(!batch.events.contains("bell"));

    // No duplicate batch should follow for that burst.
    assert!(rx.recv_timeout(Duration::from_millis(80)).is_err());

    running.store(false, Ordering::Release);
    task.abort();
    emitter.join().expect("emitter thread");
    rt.shutdown_background();
}

#[test]
fn dispatch_falls_back_to_legacy_syntax_on_invalid_dispatcher() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sock = dir.path().join(".socket.sock");
    let event_sock = dir.path().join(".socket2.sock");
    let listener = UnixListener::bind(&sock).expect("bind mock hyprland socket");

    let server = thread::spawn(move || {
        for expected in [
            r#"dispatch hl.dsp.focus({ workspace = "4" })"#,
            "dispatch workspace 4",
        ] {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut cmd = [0u8; 256];
            let n = stream.read(&mut cmd).expect("read cmd");
            let text = std::str::from_utf8(&cmd[..n]).expect("utf8");
            assert_eq!(text, expected);
            let reply = if text.starts_with("dispatch hl.dsp.") {
                "Invalid dispatcher"
            } else {
                "ok"
            };
            stream.write_all(reply.as_bytes()).expect("write reply");
        }
    });

    let client = HyprlandClient::from_paths("test-legacy", sock, event_sock);
    client
        .dispatch_workspace(4)
        .expect("fallback dispatch workspace");
    server.join().expect("server thread");
}
