use std::io::{Read, Write};
use std::os::unix::net::UnixListener;
use std::thread;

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
        r#"[{"id":0,"name":"WL-1","width":2880,"height":1800,"scale":2.0,"activeWorkspace":{"id":2},"focused":true}]"#,
    )
    .expect("monitors");
    assert_eq!(monitors.len(), 1);
    assert_eq!(monitors[0].logical_size(), (1440.0, 900.0));
}

#[test]
fn filters_relevant_hyprland_socket2_events() {
    assert!(is_relevant_event("workspacev2>>2,2\n"));
    assert!(is_relevant_event("activewindow>>foot,bash\n"));
    assert!(is_relevant_event("configreloaded>>\n"));
    assert!(!is_relevant_event(
        "activelayout>>at-translated-set-2,English\n"
    ));
    assert!(!is_relevant_event("malformed-line"));
}

#[test]
fn queries_mock_hyprland_command_socket() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sock = dir.path().join(".socket.sock");
    let event_sock = dir.path().join(".socket2.sock");
    let listener = UnixListener::bind(&sock).expect("bind mock hyprland socket");

    let server = thread::spawn(move || {
        for _ in 0..6 {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut cmd = [0u8; 256];
            let n = stream.read(&mut cmd).expect("read cmd");
            let text = std::str::from_utf8(&cmd[..n]).expect("utf8");
            let reply = match text {
                "j/workspaces" => r#"[{"id":1,"name":"1","windows":1,"monitor":"WL-1"}]"#,
                "j/activeworkspace" => r#"{"id":1,"name":"1"}"#,
                "j/activewindow" => {
                    r#"{"address":"0x1","class":"kitty","title":"shell","workspace":{"id":1}}"#
                }
                "j/monitors" => {
                    r#"[{"id":0,"name":"WL-1","width":1440,"height":900,"scale":1.0,"activeWorkspace":{"id":1},"focused":true}]"#
                }
                "dispatch hl.dsp.focus({ workspace = 3 })" => "ok",
                r#"dispatch hl.dsp.exec_cmd("notify-send \"hi\"")"# => "ok",
                other => panic!("unexpected mock query: {other}"),
            };
            stream.write_all(reply.as_bytes()).expect("write reply");
        }
    });

    let client = HyprlandClient::from_paths("test-sig", sock, event_sock);
    let snap = client.snapshot();
    assert!(snap.connected);
    assert_eq!(snap.active_workspace_id, 1);
    assert_eq!(snap.workspaces.len(), 1);
    assert_eq!(snap.active_window.as_ref().expect("window").class, "kitty");
    assert_eq!(snap.monitors.len(), 1);

    client.dispatch_workspace(3).expect("dispatch workspace");
    client
        .dispatch_exec(r#"notify-send "hi""#)
        .expect("dispatch exec");
    server.join().expect("server thread");
}
