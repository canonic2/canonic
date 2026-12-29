//! Real gateway routes over native workspaces: stable hosts, streaming, upgrades and recovery.

use super::*;
use std::{io::Read, net::TcpStream};

const APP: &str = include_str!("../../../fixtures/routing/app.mjs");

#[test]
fn enabling_the_gateway_without_a_port_reuses_the_projects_saved_port() {
    let mut runtime = Runtime::new(json!({"version":2}));
    let free = port();
    let first = runtime.call(&["process", "gateway", "enable", "--port", &free.to_string()]);
    assert_eq!(first["configured_port"], free);
    // A fresh facade in the next manager must use the durable setting.
    runtime.manager.kill();
    runtime.manager.start();
    let status = runtime.call(&["process", "gateway", "enable"]);
    assert_eq!(status["configured_port"], free);
    assert_eq!(status["listening"], format!("127.0.0.1:{free}"));
    assert_eq!(
        runtime.call(&["process", "gateway", "status"])["configured_port"],
        free
    );
}

#[test]
fn enabling_the_first_gateway_without_a_port_picks_and_saves_one() {
    let runtime = Runtime::new(json!({"version":2}));
    let status = runtime.call(&["process", "gateway", "enable"]);
    let port = status["configured_port"].as_u64().unwrap();
    assert!(port >= 4780);
    assert_eq!(status["listening"], format!("127.0.0.1:{port}"));
    assert_eq!(
        runtime.call(&["process", "gateway", "status"])["configured_port"],
        port
    );
    let refused = raw(
        &runtime.manager.root,
        &json!({"command":"gateway_enable","port":0}),
    );
    assert_eq!(error_code(&refused), "gateway_port");
}

fn recipe() -> Value {
    json!({"version":2,"services":{"web":{
        "kind":"process","command":[node(),"app.mjs"],
        "ports":{"WEB_PORT":{"protocol":"tcp"}},
        "ready":{"http":{"url":"http://127.0.0.1:${hub.ports.WEB_PORT}/whoami"},"timeout_ms":10000},
        "route":{"port":"WEB_PORT"}
    }}})
}

/// Two workspaces, `acme` and `beta`, in one project and its gateway.
pub(super) struct Routed {
    pub(super) runtime: Runtime,
    pub(super) gateway: u16,
}

impl Routed {
    pub(super) fn new() -> Self {
        Self::with(&recipe(), &[("app.mjs", APP)])
    }

    pub(super) fn with(recipe: &Value, files: &[(&str, &str)]) -> Self {
        let runtime = Runtime::new(recipe.clone());
        let beta = runtime
            .manager
            .project
            .parent()
            .unwrap()
            .join("beta checkout");
        fs::create_dir(&beta).unwrap();
        for checkout in [&runtime.manager.checkout, &beta] {
            fs::write(
                checkout.join("hub.yml"),
                serde_json::to_vec(recipe).unwrap(),
            )
            .unwrap();
            for (name, contents) in files {
                fs::write(checkout.join(name), contents).unwrap();
            }
        }
        call(
            &runtime.manager.root,
            &[
                "--project",
                runtime.manager.project.to_str().unwrap(),
                "workspace",
                "attach",
                "beta",
                beta.to_str().unwrap(),
            ],
        );
        let gateway = port();
        let enabled = runtime.call(&[
            "process",
            "gateway",
            "enable",
            "--port",
            &gateway.to_string(),
        ]);
        assert_eq!(enabled["listening"], format!("127.0.0.1:{gateway}"));
        Self { runtime, gateway }
    }

    pub(super) fn start(&self, workspace: &str) -> Value {
        self.start_target(workspace, "web")
    }

    pub(super) fn start_target(&self, workspace: &str, target: &str) -> Value {
        let mut result = self.runtime.call(&[
            "process",
            "run",
            target,
            "--workspace",
            workspace,
            "--detach",
        ]);
        let deadline = Instant::now() + Duration::from_secs(90);
        while matches!(
            result["operation"]["phase"].as_str(),
            Some("accepted" | "effect_pending")
        ) {
            assert!(
                Instant::now() < deadline,
                "startup did not settle: {result}"
            );
            std::thread::sleep(Duration::from_millis(50));
            result = self.runtime.call(&[
                "operation",
                "show",
                result["operation"]["id"].as_str().unwrap(),
            ]);
        }
        assert_eq!(result["operation"]["phase"], "succeeded", "{result}");
        result
    }

    pub(super) fn stop(&self, workspace: &str) -> Value {
        self.runtime.call(&["process", "stop", "-w", workspace]);
        self.stopped(workspace)
    }

    pub(super) fn stopped(&self, workspace: &str) -> Value {
        let deadline = Instant::now() + Duration::from_mins(1);
        loop {
            let status = self.runtime.call(&["workspace", "show", "-w", workspace]);
            if matches!(
                status["state"].as_str(),
                Some("stopped" | "recovery_required")
            ) {
                return status;
            }
            assert!(Instant::now() < deadline, "stop did not settle: {status}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// One complete `process url` page, regrouped by kind and keyed by name.
    pub(super) fn urls(&self, workspace: &str) -> Value {
        let page = self.runtime.call(&["process", "url", "-w", workspace]);
        assert!(page["next_cursor"].is_null(), "{page}");
        let mut routes = serde_json::Map::new();
        let mut ports = serde_json::Map::new();
        for item in page["items"].as_array().expect("url items") {
            let name = item["name"].as_str().expect("item name").to_owned();
            match item["kind"].as_str() {
                Some("route") => routes.insert(name, item["route"].clone()),
                Some("port") => ports.insert(name, item["endpoint"].clone()),
                _ => panic!("unexpected url item {item}"),
            };
        }
        json!({"routes":routes,"ports":ports})
    }

    pub(super) fn host(&self, workspace: &str, service: &str) -> String {
        self.urls(workspace)["routes"][service]["host"]
            .as_str()
            .unwrap()
            .to_owned()
    }
}

pub(super) struct Response {
    pub(super) status: u16,
    pub(super) head: String,
    pub(super) body: Vec<u8>,
}

impl Response {
    pub(super) fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

pub(super) fn request(port: u16, host: &str, path: &str) -> Response {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    // Gateway requests ask for keep-alive to show the gateway closes after one
    // response; direct requests close themselves because upstreams may keep idle
    // connections open indefinitely.
    let connection = if host == "127.0.0.1" {
        "close"
    } else {
        "keep-alive"
    };
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: {host}:{port}\r\nConnection: {connection}\r\n\r\n"
    )
    .unwrap();
    let mut bytes = Vec::new();
    stream.read_to_end(&mut bytes).unwrap();
    let split = bytes
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("complete response head")
        + 4;
    let head = String::from_utf8_lossy(&bytes[..split]).into_owned();
    Response {
        status: head[9..12].parse().unwrap(),
        head,
        body: bytes[split..].to_vec(),
    }
}

pub(super) fn websocket(port: u16, host: &str) -> TcpStream {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    write!(stream, "GET /hmr HTTP/1.1\r\nHost: {host}:{port}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n").unwrap();
    let mut head = Vec::new();
    let mut byte = [0];
    while !head.ends_with(b"\r\n\r\n") {
        stream.read_exact(&mut byte).unwrap();
        head.push(byte[0]);
    }
    assert!(
        head.starts_with(b"HTTP/1.1 101"),
        "{}",
        String::from_utf8_lossy(&head)
    );
    stream
}

pub(super) fn frame(stream: &mut TcpStream) -> std::io::Result<String> {
    let mut header = [0; 2];
    stream.read_exact(&mut header)?;
    assert_eq!(header[0], 0x81, "server text frame");
    let mut payload = vec![0; usize::from(header[1] & 0x7f)];
    stream.read_exact(&mut payload)?;
    Ok(String::from_utf8(payload).unwrap())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "One real project proves retained gateway identity, backpressure, bidirectional bytes, half-close and generation-scoped successor cleanup"
)]
fn handover_gateway_keeps_streams_and_route_authority_through_two_managers() {
    let routed = Routed::new();
    routed.start("acme");
    routed.start("beta");
    let runtime = &routed.runtime;
    let host = routed.host("acme", "web");
    let neighbor = routed.host("beta", "web");
    let before = runtime.status();
    let mut websocket = websocket(routed.gateway, &host);
    let hello = frame(&mut websocket).unwrap();
    let mut beta_socket = self::websocket(routed.gateway, &neighbor);
    let beta_hello = frame(&mut beta_socket).unwrap();

    let mut download = TcpStream::connect(("127.0.0.1", routed.gateway)).unwrap();
    download
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    write!(download, "GET /large HTTP/1.1\r\nHost: {host}\r\n\r\n").unwrap();
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        download.read_exact(&mut byte).unwrap();
        head.push(byte[0]);
    }
    assert!(head.starts_with(b"HTTP/1.1 200"));
    // Do not drain the 32 MiB body: both socket and relay buffers must survive.
    let mut duplex = TcpStream::connect(("127.0.0.1", routed.gateway)).unwrap();
    duplex
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    duplex
        .set_write_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    write!(
        duplex,
        "GET /duplex HTTP/1.1\r\nHost: {host}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n"
    )
    .unwrap();
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        duplex.read_exact(&mut byte).unwrap();
        head.push(byte[0]);
    }
    assert!(head.starts_with(b"HTTP/1.1 101"));
    let payload: Vec<u8> = (0..128 * 1024)
        .map(|n| u8::try_from(n % 256).unwrap())
        .collect();
    let predecessor =
        raw_control(&runtime.manager.root, "details", Value::Null, None)["data"]["manager_id"]
            .clone();
    let mut gateway_id = Value::Null;
    for round in 0..2 {
        let attempt = fresh_id();
        let reply =
            super::handover::prepare(runtime, Path::new(env!("CARGO_BIN_EXE_hub")), &attempt);
        assert!(reply["code"].is_null(), "{reply}");
        super::handover::await_paused(runtime);
        duplex.write_all(&payload).unwrap();
        if round == 0 {
            let mut echoed = vec![0; payload.len()];
            duplex.read_exact(&mut echoed).unwrap();
            assert_eq!(echoed, payload);
        } else {
            duplex.shutdown(std::net::Shutdown::Write).unwrap();
        }
        let update = format!("handover-{round}");
        fs::write(runtime.manager.checkout.join("hmr.txt"), &update).unwrap();
        assert_eq!(frame(&mut websocket).unwrap(), format!("update:{update}"));
        super::handover::await_replacement(runtime, &attempt);
        let status = runtime.call(&["process", "gateway", "status"]);
        assert_eq!(status["listening"], format!("127.0.0.1:{}", routed.gateway));
        let receipt: Value = serde_json::from_slice(
            &fs::read(endpoints(&runtime.manager.root).join("gateway.json")).unwrap(),
        )
        .unwrap();
        if round == 0 {
            gateway_id = receipt["generation"].clone();
        } else {
            assert_eq!(receipt["generation"], gateway_id);
        }
        assert_eq!(
            request(routed.gateway, &neighbor, "/whoami").text(),
            beta_hello.trim_start_matches("hello:")
        );
    }
    let mut body = Vec::new();
    download.read_to_end(&mut body).unwrap();
    assert_eq!(body, vec![b'a'; 32 * 1024 * 1024]);
    fs::write(runtime.manager.checkout.join("duplex-release"), "").unwrap();
    let mut echoed = Vec::new();
    duplex.read_to_end(&mut echoed).unwrap();
    let mut expected = payload;
    expected.extend_from_slice(b"finished");
    assert_eq!(echoed, expected);
    assert_eq!(
        hello.trim_start_matches("hello:"),
        request(routed.gateway, &host, "/whoami").text()
    );
    assert_eq!(
        runtime.status()["runtime"]["services"]["web"]["report"]["application"],
        before["runtime"]["services"]["web"]["report"]["application"]
    );
    let stale = raw_control(
        &runtime.manager.root,
        "drain",
        Value::Null,
        predecessor.as_str(),
    );
    assert_eq!(error_code(&stale), "stale_manager", "{stale}");
    routed.stop("acme");
    let mut rest = Vec::new();
    assert_eq!(websocket.read_to_end(&mut rest).unwrap(), 0);
    assert_eq!(request(routed.gateway, &host, "/whoami").status, 404);
    fs::write(
        runtime
            .manager
            .project
            .parent()
            .unwrap()
            .join("beta checkout/hmr.txt"),
        "still-live",
    )
    .unwrap();
    assert_eq!(frame(&mut beta_socket).unwrap(), "update:still-live");
    routed.stop("beta");
}

/// The first streamed chunk arrives before the application finishes its response.
fn streams_without_buffering(gateway: u16, host: &str, checkout: &Path, runtime: &Runtime) {
    let mut stream = TcpStream::connect(("127.0.0.1", gateway)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    write!(
        stream,
        "GET /stream HTTP/1.1\r\nHost: {host}:{gateway}\r\n\r\n"
    )
    .unwrap();
    let mut received = Vec::new();
    let mut chunk = [0; 512];
    while !String::from_utf8_lossy(&received).contains("first") {
        let read = stream.read(&mut chunk).unwrap();
        assert_ne!(read, 0);
        received.extend_from_slice(&chunk[..read]);
    }
    assert!(!String::from_utf8_lossy(&received).contains("second"));
    fs::write(checkout.join("release"), "").unwrap();
    stream.read_to_end(&mut received).unwrap();
    assert!(String::from_utf8_lossy(&received).contains("second"));
    let large = request(gateway, host, "/large");
    assert_eq!(
        large.body.len(),
        32 * 1024 * 1024,
        "head: {}; runtime: {}",
        large.head,
        runtime.status()
    );
}

#[test]
fn two_workspaces_route_stable_hosts_with_streaming_websockets_and_independent_hmr() {
    let routed = Routed::new();
    let (gateway, acme_checkout) = (routed.gateway, routed.runtime.manager.checkout.clone());
    routed.start("acme");
    routed.start("beta");
    let (acme, beta) = (
        routed.runtime.call(&["workspace", "show", "-w", "acme"]),
        routed.runtime.call(&["workspace", "show", "-w", "beta"]),
    );
    let urls = routed.urls("acme");
    let host = routed.host("acme", "web");
    let other = routed.host("beta", "web");
    let workspace = acme["id"].as_str().unwrap();
    assert_eq!(host, format!("web.s{}.localhost", &workspace[..12]));
    assert_eq!(
        urls["routes"]["web"]["gateway_url"],
        format!("http://{host}:{gateway}/")
    );
    assert_eq!(urls["routes"]["web"]["state"], "published");
    let direct = acme["runtime"]["ports"]["WEB_PORT"]["port"]
        .as_u64()
        .unwrap();
    assert_eq!(
        urls["routes"]["web"]["direct_url"],
        format!("http://127.0.0.1:{direct}/")
    );
    assert_eq!(urls["ports"]["WEB_PORT"], format!("127.0.0.1:{direct}"));

    assert_eq!(request(gateway, &host, "/whoami").text(), workspace);
    assert_eq!(
        request(gateway, &other, "/whoami").text(),
        beta["id"].as_str().unwrap()
    );
    let direct_response = request(u16::try_from(direct).unwrap(), "127.0.0.1", "/whoami");
    assert_eq!(direct_response.text(), workspace);
    let redirect = request(gateway, &host, "/");
    assert_eq!(redirect.status, 302);
    assert!(
        redirect
            .head
            .contains(&format!("location: http://{host}:{gateway}/landing")),
        "{}",
        redirect.head
    );
    let headers: Value = serde_json::from_slice(&request(gateway, &host, "/headers").body).unwrap();
    assert_eq!(headers["connection"], "close");
    assert_eq!(headers["x-forwarded-host"], format!("{host}:{gateway}"));
    assert_eq!(headers["host"], format!("{host}:{gateway}"));
    let unknown = request(gateway, "web.s000000000000.localhost", "/whoami");
    assert_eq!(
        (unknown.status, unknown.text()),
        (404, "hub gateway: route_unknown\n".into())
    );

    streams_without_buffering(gateway, &host, &acme_checkout, &routed.runtime);
    let mut acme_socket = websocket(gateway, &host);
    let mut beta_socket = websocket(gateway, &other);
    assert_eq!(
        frame(&mut acme_socket).unwrap(),
        format!("hello:{workspace}")
    );
    assert!(frame(&mut beta_socket).unwrap().starts_with("hello:"));
    fs::write(acme_checkout.join("hmr.txt"), "edited-a").unwrap();
    assert_eq!(frame(&mut acme_socket).unwrap(), "update:edited-a");
    beta_socket
        .set_read_timeout(Some(Duration::from_millis(700)))
        .unwrap();
    let quiet = frame(&mut beta_socket).unwrap_err();
    assert!(matches!(
        quiet.kind(),
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
    ));

    // Stopping A ends its proxied connections and route; B is untouched.
    // Admission withdraws the route before the generation finishes stopping.
    routed.runtime.call(&["process", "stop", "-w", "acme"]);
    assert_eq!(request(gateway, &host, "/whoami").status, 404);
    let stopped = routed.stopped("acme");
    assert_eq!(stopped["state"], "stopped");
    assert!(
        stopped["instances"]
            .as_array()
            .unwrap()
            .iter()
            .all(|instance| instance["phase"] == "stopped")
    );
    let mut rest = Vec::new();
    assert_eq!(acme_socket.read_to_end(&mut rest).unwrap_or(0), 0);
    assert_eq!(request(gateway, &host, "/whoami").status, 404);
    assert_eq!(
        request(gateway, &other, "/whoami").text(),
        beta["id"].as_str().unwrap()
    );
    let retired_routes = routed.urls("acme");
    assert_eq!(retired_routes["routes"], json!({}));

    // Restart moves the upstream port but keeps the route identity.
    routed.start("acme");
    let restarted = routed.urls("acme");
    assert_eq!(restarted["routes"]["web"]["host"], host);
    assert_ne!(
        restarted["routes"]["web"]["direct_url"],
        urls["routes"]["web"]["direct_url"]
    );
    assert_eq!(request(gateway, &host, "/whoami").text(), workspace);
    routed.stop("acme");
    routed.stop("beta");
}

/// The lease the project's gateway process holds until after it has closed
/// its listener.
fn gateway_lease(root: &Path) -> canonic_supervisor_kit::endpoint::Root {
    canonic_supervisor_kit::endpoint::Root::explicit(endpoints(root).join("g")).unwrap()
}

/// Waits for the project's gateway process to exit.
fn await_gateway_exit(lease: &canonic_supervisor_kit::endpoint::Root) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while lease.leased().unwrap() {
        assert!(
            Instant::now() < deadline,
            "gateway exits after manager loss"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn occupied_gateway_ports_dead_upstreams_and_manager_restart_never_fall_back() {
    let mut routed = Routed::new();
    let occupant = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let taken = occupant.local_addr().unwrap().port();
    let refused = command(&routed.runtime.manager.root)
        .args(["process", "gateway", "enable", "--port", &taken.to_string()])
        .output()
        .unwrap();
    let refused: Value = serde_json::from_slice(&refused.stdout).unwrap();
    assert_eq!(
        refused["error"]["code"], "gateway_port_occupied",
        "{refused}"
    );
    let _probe = TcpStream::connect(("127.0.0.1", taken)).unwrap();
    assert!(occupant.accept().is_ok(), "the occupant keeps its listener");
    let status = routed.runtime.call(&["process", "gateway", "status"]);
    assert_eq!(status["listening"], format!("127.0.0.1:{}", routed.gateway));
    assert_eq!(status["configured_port"], routed.gateway);

    let gateway = routed.gateway;
    routed.start("acme");
    routed.start("beta");
    let host = routed.host("acme", "web");
    assert_eq!(request(gateway, &host, "/whoami").status, 200);

    // A dead upstream becomes unavailable for A; it is never served by B.
    let application = routed.runtime.call(&["workspace", "show", "-w", "acme"])["runtime"]["services"]["web"]["report"]["application"].clone();
    cleanup_native(&application);
    let failed = routed
        .runtime
        .wait(|s| s["state"] == "stopped" && s["executions"][0]["phase"] == "failed");
    assert_eq!(failed["executions"][0]["phase"], "failed");
    let unavailable = request(gateway, &host, "/whoami");
    assert_eq!(
        (unavailable.status, unavailable.text()),
        (404, "hub gateway: route_unknown\n".into())
    );
    assert_eq!(
        routed.urls("acme")["routes"]["web"]["gateway_url"],
        Value::Null
    );
    routed.stop("acme");

    // A restarted manager rebinds the saved port but has no routes from the dead owner.
    let acme = routed.start("acme");
    let generation = acme["execution"]["roots"]["web"].clone();
    // The gateway is its own process and closes its listener once it sees
    // the manager's loss, so the port is only refused after it exits. A
    // held lease first shows the wait observes the live gateway.
    let lease = gateway_lease(&routed.runtime.manager.root);
    assert!(lease.leased().unwrap(), "the live gateway holds its lease");
    routed.runtime.manager.kill();
    await_gateway_exit(&lease);
    let after = routed.runtime.call(&["process", "gateway", "status"]);
    assert_eq!(after["listening"], Value::Null);
    assert_eq!(after["configured_port"], gateway);
    assert_eq!(after["live"], false);
    assert!(TcpStream::connect(("127.0.0.1", gateway)).is_err());
    // The next manager rebinds the gateway and settles the lost owner's
    // generations by itself; their routes are never restored.
    routed.runtime.manager.start();
    for workspace in ["acme", "beta"] {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let current = routed.runtime.call(&["workspace", "show", "-w", workspace]);
            assert_ne!(current["state"], "recovery_required", "{current}");
            assert_ne!(request(gateway, &host, "/whoami").status, 200);
            if current["state"] == "stopped" {
                assert!(
                    current["instances"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .all(|instance| instance["phase"] == "stopped"),
                    "{current}"
                );
                break;
            }
            assert!(Instant::now() < deadline, "{current}");
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    assert_eq!(request(gateway, &host, "/whoami").status, 404);
    let restarted = routed.start("acme");
    assert_ne!(generation, restarted["execution"]["roots"]["web"]);
    assert_eq!(request(gateway, &host, "/whoami").status, 200);
    let disabled = routed.runtime.call(&["process", "gateway", "disable"]);
    assert_eq!(
        (
            disabled["listening"].clone(),
            disabled["configured_port"].clone()
        ),
        (Value::Null, Value::Null)
    );
    assert!(TcpStream::connect(("127.0.0.1", gateway)).is_err());
    assert_eq!(
        routed.urls("acme")["routes"]["web"]["gateway_url"],
        Value::Null
    );
    assert!(routed.urls("acme")["routes"]["web"]["direct_url"].is_string());
    routed.stop("acme");
}

#[test]
fn a_route_stays_available_while_its_service_answers_readiness_late() {
    // While `busy` exists the readiness path never answers; other paths do.
    // `late` counts the readiness requests Hub gave up on.
    let app = "const fs=require('fs');let late=0;require('http').createServer((q,s)=>{if(q.url==='/whoami'&&fs.existsSync('busy')){s.on('close',()=>fs.writeFileSync('late',String(++late)));return;}s.end('ok');}).listen(Number(process.env.WEB_PORT),'127.0.0.1')";
    let mut recipe = recipe();
    recipe["services"]["web"]["command"] = json!([node(), "-e", app]);
    let routed = Routed::with(&recipe, &[]);
    routed.start("acme");
    let host = routed.host("acme", "web");
    let checkout = &routed.runtime.manager.checkout;
    fs::write(checkout.join("busy"), "").unwrap();
    let phase = || {
        routed.runtime.call(&["workspace", "show", "-w", "acme"])["instances"][0]["phase"].clone()
    };
    let deadline = Instant::now() + Duration::from_mins(1);
    let mut served_late = 0;
    loop {
        // The route is suspended just before the phase is published, so a
        // response counts only between two reads that both say ready.
        let before = phase();
        let status = request(routed.gateway, &host, "/").status;
        let late = checkout.join("late").exists();
        let after = phase();
        if after == "degraded" {
            break;
        }
        assert_eq!((&before, &after), (&json!("ready"), &json!("ready")));
        assert_eq!(status, 200);
        served_late += u32::from(late);
        assert!(Instant::now() < deadline, "readiness loss never expired");
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(served_late > 0, "no readiness request ran out of time");
    assert_eq!(request(routed.gateway, &host, "/").status, 503);
    fs::remove_file(checkout.join("busy")).unwrap();
    routed
        .runtime
        .wait(|s| s["instances"][0]["phase"] == "ready");
    assert_eq!(request(routed.gateway, &host, "/").status, 200);
    routed.stop("acme");
}

#[test]
fn routes_withdraw_when_any_dependency_in_their_closure_fails() {
    let api = "require('http').createServer((q,s)=>s.end('api')).listen(Number(process.env.API_PORT),'127.0.0.1')";
    let mut recipe = recipe();
    recipe["services"]["api"] = json!({"kind":"process","command":[node(),"-e",api],
        "ports":{"API_PORT":{"protocol":"tcp"}},
        "ready":{"http":{"url":"http://127.0.0.1:${hub.ports.API_PORT}/"}}});
    recipe["services"]["web"]["depends_on"] = json!({"api":"ready"});
    let routed = Routed::with(&recipe, &[("app.mjs", APP)]);
    routed.start("acme");
    let host = routed.host("acme", "web");
    assert_eq!(request(routed.gateway, &host, "/whoami").status, 200);
    let api = routed.runtime.call(&["workspace", "show", "-w", "acme"])["runtime"]["services"]
        ["api"]["report"]["application"]
        .clone();
    cleanup_native(&api);
    let failed = routed
        .runtime
        .wait(|s| s["state"] == "stopped" && s["executions"][0]["phase"] == "failed");
    assert_eq!(failed["executions"][0]["phase"], "failed");
    assert!(
        failed["instances"]
            .as_array()
            .unwrap()
            .iter()
            .all(|instance| instance["phase"] == "stopped")
    );
    assert_eq!(request(routed.gateway, &host, "/whoami").status, 404);
    routed.stop("acme");
}

const CHROME: &str = "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";

struct Browser(Option<Child>);
impl Drop for Browser {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = nix::sys::signal::kill(
                nix::unistd::Pid::from_raw(i32::try_from(child.id()).unwrap()),
                nix::sys::signal::Signal::SIGTERM,
            );
            let until = Instant::now() + Duration::from_secs(5);
            while child.try_wait().is_ok_and(|status| status.is_none()) && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(10));
            }
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[test]
#[ignore = "requires disposable headless Chrome; run the browser acceptance campaign"]
fn browser_handover_keeps_one_page_websocket_cookie_and_origin_through_two_replacements() {
    let routed = Routed::new();
    routed.start("acme");
    routed.start("beta");
    let runtime = &routed.runtime;
    let host = routed.host("acme", "web");
    let neighbor = routed.host("beta", "web");
    let before = runtime.status();
    let directory = runtime.manager.temp().join("browser");
    fs::create_dir(&directory).unwrap();
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/routing/browser.mjs");
    let mut browser = Browser(Some(
        Command::new(node())
            .arg(script)
            .args([
                CHROME,
                &format!(
                    "http://{host}:{}/?other=http://{neighbor}:{}/echo",
                    routed.gateway, routed.gateway
                ),
                "120000",
            ])
            .arg(&directory)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    ));
    let until = Instant::now() + Duration::from_secs(25);
    while !directory.join("ready.json").exists() {
        assert!(Instant::now() < until, "browser did not load the fixture");
        std::thread::sleep(Duration::from_millis(20));
    }
    for round in 0..2 {
        let attempt = fresh_id();
        let reply =
            super::handover::prepare(runtime, Path::new(env!("CARGO_BIN_EXE_hub")), &attempt);
        assert!(reply["code"].is_null(), "{reply}");
        super::handover::await_paused(runtime);
        fs::write(
            runtime.manager.checkout.join("hmr.txt"),
            format!("browser-{round}"),
        )
        .unwrap();
        super::handover::await_replacement(runtime, &attempt);
    }
    fs::write(directory.join("finish"), "").unwrap();
    let output = browser.0.take().unwrap().wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let page: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(page["opens"], 1);
    assert_ne!(page["closed"], true);
    assert_eq!(page["workspace"], before["id"]);
    assert_eq!(page["after"], before["id"]);
    assert_eq!(page["host"], format!("{host}:{}", routed.gateway));
    assert_eq!(
        page["cookie"],
        format!("acme_workspace={}", before["id"].as_str().unwrap())
    );
    for round in 0..2 {
        assert!(
            page["messages"]
                .as_array()
                .unwrap()
                .contains(&json!(format!("update:browser-{round}"))),
            "{page}"
        );
    }
    assert_eq!(routed.stop("acme")["state"], "stopped");
    assert_eq!(request(routed.gateway, &neighbor, "/whoami").status, 200);
    assert_eq!(routed.stop("beta")["state"], "stopped");
}

/// Opens a URL in a disposable headless Chrome profile and returns the page's result object.
pub(super) fn browse(url: &str) -> Value {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/routing/browser.mjs");
    let output = Command::new(node())
        .arg(script)
        .args([CHROME, url, "45000"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{text}");
    serde_json::from_str(text.trim()).unwrap_or_else(|_| panic!("page result: {text}"))
}

#[test]
#[ignore = "requires Google Chrome; run with the browser campaign"]
fn browser_redirects_cookies_websockets_and_cross_workspace_requests_keep_workspace_origins() {
    let routed = Routed::new();
    routed.start("acme");
    routed.start("beta");
    let gateway = routed.gateway;
    let (acme, beta) = (routed.host("acme", "web"), routed.host("beta", "web"));
    let (acme_id, beta_id) = (
        routed.runtime.call(&["workspace", "show", "-w", "acme"])["id"]
            .as_str()
            .unwrap()
            .to_owned(),
        routed.runtime.call(&["workspace", "show", "-w", "beta"])["id"]
            .as_str()
            .unwrap()
            .to_owned(),
    );
    // The redirect sets a host-only cookie, the landing page opens a WebSocket on
    // its own origin and then requests B's CORS-enabled endpoint with credentials.
    let page = browse(&format!(
        "http://{acme}:{gateway}/?other=http://{beta}:{gateway}/echo"
    ));
    assert_eq!(page["workspace"], acme_id);
    assert_eq!(page["host"], format!("{acme}:{gateway}"));
    assert_eq!(page["cookie"], format!("acme_workspace={acme_id}"));
    assert_eq!(page["hmr"], format!("hello:{acme_id}"));
    assert_eq!(page["other"], format!("{beta_id}:none"));
    let page = browse(&format!("http://{beta}:{gateway}/"));
    assert_eq!(page["cookie"], format!("acme_workspace={beta_id}"));
    assert_eq!(page["hmr"], format!("hello:{beta_id}"));
    routed.stop("acme");
    let stopped = browse(&format!("http://{acme}:{gateway}/landing"));
    assert_eq!(
        stopped["body"].as_str().map(str::trim),
        Some("hub gateway: route_unknown")
    );
    routed.stop("beta");
}
