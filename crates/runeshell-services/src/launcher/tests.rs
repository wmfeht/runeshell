use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::thread;

use super::*;

#[test]
fn speaks_startmenu_ipc_protocol_over_isolated_socket() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sock = dir.path().join("startmenu-dev.sock");
    let listener = UnixListener::bind(&sock).expect("bind mock startmenu socket");

    let server = thread::spawn(move || {
        for expected in [
            r#"{"cmd":"ping"}"#,
            r#"{"cmd":"toggle","route":"apps"}"#,
            r#"{"cmd":"refresh"}"#,
            r#"{"cmd":"settings"}"#,
            r#"{"cmd":"quit"}"#,
        ] {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut line = String::new();
            let mut reader = BufReader::new(&stream);
            reader.read_line(&mut line).expect("read request");
            assert_eq!(line.trim(), expected);
            stream
                .write_all(b"{\"status\":\"ok\",\"message\":\"handled\"}\n")
                .expect("write response");
        }
    });

    let client = LauncherClient::from_paths(Some(sock), true, None);
    let snap = client.snapshot();
    assert!(snap.available);
    assert!(snap.daemon_ready);
    assert_eq!(snap.socket_label.as_deref(), Some("startmenu-dev.sock"));

    let toggle_msg = client.toggle("apps").expect("toggle");
    assert_eq!(toggle_msg, "handled");
    client.refresh().expect("refresh");
    client.open_settings().expect("settings");
    client.quit_if_isolated();

    server.join().expect("server thread");
}

#[test]
fn reports_unavailable_when_socket_and_binary_absent() {
    let client = LauncherClient::from_paths(None, false, None);
    let snap = client.snapshot();
    assert!(!snap.available);
    assert!(!snap.daemon_ready);
    assert!(client.toggle("root").is_err());
}
