//! A live workspace route and stdio server both follow the checkout's runtime.

use super::{Harness, PortLease, Response, WAIT, command_result, reserve_port, send};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use std::{
    cell::Cell,
    ffi::OsStr,
    fs,
    io::{BufRead as _, BufReader, Write as _},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

const FIXTURE_GRACE_MS: u64 = 1_500;

#[test]
fn workspace_mcp_probes_a_transparent_route_for_private_permission_evidence() {
    let fixture = Fixture::with_app(
        None,
        include_str!("../../fixtures/routing/workspace-mcp.mjs"),
    );
    let checkout = fixture.project.with_file_name("first checkout");
    let other = fixture.project.with_file_name("second checkout");
    fs::write(other.join("catalog-changed"), "").unwrap();
    let (_, fallback_port) = fixture.endpoint(&other);
    let home = fixture.harness.dir.join("catalog-home");
    fs::create_dir(&home).unwrap();
    fs::create_dir_all(checkout.join(".hub/mcp")).unwrap();
    fs::write(checkout.join(".hub/config.yml"), "schema_version: 1\n").unwrap();
    fs::write(
        checkout.join(".hub/mcp/acme-local.yml"),
        format!("schema_version: 1\nconnection:\n  transport: http\n  url: {{owner: hub, route: web, path: /mcp, fallback_url: 'http://127.0.0.1:{fallback_port}/mcp'}}\npermissions:\n  tools: {{inspect: allow}}\n"),
    )
    .unwrap();
    let preview = || {
        fixture.call(
            &checkout,
            &[
                "setup",
                "--agent",
                "claude",
                "--server",
                "acme-local",
                "--dry-run",
                "--details",
            ],
        )
    };
    // The definition's Allow is published with or without the evidence.
    let allows = |review: &Value| {
        review["entries"].as_array().unwrap().iter().any(|entry| {
            entry["destination"] == ".claude/settings.local.json"
                && entry["alias"] == "mcp__acme-local__inspect"
        })
    };
    let before = preview();
    assert!(allows(&before), "{before}");
    fixture.probe_catalog(&checkout, &home);
    let catalog = fixture.call(&checkout, &["mcp", "catalog", "show", "acme-local"]);
    assert_eq!(catalog["evidence"], "recorded", "{catalog}");
    assert_eq!(catalog["items"], json!(["inspect", "whoami"]), "{catalog}");
    let (_, port) = fixture.endpoint(&checkout);
    assert_eq!(
        send("127.0.0.1", port, "GET", "/sessions", &[], b"").text(),
        "0"
    );
    let after = preview();
    assert!(allows(&after), "{after}");
    assert!(!checkout.join(".hub/mcp/acme-local.catalog.json").exists());
    assert!(!checkout.join(".mcp.json").exists());
    assert!(!checkout.join("calls").exists());
}

#[test]
fn workspace_mcp_probes_root_fallback_for_private_permission_evidence() {
    let fixture = Fixture::with_app(
        None,
        include_str!("../../fixtures/routing/workspace-mcp.mjs"),
    );
    let checkout = &fixture.project;
    let other = checkout.with_file_name("second checkout");
    fs::write(other.join("catalog-changed"), "").unwrap();
    let home = fixture.harness.dir.join("catalog-home");
    fs::create_dir(&home).unwrap();
    let fallback = format!("http://fallback.localhost:{}/mcp", fixture.fallback_port);
    fs::write(
        checkout.join(".hub/mcp/acme-local.yml"),
        format!("schema_version: 1\nconnection:\n  transport: http\n  url: {{owner: hub, route: web, path: /gateway-only, fallback_url: '{fallback}'}}\n"),
    )
    .unwrap();
    let output = fixture.confirm_catalog_probe(checkout, &home);
    assert!(
        output.contains(&format!("Contact the root checkout fallback {fallback}")),
        "{output}"
    );
    assert!(
        output.contains("The configured workspace route is web at /gateway-only."),
        "{output}"
    );
    let catalog = fixture.call(checkout, &["mcp", "catalog", "show", "acme-local"]);
    assert_eq!(catalog["evidence"], "recorded", "{catalog}");
    assert_eq!(catalog["items"], json!(["renamed", "whoami"]), "{catalog}");
    assert!(!checkout.join(".hub/mcp/acme-local.catalog.json").exists());
}

#[test]
fn workspace_mcp_discovers_offline_and_recovers_without_a_new_agent_session() {
    let fixture = Fixture::with_app(
        None,
        include_str!("../../fixtures/routing/workspace-mcp.mjs"),
    );
    let first = fixture.project.with_file_name("first checkout");
    let second = fixture.project.with_file_name("second checkout");
    let (home, _) = fixture.add_catalog(&first, &["--path", "/mcp", "--yes"]);
    let catalog = first.join(".hub/mcp/acme-local.catalog.json");
    let captured = fs::read(&catalog).unwrap();
    fixture.probe_catalog(&first, &home);
    assert_eq!(captured, fs::read(&catalog).unwrap());
    let url = catalog_url(&first);
    assert_eq!(url.port(), Some(fixture.harness.port));
    assert!(!url.as_str().contains(first.to_str().unwrap()));
    fs::create_dir_all(second.join(".hub/mcp")).unwrap();
    for path in [
        ".hub/mcp/acme-local.yml",
        ".hub/mcp/acme-local.catalog.json",
    ] {
        fs::copy(first.join(path), second.join(path)).unwrap();
    }
    let second_id = fixture.endpoint(&second).0;
    fixture.stop(&second);
    let client = CatalogClient::new(&fixture, url, &second);
    let initialize = client.initialize();
    assert!(
        initialize.json()["result"]["capabilities"]["tools"]["listChanged"] == true,
        "{}",
        initialize.text()
    );
    let session = initialize.header("Mcp-Session-Id").unwrap();
    let list = client
        .post(Some(session), 1, "tools/list", &json!({}))
        .json();
    assert_eq!(list["result"]["tools"][0]["name"], "inspect");
    assert_eq!(
        list["result"]["tools"][1]["inputSchema"],
        json!({"type":"object"})
    );
    let run = |name| client.call(session, name);
    let offline = run("whoami");
    assert_eq!(offline["result"]["isError"], true, "{offline}");
    assert!(
        offline["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("hub process run web -w 'project#second' --detach"),
        "{offline}"
    );
    assert!(!first.join("calls").exists());

    fixture.start(&second);
    assert_eq!(run("whoami")["result"]["content"][0]["text"], second_id);
    fs::write(second.join("expire-session"), "").unwrap();
    assert_eq!(run("whoami")["result"]["content"][0]["text"], second_id);
    fixture.stop(&second);
    fixture.start(&second);
    assert_eq!(run("whoami")["result"]["content"][0]["text"], second_id);
    assert_eq!(
        fs::read_to_string(second.join("calls")).unwrap(),
        "whoami\nwhoami\nwhoami\n"
    );

    fixture.stop(&second);
    fs::write(second.join("catalog-changed"), "").unwrap();
    fixture.start(&second);
    client.listen_for_change(session);
    let list = client
        .post(Some(session), 1, "tools/list", &json!({}))
        .json();
    assert_eq!(list["result"]["tools"][0]["name"], "renamed");
    assert_eq!(run("renamed")["result"]["isError"], true);
    assert_eq!(
        fs::read_to_string(second.join("calls")).unwrap(),
        "whoami\nwhoami\nwhoami\n"
    );
    assert_eq!(
        fs::read(second.join(".hub/mcp/acme-local.catalog.json")).unwrap(),
        captured
    );
    let (_, port) = fixture.endpoint(&second);
    let sessions = || send("127.0.0.1", port, "GET", "/sessions", &[], b"").text();
    for _ in 0..3 {
        fs::write(second.join("notify-change"), "").unwrap();
        assert_eq!(run("whoami")["result"]["content"][0]["text"], second_id);
        assert_eq!(
            sessions(),
            "1",
            "refresh should leave only the current session"
        );
    }
    assert_eq!(client.delete(session).status, 200);
    assert_eq!(sessions(), "0");
}

fn catalog_url(checkout: &Path) -> url::Url {
    let native: Value =
        serde_json::from_slice(&fs::read(checkout.join(".mcp.json")).unwrap()).unwrap();
    let entry = &native["mcpServers"]["acme-local"];
    assert!(
        entry["headersHelper"]
            .as_str()
            .unwrap()
            .contains(" --catalog")
    );
    url::Url::parse(entry["url"].as_str().unwrap()).unwrap()
}

struct CatalogClient {
    host: String,
    port: u16,
    url: url::Url,
    binding: String,
}

impl CatalogClient {
    fn new(fixture: &Fixture, url: url::Url, checkout: &Path) -> Self {
        Self {
            host: fixture.harness.host(),
            port: fixture.harness.port,
            url,
            binding: fixture.headers_binding(checkout, &["--catalog"]),
        }
    }

    fn initialize(&self) -> Response {
        self.post(None, 1, "initialize", &json!({"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"acme-test","version":"1"}}))
    }

    fn call(&self, session: &str, name: &str) -> Value {
        self.post(
            Some(session),
            1,
            "tools/call",
            &json!({"name":name,"arguments":{}}),
        )
        .json()
    }

    fn post(&self, session: Option<&str>, id: u64, method: &str, params: &Value) -> Response {
        let mut headers = vec![
            ("X-Hub-Workspace-Mcp", self.binding.as_str()),
            ("Content-Type", "application/json"),
        ];
        if let Some(session) = session {
            headers.push(("Mcp-Session-Id", session));
        }
        let message = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
        send(
            &self.host,
            self.port,
            "POST",
            self.url.path(),
            &headers,
            message.to_string().as_bytes(),
        )
    }

    fn delete(&self, session: &str) -> Response {
        send(
            &self.host,
            self.port,
            "DELETE",
            self.url.path(),
            &[
                ("X-Hub-Workspace-Mcp", &self.binding),
                ("Mcp-Session-Id", session),
            ],
            b"",
        )
    }

    fn listen_for_change(&self, session: &str) {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        stream.set_read_timeout(Some(WAIT)).unwrap();
        write!(stream, "GET {} HTTP/1.1\r\nHost: {}\r\nAccept: text/event-stream\r\nX-Hub-Workspace-Mcp: {}\r\nMcp-Session-Id: {session}\r\n\r\n", self.url.path(), self.host, self.binding).unwrap();
        let deadline = Instant::now() + WAIT;
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        while Instant::now() < deadline {
            line.clear();
            assert_ne!(reader.read_line(&mut line).unwrap(), 0);
            if line.contains("notifications/tools/list_changed") {
                return;
            }
        }
        panic!("workspace catalog did not emit a change notification");
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "One native entry exercises startup, drift, and withdrawal"
)]
fn workspace_mcp_add_can_start_for_capture_and_first_calls_share_startup() {
    let fixture = Fixture::with_app(
        None,
        include_str!("../../fixtures/routing/workspace-mcp.mjs"),
    );
    let workspace = fixture.project.with_file_name("first checkout");
    fixture.stop(&workspace);
    let (home, output) = fixture.add_catalog(&workspace, &["--start", "--start-on-call"]);
    assert!(
        output.contains("Hub may start web and its dependencies"),
        "{output}"
    );
    let definition = workspace.join(".hub/mcp/acme-local.yml");
    let mut configured = fs::read_to_string(&definition).unwrap();
    configured.push_str("\npermissions:\n  default: allow\n");
    fs::write(&definition, &configured).unwrap();
    fixture.probe_catalog(&workspace, &home);
    let (status, output) = crate::setup::confirm_path_in_terminal_with(
        &workspace,
        &home,
        "\\x1b[B\\r",
        &["setup", "--server", "acme-local", "--agent", "claude"],
        "Set up these agents?",
        |command| fixture.harness.configure(command),
    );
    assert_eq!(status, 0, "{output}");
    let workspace_id = fixture.endpoint(&workspace).0;
    let url = catalog_url(&workspace);
    fixture.stop(&workspace);
    let starts = workspace.join("starts");
    assert_eq!(fs::read_to_string(&starts).unwrap().lines().count(), 2);
    let client = CatalogClient::new(&fixture, url, &workspace);
    let initialized = client.initialize();
    let session = initialized.header("Mcp-Session-Id").unwrap();
    assert_eq!(
        client
            .post(Some(session), 2, "tools/list", &json!({}))
            .json()["result"]["tools"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(fs::read_to_string(&starts).unwrap().lines().count(), 2);
    let invoke = |id| {
        client
            .post(
                Some(session),
                id,
                "tools/call",
                &json!({"name":"whoami","arguments":{}}),
            )
            .json()
    };
    let config = workspace.join("hub.yml");
    let original = fs::read_to_string(&config).unwrap();
    fs::write(
        &config,
        format!("{original}\n# changed startup configuration\n"),
    )
    .unwrap();
    let changed = invoke(3);
    assert!(
        changed["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("startup configuration changed"),
        "{changed}"
    );
    assert_eq!(fs::read_to_string(&starts).unwrap().lines().count(), 2);
    fs::write(config, original).unwrap();
    let (first, second) = thread::scope(|scope| {
        let first = scope.spawn(|| invoke(3));
        let second = scope.spawn(|| invoke(4));
        (first.join().unwrap(), second.join().unwrap())
    });
    for reply in [first, second] {
        assert_eq!(
            reply["result"]["content"][0]["text"], workspace_id,
            "{reply}"
        );
    }
    assert_eq!(fs::read_to_string(&starts).unwrap().lines().count(), 3);
    fs::write(workspace.join("catalog-changed"), "").unwrap();
    let paused = invoke(5);
    assert!(
        paused["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("approvals for acme-local are paused"),
        "{paused}"
    );
    assert_eq!(
        fs::read_to_string(workspace.join("calls")).unwrap(),
        "whoami\nwhoami\n"
    );
    assert_eq!(
        fs::read_dir(workspace.join(".hub/local/agent-config/catalog-drift"))
            .unwrap()
            .count(),
        1
    );

    fs::write(
        definition,
        configured.replace("default: allow", "default: ask"),
    )
    .unwrap();
    let (status, output) = crate::setup::confirm_path_in_terminal_with(
        &workspace,
        &home,
        "\\x1b[B\\r",
        &["setup", "--server", "acme-local", "--agent", "claude"],
        "Set up these agents?",
        |command| fixture.harness.configure(command),
    );
    assert_eq!(status, 0, "{output}");
    let current = catalog_url(&workspace);
    assert_ne!(client.url, current);
    let stale = client.initialize();
    assert!(stale.header("Mcp-Session-Id").is_none());
    assert!(
        stale.json()["error"]["message"]
            .as_str()
            .unwrap()
            .contains("generation is no longer current")
    );
    assert!(
        CatalogClient::new(&fixture, current, &workspace)
            .initialize()
            .header("Mcp-Session-Id")
            .is_some()
    );
}

#[test]
fn workspace_mcp_tracks_http_routes_and_relaunches_stdio_with_the_current_port() {
    let fixture = Fixture::new(None);
    let first = fixture.project.with_file_name("first checkout");
    let second = fixture.project.with_file_name("second checkout");
    let first_binding = fixture.binding(&first);
    let second_binding = fixture.binding(&second);
    let main_binding = fixture.binding(&fixture.project);
    let (first_id, first_port) = fixture.endpoint(&first);
    let (second_id, second_port) = fixture.endpoint(&second);
    assert_ne!(first_port, second_port);

    assert_eq!(fixture.request(&first_binding, "/whoami").text(), first_id);
    assert_eq!(
        fixture.request(&second_binding, "/whoami").text(),
        second_id
    );
    assert_eq!(fixture.request(&main_binding, "/whoami").text(), second_id);
    assert_eq!(
        fixture.request(&first_binding, "/expired-session").status,
        404
    );
    let upstream_headers = fixture.request(&first_binding, "/headers").json();
    assert!(upstream_headers.get("x-hub-workspace-mcp").is_none());

    wait_for_empty_manager_exit();
    assert_eq!(fixture.request(&first_binding, "/whoami").text(), first_id);
    fixture.assert_stdio(&first, first_port);
    fixture.assert_stdio(&fixture.project, 5432);

    fixture.stop(&first);
    let occupied = TcpListener::bind(("127.0.0.1", first_port)).unwrap();
    assert_eq!(fixture.request(&first_binding, "/whoami").status, 503);
    assert_eq!(
        fixture.request(&second_binding, "/whoami").text(),
        second_id
    );
    let unavailable = fixture.stdio(&first);
    assert!(!unavailable.status.success());
    assert_eq!(unavailable.stdout, b"");

    fixture.start(&first);
    let (_, new_port) = fixture.endpoint(&first);
    assert_ne!(new_port, first_port);
    fixture.assert_stdio(&first, new_port);
    assert_eq!(fixture.request(&first_binding, "/whoami").text(), first_id);
    drop(occupied);

    fixture.assert_stale_binding(&first, &first_id, &first_binding);
    fixture.assert_trace();
}

#[test]
#[ignore = "requires HUB_TEST_HANDOVER_PREDECESSOR pointing to a pre-0.48 debug build with IPC 23"]
fn workspace_mcp_launches_setup_entries_with_a_pre_048_manager() {
    let legacy = PathBuf::from(
        std::env::var_os("HUB_TEST_HANDOVER_PREDECESSOR")
            .expect("set HUB_TEST_HANDOVER_PREDECESSOR to a pre-0.48 Hub debug build with IPC 23"),
    );
    let fixture = Fixture::new(Some(legacy));
    let checkout = fixture.project.with_file_name("first checkout");
    let manager = fixture.call(&checkout, &["manager", "status"]);
    let (workspace_id, port) = fixture.endpoint(&checkout);
    fixture.assert_stdio(&checkout, port);
    assert_eq!(
        fixture
            .request(&fixture.binding(&checkout), "/whoami")
            .text(),
        workspace_id
    );
    assert_eq!(
        fixture.call(&checkout, &["manager", "status"])["manager_id"],
        manager["manager_id"]
    );
}

#[test]
fn workspace_mcp_uses_the_configured_passthrough_port() {
    let mut harness = Harness::new_in(tempfile::tempdir_in("/private/tmp").unwrap().keep());
    let project = harness.dir.join("project");
    harness.workspace_project = Some(project.clone());
    let root = project.to_str().unwrap();
    fs::create_dir_all(project.join(".hub/mcp")).unwrap();
    fs::write(project.join(".hub/config.yml"), "schema_version: 1\n").unwrap();
    fs::write(project.join(".hub/mcp/web.yml"), "schema_version: 1\nconnection: {transport: http, url: {owner: hub, route: web, path: /mcp}}\n").unwrap();
    let setup_args = ["setup", "--agent", "claude", "--agent", "codex"];
    let home = harness.dir.join("home");
    fs::create_dir(&home).unwrap();
    let home = home.canonicalize().unwrap();
    let mut preview = Command::new(&harness.executable);
    preview
        .args(["--project", root])
        .args(setup_args)
        .args(["--dry-run", "--json", "--details"])
        .env("HOME", &home)
        .env("CLAUDE_CONFIG_DIR", home.join(".claude"))
        .env("CODEX_HOME", home.join(".codex"));
    harness.configure(&mut preview);
    let setup = preview.output().unwrap();
    assert!(setup.status.success(), "{setup:?}");
    let plan = command_result(&setup.stdout);
    let entries = plan["entries"].as_array().unwrap();
    assert!(!project.join(".mcp.json").exists());
    assert!(!project.join(".codex/config.toml").exists());

    let (status, output) = crate::setup::confirm_path_in_terminal_with(
        &project,
        &home,
        "\\x1b[B\\r",
        &setup_args,
        "Set up these agents?",
        |command| harness.configure(command),
    );
    assert_eq!(status, 0, "{output}");
    let claude: Value =
        serde_json::from_slice(&fs::read(project.join(".mcp.json")).unwrap()).unwrap();
    let claude = &claude["mcpServers"]["web"];
    let codex = fs::read_to_string(project.join(".codex/config.toml"))
        .unwrap()
        .parse::<toml_edit::DocumentMut>()
        .unwrap();
    let codex = &codex["mcp_servers"]["web"];
    let published_url = claude["url"].as_str().unwrap();
    let published_helper = claude["headersHelper"].as_str().unwrap();
    assert_eq!(codex["url"].as_str(), Some(published_url));
    assert_eq!(
        codex["http_headers_helper"].as_str(),
        Some(published_helper)
    );
    let url = url::Url::parse(published_url).unwrap();
    assert_eq!(url.host_str(), Some("127.0.0.1"));
    assert_eq!(url.port(), Some(harness.port));
    assert!(url.path().starts_with("/workspace-mcp/"));
    assert_eq!(
        published_helper,
        format!("hub mcp workspace-headers --port {}", harness.port)
    );
    for (destination, field) in [
        (".mcp.json", "headersHelper"),
        (".codex/config.toml", "http_headers_helper"),
    ] {
        let reviewed = &entries
            .iter()
            .find(|row| row["destination"] == destination && row["server"] == "web")
            .unwrap()["entry"];
        assert_eq!(reviewed["url"], published_url);
        assert_eq!(reviewed[field], published_helper);
    }

    let mismatched = harness.hub_command(&["--project", root, "mcp", "workspace-headers"]);
    assert!(!mismatched.status.success(), "{mismatched:?}");
    assert!(
        String::from_utf8_lossy(&mismatched.stderr).contains("target port 4850"),
        "{mismatched:?}"
    );
    let mut args = vec!["--project", root];
    args.extend(published_helper.split_whitespace().skip(1));
    let headers = harness.hub_command(&args);
    assert!(headers.status.success(), "{headers:?}");
    let binding: Value = serde_json::from_slice(&headers.stdout).unwrap();
    assert!(binding["x-hub-workspace-mcp"].is_string());
}

struct Fixture {
    harness: Harness,
    project: PathBuf,
    stdio_args: Vec<String>,
    _gateway_port_lease: PortLease,
    fallback_port: u16,
    requests: Cell<u64>,
}

impl Fixture {
    fn new(legacy: Option<PathBuf>) -> Self {
        Self::with_app(legacy, include_str!("../../fixtures/routing/app.mjs"))
    }

    fn with_app(legacy: Option<PathBuf>, app: &str) -> Self {
        let mut harness = Harness::new_in(tempfile::tempdir_in("/private/tmp").unwrap().keep());
        harness.empty_grace_ms = Some(FIXTURE_GRACE_MS);
        harness.trace = Some(harness.dir.join("workspace-mcp-trace.jsonl"));
        let project = harness.dir.join("project");
        let first = harness.dir.join("first checkout");
        let second = harness.dir.join("second checkout");
        let replacement = harness.dir.join("replacement checkout");
        let recipe = json!({"version":2,"services":{"web":{
            "kind":"process","command":["node","app.mjs"],
            "ports":{"WEB_PORT":{"protocol":"tcp"}},
            "ready":{"http":{"url":"http://127.0.0.1:${hub.ports.WEB_PORT}/whoami"}},
            "route":{"port":"WEB_PORT"}
        }}});
        for directory in [&project, &first, &second, &replacement] {
            fs::create_dir_all(directory.join("nested")).unwrap();
            fs::write(directory.join("hub.yml"), recipe.to_string()).unwrap();
            fs::write(directory.join("app.mjs"), app).unwrap();
            fs::write(directory.join("stdio.mjs"), "console.log(JSON.stringify([process.argv[2], process.env.DATABASE_URL, process.cwd()]))").unwrap();
        }
        let stdio_args = publish_stdio(&project, &harness.dir.join("setup-home"));
        harness.workspace_project = Some(project.clone());
        let original = legacy.map(|binary| std::mem::replace(&mut harness.executable, binary));
        let gateway_port_lease = reserve_port();
        let gateway_port = gateway_port_lease.port().to_string();
        let mut fixture = Self {
            harness,
            project,
            stdio_args,
            _gateway_port_lease: gateway_port_lease,
            fallback_port: 0,
            requests: Cell::new(0),
        };
        fixture.attach("first", &first);
        fixture.attach("second", &second);
        fixture.call(
            &fixture.project,
            &["process", "gateway", "enable", "--port", &gateway_port],
        );
        fixture.start(&first);
        fixture.start(&second);
        fixture.fallback_port = fixture.endpoint(&second).1;
        if let Some(original) = original {
            fixture.harness.executable = original;
        }
        fixture
    }

    fn add_catalog(&self, checkout: &Path, options: &[&str]) -> (PathBuf, String) {
        let home = self.harness.dir.join("catalog-home");
        fs::create_dir(&home).unwrap();
        fs::write(checkout.join(".hub/config.yml"), "schema_version: 1\n").unwrap();
        let mut args = vec![
            "mcp",
            "add",
            "acme-local",
            "--route",
            "web",
            "--agent",
            "claude",
        ];
        args.extend_from_slice(options);
        if options.contains(&"--yes") {
            let mut command = Command::new(&self.harness.executable);
            self.harness.configure(&mut command);
            let output = command
                .args(["--json", "--project"])
                .arg(checkout)
                .args(&args)
                .env("HOME", &home)
                .env("CLAUDE_CONFIG_DIR", home.join(".claude"))
                .env("CODEX_HOME", home.join(".codex"))
                .stdin(Stdio::null())
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            assert_eq!(
                command_result(&output.stdout)["workspace_mcp"]["server"],
                "acme-local"
            );
            return (home, String::new());
        }
        let prompts: &[_] = if options.contains(&"--start") {
            &[
                "Start the target to capture acme-local?",
                "Set up these agents?",
            ]
        } else {
            &["Set up these agents?"]
        };
        let (status, output) = crate::setup::confirm_paths_in_terminal_with(
            checkout,
            &home,
            "\\x1b[B\\r",
            &args,
            prompts,
            |command| self.harness.configure(command),
        );
        assert_eq!(status, 0, "{output}");
        (home, output)
    }

    fn probe_catalog(&self, checkout: &Path, home: &Path) {
        let output = self.confirm_catalog_probe(checkout, home);
        assert!(
            output.contains("Contact the current workspace route web at /mcp"),
            "{output}"
        );
    }

    fn confirm_catalog_probe(&self, checkout: &Path, home: &Path) -> String {
        let (status, output) = crate::setup::confirm_path_in_terminal_with(
            checkout,
            home,
            "\\x1b[B\\r",
            &["mcp", "catalog", "probe", "acme-local"],
            "Confirm catalog discovery for the destination shown above.",
            |command| self.harness.configure(command),
        );
        assert_eq!(status, 0, "{output}");
        assert!(
            output.contains(checkout.canonicalize().unwrap().to_str().unwrap()),
            "{output}"
        );
        output
    }

    fn invoke(&self, directory: &Path, args: &[impl AsRef<OsStr>]) -> Output {
        let mut command = Command::new(&self.harness.executable);
        self.harness.configure(&mut command);
        command
            .current_dir(directory)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    fn call(&self, directory: &Path, args: &[&str]) -> Value {
        let mut arguments = vec!["--json"];
        arguments.extend(args);
        let output = self.invoke(directory, &arguments);
        assert!(output.status.success(), "{output:?}");
        command_result(&output.stdout)
    }

    fn attach(&self, name: &str, checkout: &Path) {
        self.call(
            &self.project,
            &["workspace", "attach", name, checkout.to_str().unwrap()],
        );
    }

    fn start(&self, dir: &Path) {
        let mut result = self.call(dir, &["process", "run", "web", "--detach"]);
        let deadline = Instant::now() + WAIT;
        while matches!(
            result["operation"]["phase"].as_str(),
            Some("accepted" | "effect_pending")
        ) {
            assert!(Instant::now() < deadline, "{result}");
            result = self.call(
                dir,
                &[
                    "operation",
                    "show",
                    result["operation"]["id"].as_str().unwrap(),
                ],
            );
            thread::sleep(Duration::from_millis(40));
        }
        assert_eq!(result["operation"]["phase"], "succeeded", "{result}");
    }

    fn stop(&self, dir: &Path) {
        self.call(dir, &["process", "stop"]);
        let deadline = Instant::now() + WAIT;
        while self.call(dir, &["workspace", "show"])["state"] != "stopped" {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(50));
        }
    }

    fn endpoint(&self, dir: &Path) -> (String, u16) {
        let page = self.call(dir, &["process", "url"]);
        let endpoint = page["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["name"] == "WEB_PORT")
            .unwrap()["endpoint"]
            .as_str()
            .unwrap();
        (
            page["workspace_id"].as_str().unwrap().to_owned(),
            endpoint.rsplit(':').next().unwrap().parse::<u16>().unwrap(),
        )
    }

    fn binding(&self, dir: &Path) -> String {
        self.headers_binding(dir, &[])
    }

    fn headers_binding(&self, dir: &Path, options: &[&str]) -> String {
        let port = self.harness.port.to_string();
        let mut args = vec!["mcp", "workspace-headers", "--port", &port];
        args.extend_from_slice(options);
        let output = self.invoke(&dir.join("nested"), &args);
        assert!(output.status.success(), "{output:?}");
        let json: Value = serde_json::from_slice(&output.stdout).unwrap();
        json["x-hub-workspace-mcp"].as_str().unwrap().to_owned()
    }

    fn request(&self, binding: &str, path: &str) -> Response {
        let route = encode(&json!({
            "owner":"hub","route":"web","path":path,
            "fallback_url":format!("http://127.0.0.1:{}/whoami", self.fallback_port)
        }));
        self.requests.set(self.requests.get() + 1);
        send(
            &self.harness.host(),
            self.harness.port,
            "GET",
            &format!("/workspace-mcp/{route}"),
            &[("X-Hub-Workspace-Mcp", binding)],
            b"",
        )
    }

    fn stdio(&self, dir: &Path) -> Output {
        self.invoke(&dir.join("nested"), &self.stdio_args)
    }

    fn assert_stdio(&self, dir: &Path, port: u16) {
        let result = self.stdio(dir);
        assert!(result.status.success(), "{result:?}");
        assert_eq!(
            serde_json::from_slice::<Value>(&result.stdout).unwrap(),
            json!([
                format!("port={port}"),
                format!("postgresql://127.0.0.1:{port}/acme"),
                dir.canonicalize().unwrap()
            ])
        );
    }

    fn assert_stale_binding(&self, checkout: &Path, id: &str, binding: &str) {
        self.stop(checkout);
        let link = checkout.join(".hub/local/workspace.json");
        let original = fs::read(&link).unwrap();
        let permissions = fs::metadata(&link).unwrap().permissions();
        self.call(
            &self.project,
            &[
                "workspace",
                "remove",
                "-w",
                id,
                "--keep",
                "checkout",
                "--keep",
                "branches",
                "--keep",
                "data",
            ],
        );
        // A retained managed checkout keeps its link. Reproduce that state in the
        // attached-directory fixture after Hub removes its borrowed checkout link.
        fs::write(&link, original).unwrap();
        fs::set_permissions(&link, permissions).unwrap();
        let replacement = self.project.with_file_name("replacement checkout");
        self.attach(id, &replacement);
        self.start(&replacement);
        let (replacement_id, _) = self.endpoint(&replacement);
        assert_eq!(
            self.request(&self.binding(&replacement), "/whoami").text(),
            replacement_id
        );
        let stale = self.request(binding, "/whoami");
        assert_eq!(stale.status, 503);
        assert!(
            stale
                .text()
                .contains("Workspace checkout no longer matches its registration")
        );
    }

    fn assert_trace(&self) {
        self.harness.stop_manager().unwrap();
        let trace = self.harness.trace.as_ref().unwrap();
        let requests = self.requests.get();
        let until = Instant::now() + WAIT;
        let reports = loop {
            let reports: Vec<Value> = fs::read_to_string(trace)
                .unwrap_or_default()
                .lines()
                .filter_map(|line| serde_json::from_str(line).ok())
                .collect();
            if reports.iter().any(|report| {
                report["counts"]["workspace_mcp_checkout_lookups"].as_u64() == Some(requests)
            }) {
                break reports;
            }
            assert!(
                Instant::now() < until,
                "no workspace HTTP trace for {requests} requests"
            );
            thread::sleep(Duration::from_millis(20));
        };
        let proxy = reports
            .iter()
            .find(|report| {
                report["counts"]["workspace_mcp_checkout_lookups"].as_u64() == Some(requests)
            })
            .unwrap();
        // The main checkout's configured fallback bypasses the project manager.
        assert_eq!(
            proxy["counts"]["workspace_mcp_endpoint_requests"],
            requests - 1
        );
        for (phase, calls) in [
            ("mcp.workspace.checkout", requests),
            ("mcp.workspace.endpoints", requests - 1),
        ] {
            assert!(
                proxy["phases"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|entry| entry["phase"] == phase && entry["calls"] == calls),
                "{proxy}"
            );
        }
        assert!(reports.iter().any(|report| report["command"]
            == json!(["mcp", "workspace-launch"])
            && report["counts"]["workspace_mcp_endpoint_requests"] == 1));
    }
}

fn publish_stdio(project: &Path, home: &Path) -> Vec<String> {
    fs::create_dir_all(project.join(".hub/mcp")).unwrap();
    fs::write(
        project.join(".hub/mcp/db.yml"),
        "schema_version: 1
connection:
  transport: stdio
  command: node
  args: [stdio.mjs, {from_hub_port: WEB_PORT, fallback_port: 5432, template: 'port={port}'}]
  env:
    DATABASE_URL: {from_hub_port: WEB_PORT, fallback_port: 5432, template: 'postgresql://127.0.0.1:{port}/acme'}
",
    )
    .unwrap();
    fs::create_dir(home).unwrap();
    let (status, output) = crate::setup::confirm_path_in_terminal(
        project,
        home,
        "\\x1b[B\\r",
        &["setup", "--agent", "claude", "--agent", "codex"],
        "Set up these agents?",
    );
    assert_eq!(status, 0, "{output}");
    let claude: Value =
        serde_json::from_slice(&fs::read(project.join(".mcp.json")).unwrap()).unwrap();
    let entry = &claude["mcpServers"]["db"];
    assert_eq!(entry["command"], "hub");
    let args: Vec<String> = serde_json::from_value(entry["args"].clone()).unwrap();
    assert_eq!(&args[..2], &["mcp", "workspace-launch"]);
    let codex = fs::read_to_string(project.join(".codex/config.toml"))
        .unwrap()
        .parse::<toml_edit::DocumentMut>()
        .unwrap();
    let codex = &codex["mcp_servers"]["db"];
    assert_eq!(codex["command"].as_str(), Some("hub"));
    assert!(
        codex["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|arg| arg.as_str().unwrap())
            .eq(args.iter().map(String::as_str))
    );
    args
}

fn encode(value: &Value) -> String {
    URL_SAFE_NO_PAD.encode(serde_json::to_vec(value).unwrap())
}

fn wait_for_empty_manager_exit() {
    // Its observed exit proves the workspace client has outlived an otherwise
    // idle manager given the same grace period.
    let mut empty = Harness::new();
    empty.empty_grace_ms = Some(FIXTURE_GRACE_MS);
    empty.headers();
    let root =
        canonic_supervisor_kit::endpoint::Root::explicit(empty.user_dir().join("run")).unwrap();
    let until = Instant::now() + WAIT;
    while root.leased().unwrap() {
        assert!(Instant::now() < until, "empty auth manager did not exit");
        thread::sleep(Duration::from_millis(20));
    }
}
