use std::thread;

use super::*;

#[test]
fn roundtrips_requests_and_responses_over_unix_socket() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sock = dir.path().join("runeshell-test.sock");
    let listener = bind_listener(&sock).expect("bind listener");

    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let req = read_request(&stream).expect("read request");
        assert_eq!(
            req,
            Request::Dispatch {
                target: "status-bar".to_owned(),
                action: "toggle-floating".to_owned(),
                args: vec!["true".to_owned()],
            }
        );
        write_response(
            &mut stream,
            &Response::ok_data("dispatched", serde_json::json!({ "floating": true })),
        )
        .expect("write response");
    });

    let reply = send_request(
        &sock,
        &Request::Dispatch {
            target: "status-bar".to_owned(),
            action: "toggle-floating".to_owned(),
            args: vec!["true".to_owned()],
        },
    )
    .expect("send request");
    server.join().expect("server thread");

    assert_eq!(
        reply,
        Response::ok_data("dispatched", serde_json::json!({ "floating": true }))
    );
}

#[test]
fn refuses_to_overwrite_live_daemon_socket() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sock = dir.path().join("live.sock");
    let _first = bind_listener(&sock).expect("first bind");
    let err = bind_listener(&sock).expect_err("second bind should fail");
    assert!(matches!(err, IpcError::Bind { .. }));
}
