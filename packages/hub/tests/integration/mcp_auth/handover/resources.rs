use super::*;
use std::io::{BufRead, BufReader};

#[cfg(target_os = "linux")]
#[test]
#[ignore = "native unavailable-store session through scripts/check-auth-handover.mjs --store"]
fn auth_handover_native_store_independent_releases_unavailable_bus_recovers_without_reauthorizing()
{
    let mut h = Harness::new();
    h.executable = hub_command();
    h.system_store = true;
    h.headers();
    let (_, tokens) = h.first_login();
    let session = h.initialize(&tokens.access);
    h.stop_manager().unwrap();
    let mut command = Command::new(&h.executable);
    h.configure(&mut command);
    let output = command
        .args(["mcp", "auth", "headers"])
        .env(
            "DBUS_SESSION_BUS_ADDRESS",
            format!("unix:path={}", h.dir.join("absent-session-bus").display()),
        )
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let list = h.hub_command(&["mcp", "auth", "list", "--json"]);
    assert!(list.status.success());
    assert_eq!(
        command_result(&list.stdout)["items"][0]["state"],
        "waiting_for_store"
    );
    assert_eq!(
        h.echo(&tokens.access, &session, "store unavailable").status,
        503
    );
    assert_eq!(h.auth.refresh_count(), 0);
    h.stop_manager().unwrap();
    h.headers();
    assert_eq!(
        h.echo(&tokens.access, &session, "store recovered").status,
        200
    );
    assert_eq!(h.auth.authorize_count(), 1);
    assert_eq!(h.mcp.initializations(), 1);
    assert_eq!(h.auth.reused_refresh_tokens(), 0);
}

fn request(h: &Harness, token: &str, session: &str, body: &[u8]) -> TcpStream {
    let mut stream = TcpStream::connect(("127.0.0.1", h.port)).expect("fixture request");
    stream
        .set_read_timeout(Some(WAIT))
        .expect("fixture request");
    stream
        .set_write_timeout(Some(WAIT))
        .expect("fixture request");
    write!(stream, "POST {} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {token}\r\nMcp-Session-Id: {session}\r\nMCP-Protocol-Version: 2025-06-18\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n", h.path(), h.host(), body.len()).expect("fixture request");
    stream
}

#[test]
#[ignore = "native resource continuity through scripts/check-auth-handover.mjs"]
fn auth_handover_independent_releases_preserve_post_streams_buffers_and_backpressure() {
    let h = fixture();
    let (_, tokens) = h.first_login();
    let session = h.initialize(&tokens.access);
    let body = json!({"jsonrpc":"2.0","id":42,"method":"tools/call","params":{"name":"stream","_meta":{"progressToken":"retained-progress"}}}).to_string();
    let mut events = Stream::request(&h, &tokens.access, &session, "POST", body.as_bytes());
    let upload = json!({"jsonrpc":"2.0","id":43,"method":"tools/call","params":{"name":"echo","arguments":{"text":"buffered-".repeat(128*1024)}}}).to_string();
    let mut partial = request(&h, &tokens.access, &session, upload.as_bytes());
    partial.write_all(&upload.as_bytes()[..1024]).unwrap();
    let bulk =
        json!({"jsonrpc":"2.0","id":44,"method":"tools/call","params":{"name":"bulk"}}).to_string();
    let mut blocked = request(&h, &tokens.access, &session, bulk.as_bytes());
    blocked.write_all(bulk.as_bytes()).unwrap();
    let mut blocked = BufReader::new(blocked);
    let mut head = Vec::new();
    loop {
        let mut line = String::new();
        blocked.read_line(&mut line).unwrap();
        assert_ne!(line, "");
        head.extend_from_slice(line.as_bytes());
        if line == "\r\n" {
            break;
        }
    }
    // Keep the large response unread while both managers are replaced. Its size
    // exceeds ordinary socket buffers; no helper drains it in the background.
    for (n, binary) in binaries().iter().enumerate().skip(1) {
        let source = identity(&h);
        control(
            &h,
            &source,
            "auth_handover_prepare",
            selection_for(&h, &format!("resource-{n}"), binary),
        );
        wait_successor(&h, &source);
        h.mcp.emit(&json!({"jsonrpc":"2.0","method":"notifications/progress","params":{"progressToken":"retained-progress","progress":n}}));
        let event = events.next();
        assert!(event.contains("notifications/progress") && event.contains("retained-progress"));
        assert!(event.contains(&format!("\"progress\":{n}")));
        assert_eq!(
            h.echo(&tokens.access, &session, "beside blocked response")
                .status,
            200
        );
    }
    partial.write_all(&upload.as_bytes()[1024..]).unwrap();
    partial.shutdown(std::net::Shutdown::Write).unwrap();
    let mut received = Vec::new();
    partial.read_to_end(&mut received).unwrap();
    let uploaded = parse_response(&received);
    assert_eq!(uploaded.status, 200);
    assert_eq!(
        uploaded.json()["result"]["content"][0]["text"],
        "buffered-".repeat(128 * 1024)
    );
    blocked.read_to_end(&mut head).unwrap();
    let downloaded = parse_response(&head);
    assert_eq!(downloaded.status, 200);
    assert_eq!(downloaded.body, vec![0x5a; 16 * 1024 * 1024]);
    let cancelled = h.mcp(Some(&tokens.access), Some(&session), &json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":42,"reason":"fixture done"}}));
    assert_eq!(cancelled.status, 202);
    assert!(
        h.mcp
            .seen()
            .iter()
            .any(|seen| seen.method.as_deref() == Some("notifications/cancelled"))
    );
    let closed = send(
        &h.host(),
        h.port,
        "DELETE",
        &h.path(),
        &[
            ("Authorization", &format!("Bearer {}", tokens.access)),
            ("Mcp-Session-Id", &session),
            ("MCP-Protocol-Version", "2025-06-18"),
        ],
        b"",
    );
    assert_eq!(closed.status, 200);
    assert_eq!(h.mcp.deletes(), 1);
    assert_eq!(h.mcp.initializations(), 1);
    assert_eq!(h.auth.authorize_count(), 1);
    assert_eq!(h.auth.reused_refresh_tokens(), 0);
    assert!(
        h.mcp
            .seen()
            .iter()
            .skip(1)
            .all(|seen| seen.session.as_deref() == Some(session.as_str())
                && seen.protocol.as_deref() == Some("2025-06-18"))
    );
}
