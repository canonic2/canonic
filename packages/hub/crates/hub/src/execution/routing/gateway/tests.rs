use super::{Relay as Gateway, host, http};
use std::{
    io::{Read, Write},
    net::{Ipv4Addr, Shutdown, TcpListener, TcpStream},
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

const LOCAL: std::net::IpAddr = std::net::IpAddr::V4(Ipv4Addr::LOCALHOST);

fn text(head: &http::Head) -> String {
    String::from_utf8(head.bytes.clone()).unwrap()
}

#[test]
fn ordinary_requests_close_after_one_response_and_replace_forwarding_headers() {
    let head = http::rewrite(
        b"POST /submit?x=1 HTTP/1.1\r\nHost: Web.S0123456789ab.LOCALHOST.:4780\r\nConnection: keep-alive, X-Private\r\nKeep-Alive: timeout=5\r\nX-Private: hop\r\nX-Forwarded-For: 10.0.0.9\r\nForwarded: for=10.0.0.9\r\nUpgrade: h2c\r\nContent-Length: 4\r\nCookie: a=b\r\n\r\n",
        LOCAL,
    )
    .unwrap();
    assert_eq!(head.host, "web.s0123456789ab.localhost");
    assert!(!head.upgrade);
    let forwarded = text(&head);
    assert!(
        forwarded.starts_with(
            "POST /submit?x=1 HTTP/1.1\r\nHost: Web.S0123456789ab.LOCALHOST.:4780\r\n"
        )
    );
    for kept in [
        "Content-Length: 4\r\n",
        "Cookie: a=b\r\n",
        "Connection: close\r\n",
    ] {
        assert!(forwarded.contains(kept), "{forwarded}");
    }
    assert!(forwarded.contains("X-Forwarded-For: 127.0.0.1\r\nX-Forwarded-Host: Web.S0123456789ab.LOCALHOST.:4780\r\nX-Forwarded-Proto: http\r\n\r\n"));
    for removed in ["keep-alive", "Keep-Alive", "X-Private", "10.0.0.9", "h2c"] {
        assert!(!forwarded.contains(removed), "{removed} in {forwarded}");
    }
}

#[test]
fn upgrades_keep_their_handshake_headers() {
    let head = http::rewrite(
        b"GET /hmr HTTP/1.1\r\nHost: web.s0123456789ab.localhost:4780\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Key: abc\r\n\r\n",
        LOCAL,
    )
    .unwrap();
    assert!(head.upgrade);
    let forwarded = text(&head);
    assert!(forwarded.contains("Upgrade: websocket\r\n"));
    assert!(forwarded.contains("Sec-WebSocket-Key: abc\r\n"));
    assert!(forwarded.contains("Connection: Upgrade\r\n"));
    assert!(!forwarded.contains("Connection: close"));
}

#[test]
fn ambiguous_or_unroutable_heads_refuse() {
    for head in [
        "GET / HTTP/1.1\r\n\r\n",
        "GET / HTTP/1.1\r\nHost: a.localhost\r\nHost: b.localhost\r\n\r\n",
        "GET http://a.localhost/ HTTP/1.1\r\nHost: a.localhost\r\n\r\n",
        "GET / HTTP/2.0\r\nHost: a.localhost\r\n\r\n",
        "GET  / HTTP/1.1\r\nHost: a.localhost\r\n\r\n",
        "GET / HTTP/1.1\r\nHost: a.localhost\r\nX-Long: one\r\n two\r\n\r\n",
        "GET / HTTP/1.1\r\nHost: a.localhost\r\nContent-Length: 1\r\nTransfer-Encoding: chunked\r\n\r\n",
        "GET / HTTP/1.1\r\nHost: a.localhost\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\n",
        "GET / HTTP/1.1\r\nHost: a.localhost\r\nContent-Length: -1\r\n\r\n",
        "GET / HTTP/1.1\r\nHost: a_b.localhost\r\n\r\n",
        "GET / HTTP/1.1\r\nHost: a.localhost:port\r\n\r\n",
        "GET / HTTP/1.1\r\nBad Header: x\r\nHost: a.localhost\r\n\r\n",
    ] {
        assert!(http::rewrite(head.as_bytes(), LOCAL).is_err(), "{head:?}");
    }
    assert!(http::rewrite(b"OPTIONS * HTTP/1.0\r\nHost: a.localhost\r\n\r\n", LOCAL).is_ok());
    assert_eq!(http::head_length(b"GET / HTTP/1.1\r\n\r\nbody"), Some(18));
}

/// A connected pair whose client side writes one byte every 50 ms until closed.
fn trickling() -> (TcpStream, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (server, _) = listener.accept().unwrap();
    let writer = std::thread::spawn(move || {
        while client.write_all(b"x").is_ok() {
            std::thread::sleep(Duration::from_millis(50));
        }
    });
    (server, writer)
}

#[test]
fn a_trickling_client_cannot_extend_the_head_or_drain_deadline() {
    let (mut server, writer) = trickling();
    let started = Instant::now();
    let mut buffer = Vec::new();
    let head = super::read_head(
        &mut server,
        &mut buffer,
        started + Duration::from_millis(300),
    );
    assert_eq!(head, Err(400));
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );

    let started = Instant::now();
    super::drain(&server, started + Duration::from_millis(300));
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
    server.shutdown(Shutdown::Both).unwrap();
    drop(server);
    writer.join().unwrap();
}

fn free_port() -> u16 {
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn gateway() -> (Arc<Gateway>, u16) {
    let gateway = Arc::new(Gateway::default());
    let port = free_port();
    gateway.listen(port).unwrap();
    (gateway, port)
}

fn send(port: u16, route: &str, extra: &str) -> TcpStream {
    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    write!(
        stream,
        "GET /path HTTP/1.1\r\nHost: {route}:{port}\r\n{extra}\r\n"
    )
    .unwrap();
    stream
}

fn response(port: u16, route: &str) -> String {
    let mut stream = send(port, route, "");
    let mut text = String::new();
    stream.read_to_string(&mut text).unwrap();
    text
}

/// Serves one connection: records its request head, then runs `reply`.
fn upstream(reply: impl FnOnce(TcpStream) + Send + 'static) -> (u16, mpsc::Receiver<String>) {
    serve_one(TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap(), reply)
}

fn serve_one(
    listener: TcpListener,
    reply: impl FnOnce(TcpStream) + Send + 'static,
) -> (u16, mpsc::Receiver<String>) {
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut head = Vec::new();
        let mut byte = [0];
        while !head.ends_with(b"\r\n\r\n") {
            stream.read_exact(&mut byte).unwrap();
            head.push(byte[0]);
        }
        let _ = tx.send(String::from_utf8(head).unwrap());
        reply(stream);
    });
    (port, rx)
}

#[test]
fn gateway_forwards_an_ipv6_loopback_route_without_trying_ipv4() {
    let (gateway, port) = gateway();
    let workspace = "0123456789abcdef0123456789abcdef";
    let web = host("web", workspace);
    let listener = TcpListener::bind((std::net::Ipv6Addr::LOCALHOST, 0)).unwrap();
    let (upstream, _) = serve_one(listener, |mut stream| {
        stream.write_all(b"HTTP/1.1 200 OK\r\n\r\nipv6").unwrap();
    });
    gateway
        .publish(
            &web,
            workspace,
            "g1",
            super::worker::Upstream::new(upstream, true),
        )
        .unwrap();
    assert!(response(port, &web).ends_with("ipv6"));
    assert_eq!(
        gateway.snapshot().unwrap().routes[0]
            .upstream
            .unwrap()
            .address()
            .to_string(),
        format!("[::1]:{upstream}")
    );
    gateway.close().unwrap();
}

#[test]
fn unknown_unready_and_dead_upstreams_answer_explicitly_without_fallback() {
    let (gateway, port) = gateway();
    let workspace = "0123456789abcdef0123456789abcdef";
    let web = host("web", workspace);
    assert_eq!(web, "web.s0123456789ab.localhost");
    let (neighbor, _) = upstream(|mut s| s.write_all(b"HTTP/1.1 200 OK\r\n\r\nneighbor").unwrap());
    gateway
        .publish(
            &host("web", "fedcba9876543210fedcba9876543210"),
            "fedcba9876543210fedcba9876543210",
            "other",
            neighbor,
        )
        .unwrap();
    assert!(response(port, &web).starts_with("HTTP/1.1 404 Not Found"));
    gateway.reserve(&web, workspace, "g1").unwrap();
    assert!(response(port, &web).contains("route_unavailable"));
    gateway.publish(&web, workspace, "g1", free_port()).unwrap();
    let dead = response(port, &web);
    assert!(
        dead.starts_with("HTTP/1.1 502") && dead.contains("upstream_unreachable"),
        "{dead}"
    );
    assert!(response(port, "web.localhost").contains("route_unknown"));
    let mut large = send(
        port,
        &web,
        &format!("X-Large: {}\r\n", "a".repeat(70 * 1024)),
    );
    let mut text = String::new();
    large.read_to_string(&mut text).unwrap();
    assert!(text.starts_with("HTTP/1.1 431"), "{text}");
    let mut invalid = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
    invalid.write_all(b"BROKEN\r\n\r\n").unwrap();
    let mut text = String::new();
    invalid.read_to_string(&mut text).unwrap();
    assert!(text.starts_with("HTTP/1.1 400"), "{text}");
    assert_eq!(gateway.status(Some(port)).unwrap()["published"], 2);
    gateway.close().unwrap();
}

#[test]
fn replacement_generations_survive_stale_withdrawal_and_collisions_refuse() {
    let (gateway, port) = gateway();
    let workspace = "0123456789abcdef0123456789abcdef";
    let web = host("web", workspace);
    let (first, heads) = upstream(|mut s| s.write_all(b"HTTP/1.1 200 OK\r\n\r\nfirst").unwrap());
    gateway.publish(&web, workspace, "g1", first).unwrap();
    assert!(gateway.live(&web, "g1"));
    let reply = response(port, &web);
    assert!(reply.ends_with("first"), "{reply}");
    let head = heads.recv().unwrap();
    assert!(head.contains("Connection: close\r\n") && head.contains("X-Forwarded-Proto: http"));
    let (second, _) = upstream(|mut s| s.write_all(b"HTTP/1.1 200 OK\r\n\r\nsecond").unwrap());
    gateway.publish(&web, workspace, "g2", second).unwrap();
    gateway.withdraw("g1").unwrap();
    gateway.suspend(&web, "g1").unwrap();
    assert!(!gateway.live(&web, "g1") && gateway.live(&web, "g2"));
    assert!(response(port, &web).ends_with("second"));
    let collision = gateway
        .publish(&web, "fedcba9876543210fedcba9876543210", "g3", second)
        .unwrap_err();
    assert_eq!(collision.code, "route_collision");
    gateway.withdraw("g2").unwrap();
    assert!(response(port, &web).contains("route_unknown"));
}

#[test]
fn workspace_mcp_generation_fence_refuses_stale_dispatch_and_strips_the_header() {
    use crate::integrations::{
        agent_config::catalog::{Client, ToolReply},
        workspace_mcp::{GatewayRoute, RouteEndpoint},
    };
    use serde_json::json;

    let (gateway, port) = gateway();
    let workspace = "0123456789abcdef0123456789abcdef";
    let current = "fedcba9876543210fedcba9876543210";
    let web = host("web", workspace);
    let message = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"inspect"}});
    let body_len = message.to_string().len();
    let (upstream, heads) = upstream(move |mut stream| {
        stream.read_exact(&mut vec![0; body_len]).unwrap();
        // An upstream call can return a gateway-shaped error after doing work.
        stream.write_all(b"HTTP/1.1 503 Service Unavailable\r\nX-Hub-Gateway: route_unavailable\r\nContent-Length: 7\r\n\r\ncurrent").unwrap();
    });
    gateway
        .publish(&web, workspace, workspace, upstream)
        .unwrap();
    let client = |generation: &str| {
        Client::workspace(&RouteEndpoint {
            url: url::Url::parse(&format!("http://{web}:{port}/mcp")).unwrap(),
            gateway: Some(GatewayRoute {
                generation: Some(generation.into()),
                dispatch_refusal: true,
            }),
        })
    };
    let mut stale = client(workspace);
    gateway.publish(&web, workspace, current, upstream).unwrap();
    let request = |generation| {
        let mut stream = send(
            port,
            &web,
            &format!(
                "X-Hub-Route-Generation: {generation}\r\nX-Hub-Route-Dispatch: {workspace}\r\n"
            ),
        );
        let mut reply = String::new();
        stream.read_to_string(&mut reply).unwrap();
        reply
    };
    let refusal = request(workspace);
    assert!(refusal.contains("route_unavailable"));
    assert!(refusal.contains(&format!("x-hub-route-dispatch: {workspace}")));
    assert!(matches!(
        stale.call_tool(message.clone()).unwrap(),
        ToolReply::NotDispatched
    ));
    assert!(heads.try_recv().is_err());
    let error = client(current)
        .call_tool(message)
        .err()
        .expect("upstream error");
    assert!(error.to_string().contains("HTTP 503"));
    let head = heads.recv().unwrap().to_ascii_lowercase();
    assert!(!head.contains("x-hub-route-generation"));
    assert!(!head.contains("x-hub-route-dispatch"));
}

#[cfg(target_os = "macos")]
#[test]
fn gateway_live_reports_the_same_ownership_refusal_as_forwarding() {
    use crate::execution::process::model::Native;
    use serde_json::json;

    let (gateway, port) = gateway();
    let workspace = "0123456789abcdef0123456789abcdef";
    let web = host("web", workspace);
    let (upstream, _) = upstream(|mut stream| {
        stream.write_all(b"HTTP/1.1 200 OK\r\n\r\nready").unwrap();
    });
    gateway.publish(&web, workspace, "g1", upstream).unwrap();
    let departed = Native {
        pid: std::process::id(),
        birth_seconds: 0,
        birth_micros: 0,
    };
    gateway
        .command(json!({"action":"check_endpoints","guards":{(&web):departed}}))
        .unwrap();
    assert!(response(port, &web).contains("route_unavailable"));
    assert!(!gateway.live(&web, "g1"));

    gateway
        .command(json!({"action":"check_endpoints","guards":{}}))
        .unwrap();
    assert!(gateway.live(&web, "g1"));
    assert!(response(port, &web).ends_with("ready"));
    gateway.close().unwrap();
}

#[test]
fn streaming_and_upgraded_connections_are_spliced_and_end_on_suspension() {
    let (gateway, port) = gateway();
    let workspace = "0123456789abcdef0123456789abcdef";
    let web = host("web", workspace);
    let (release, released) = mpsc::channel::<()>();
    let (stream_port, _) = upstream(move |mut s| {
        s.write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nfirst\r\n")
            .unwrap();
        released.recv().unwrap();
        s.write_all(b"6\r\nsecond\r\n0\r\n\r\n").unwrap();
    });
    gateway.publish(&web, workspace, "g1", stream_port).unwrap();
    let mut client = send(port, &web, "");
    let mut received = Vec::new();
    let mut chunk = [0; 256];
    while !String::from_utf8_lossy(&received).contains("first") {
        let read = client.read(&mut chunk).unwrap();
        assert_ne!(read, 0, "stream ended before its first chunk");
        received.extend_from_slice(&chunk[..read]);
    }
    release.send(()).unwrap();
    client.read_to_end(&mut received).unwrap();
    assert!(String::from_utf8_lossy(&received).ends_with("second\r\n0\r\n\r\n"));

    let (echo, heads) = upstream(|mut s| {
        s.write_all(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n").unwrap();
        let mut buffer = [0; 64];
        while let Ok(read) = s.read(&mut buffer) {
            if read == 0 || s.write_all(&buffer[..read]).is_err() {
                break;
            }
        }
    });
    gateway.publish(&web, workspace, "g1", echo).unwrap();
    let mut socket = send(port, &web, "Connection: Upgrade\r\nUpgrade: websocket\r\n");
    let mut head = Vec::new();
    let mut byte = [0];
    while !head.ends_with(b"\r\n\r\n") {
        socket.read_exact(&mut byte).unwrap();
        head.push(byte[0]);
    }
    assert!(String::from_utf8_lossy(&head).starts_with("HTTP/1.1 101"));
    assert!(heads.recv().unwrap().contains("Connection: Upgrade"));
    socket.write_all(b"ping").unwrap();
    let mut echoed = [0; 4];
    socket.read_exact(&mut echoed).unwrap();
    assert_eq!(&echoed, b"ping");
    gateway.suspend(&web, "g1").unwrap();
    let mut rest = Vec::new();
    assert_eq!(socket.read_to_end(&mut rest).unwrap(), 0);
    let _ = socket.shutdown(Shutdown::Both);
    assert!(response(port, &web).contains("route_unavailable"));
}

#[test]
fn occupied_ports_are_never_replaced_and_closed_listeners_release_their_port() {
    let occupant = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let taken = occupant.local_addr().unwrap().port();
    let gateway = Arc::new(Gateway::default());
    let refused = gateway.listen(taken).unwrap_err();
    assert_eq!(refused.code, "gateway_port_occupied");
    assert_eq!(
        gateway.status(Some(taken)).unwrap()["error"]["code"],
        "gateway_port_occupied"
    );
    let _client = TcpStream::connect((Ipv4Addr::LOCALHOST, taken)).unwrap();
    assert!(occupant.accept().is_ok());
    let port = free_port();
    gateway.listen(port).unwrap();
    gateway.listen(port).unwrap();
    assert_eq!(gateway.listening_port(), Some(port));
    assert!(gateway.status(None).unwrap()["error"].is_null());
    let moved = free_port();
    gateway.listen(moved).unwrap();
    TcpListener::bind((Ipv4Addr::LOCALHOST, port)).unwrap();
    gateway.close().unwrap();
    assert_eq!(gateway.listening_port(), None);
    TcpListener::bind((Ipv4Addr::LOCALHOST, moved)).unwrap();
}
