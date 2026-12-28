use super::*;

#[test]
fn private_connector_waits_through_heartbeats_and_retries_only_busy_slots() {
    use protocol::{TUNNEL_BUSY, TUNNEL_DENIED, TUNNEL_IDLE, TUNNEL_READY, TUNNEL_START};
    // Each zero reserves a byte in the transcript for the connector's echo.
    let mut wire = io::Cursor::new(vec![
        TUNNEL_READY,
        TUNNEL_IDLE,
        0,
        TUNNEL_IDLE,
        0,
        TUNNEL_START,
        22,
    ]);
    assert!(wait_for_sender(&mut wire).unwrap());
    assert_eq!(wire.position(), 6);
    assert_eq!(wire.get_ref()[2], TUNNEL_IDLE);
    assert_eq!(wire.get_ref()[4], TUNNEL_IDLE);
    assert!(!wait_for_sender(&mut io::Cursor::new([TUNNEL_BUSY])).unwrap());
    for status in [TUNNEL_DENIED, TUNNEL_START, TUNNEL_IDLE, 0] {
        assert!(wait_for_sender(&mut io::Cursor::new([status])).is_err());
    }
    assert!(wait_for_sender(&mut io::Cursor::new([TUNNEL_READY])).is_err());
}

fn route() -> Settings {
    Settings {
        hostname: "hooks.example.org".into(),
        method: "POST".into(),
        path: "/payments".into(),
        certificate: PathBuf::new(),
        key: PathBuf::new(),
    }
}

#[test]
fn private_route_keeps_signed_bytes_and_repeated_headers() {
    let input = b"POST /payments?state=%2f HTTP/1.1\r\nHost: hooks.example.org:443\r\nX-Signature: one\r\nX-Signature: two\r\nX-Forwarded-For: untrusted\r\nContent-Length: 4\r\n\r\na\0\xffb";
    let request = read_request(&mut input.as_slice(), &route()).unwrap();
    assert_eq!(request.target, "/payments?state=%2f");
    assert_eq!(request.body.0, b"a\0\xffb");
    let headers = request.validated_headers().unwrap();
    assert_eq!(headers.get_all("x-signature").iter().count(), 2);
    assert!(!headers.contains_key("x-forwarded-for"));
}

#[test]
fn private_route_rejects_wrong_destination_and_ambiguous_framing() {
    for input in [
        "GET /payments HTTP/1.1\r\nHost: hooks.example.org",
        "POST /other HTTP/1.1\r\nHost: hooks.example.org",
        "POST /payments HTTP/1.1\r\nHost: other.example.org",
        "POST /payments HTTP/1.1\r\nHost: hooks.example.org\r\nHost: hooks.example.org",
        "POST /payments HTTP/1.1\r\nHost: hooks.example.org\r\nTransfer-Encoding: chunked",
        "POST /payments HTTP/1.1\r\nHost: hooks.example.org\r\nContent-Length: 0\r\nContent-Length: 0",
        "POST /payments HTTP/1.1\r\nHost: hooks.example.org\r\nContent-Length: 2097153",
        "POST /payments HTTP/1.1\r\nHost: hooks.example.org\r\nContent-Length: 9",
    ] {
        let bytes = format!("{input}\r\n\r\n");
        assert!(
            read_request(&mut bytes.as_bytes(), &route()).is_err(),
            "{input}"
        );
    }
}
