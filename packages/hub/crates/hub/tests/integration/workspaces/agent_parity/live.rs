//! Explicit macOS acceptance through Hub's local MCP terminal path.

use super::*;
use crate::owned_child::OwnedChild;
use nix::{
    sys::signal::{Signal, killpg},
    unistd::Pid,
};
use rustix::process::{WaitId, WaitIdOptions, waitid};
use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader, Read as _, Write as _},
    net::TcpListener,
    os::unix::process::CommandExt,
    sync::{
        Arc, LazyLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
};

const PROMPT: &str = "Join the word PARITY, an ASCII hyphen, and the word READY. Reply with only that result. Do not use any tools.";
const RESPONSE: &str = "parity-ready";
const CLAUDE_TOKEN: &str = "HUB_AGENT_PARITY_CLAUDE_TOKEN";
const CODEX_KEY: &str = "HUB_AGENT_PARITY_CODEX_KEY";
const TERMINAL_WAIT: Duration = Duration::from_secs(40);
const NATIVE_WAIT: Duration = Duration::from_secs(15);
// Hub passes only recipe-requested values in addition to its baseline.
const LIVE_RECIPE: &str = "version: 2\ninherit_env: [CLAUDE_CODE_OAUTH_TOKEN]\n";

fn setup_claude_trust(project: &Project) {
    let mut client = project.mcp(&project.manager.project);
    let arguments = json!({"agents": KINDS});
    let asked = client.modern(
        "tools/call",
        json!({"name": "setup", "arguments": arguments}),
    );
    let review = &asked["result"];
    assert_eq!(review["resultType"], "input_required", "{review}");
    let accepted = client.modern(
        "tools/call",
        json!({
            "name": "setup",
            "arguments": arguments,
            "requestState": review["requestState"],
            "inputResponses": {"confirmation": {"action": "accept"}}
        }),
    );
    let reply = &accepted["result"]["structuredContent"];
    assert_eq!(reply["data"]["applied"], true, "{accepted}");
    assert!(client.close().success());
}

#[test]
#[ignore = "macOS acceptance with explicitly provisioned Claude Code and Codex test credentials"]
fn workspace_agent_tool_parity_real_hosts() {
    let claude_token = credential(CLAUDE_TOKEN);
    let codex_key = credential(CODEX_KEY);
    let project = Project::new(
        std::env::var_os("PATH").expect("PATH to the test host CLIs"),
        LIVE_RECIPE,
    );
    eprintln!(
        "Disposable Hub parity fixture at {}",
        project.manager.temp().display()
    );
    provision(&project, &codex_key);
    project.initialize();
    setup_claude_trust(&project);
    let main = project.manager.project.as_path();
    review_native_hooks(&project, main);
    let checkout = project.create("configured", "configured");
    assert_publication_parity(main, &checkout);

    let mut failures = Vec::new();
    for kind in KINDS {
        if let Err(error) = start_terminal(&project, &checkout, kind, &claude_token) {
            failures.push(format!("{kind} checkout terminal: {error}"));
        }
    }
    for kind in KINDS {
        let listings = [("main", main), ("checkout", checkout.as_path())].map(|(label, path)| {
            listing(&project, path, kind, &claude_token)
                .inspect_err(|error| failures.push(format!("{kind} {label} MCP listing: {error}")))
                .ok()
        });
        if let [Some(baseline), Some(actual)] = listings
            && baseline != actual
        {
            failures.push(format!("{kind}: main and checkout MCP listings differ"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
#[ignore = "requires the installed macOS Codex CLI and a disposable profile"]
fn workspace_codex_hook_review_real_host() {
    codex_hook_review(CodexFixture::Git);
}

#[test]
#[ignore = "requires the installed macOS Codex and Gate CLIs and a disposable profile"]
fn workspace_codex_hook_review_real_gate() {
    codex_hook_review(CodexFixture::Gate);
}

#[test]
#[ignore = "requires the installed macOS Codex and Gate CLIs and a disposable profile"]
fn workspace_codex_hook_review_with_manual_claude_approval_in_main() {
    codex_hook_review(CodexFixture::GateWithManualClaudeApproval);
}

#[test]
#[ignore = "requires the installed macOS Codex CLI and a disposable profile"]
fn workspace_codex_hook_review_uses_the_recipe_profile() {
    let (project, _) = codex_hook_fixture(CodexFixture::Git);
    let checkout = project.create("ready", "configured");
    review_native_hooks(&project, &project.manager.project);
    let default = project.home().join(".codex");
    let selected = project.home().join("reviewed-profile");
    fs::create_dir(&selected).unwrap();
    let mut config = fs::read_to_string(default.join("config.toml"))
        .unwrap()
        .parse::<DocumentMut>()
        .unwrap();
    config["projects"][checkout.canonicalize().unwrap().to_str().unwrap()]["trust_level"] =
        toml_edit::value("trusted");
    fs::write(selected.join("config.toml"), config.to_string()).unwrap();
    fs::copy(default.join("auth.json"), selected.join("auth.json")).unwrap();
    fs::write(
        checkout.join("hub.yml"),
        format!("version: 2\nenv: {{CODEX_HOME: {}}}\n", json!(selected)),
    )
    .unwrap();

    let mut client = project.mcp(&checkout);
    let started = client.call("agent_start", json!({"kind":"codex"}));
    assert_eq!(started["data"]["outcome"], "terminal_started", "{started}");
    let execution = started["data"]["execution"].as_str().unwrap();
    // The launch approves every hook in any profile, so Codex asks nothing.
    let waited = client.call(
        "agent_wait",
        json!({"execution":execution,"states":["attention","idle"],"timeout_ms":20_000}),
    );
    assert_eq!(waited["data"]["state"], "idle", "{waited}");
    let stopped = client.call("process_stop", json!({"execution":execution}));
    assert_eq!(stopped["ok"], true, "{stopped}");
    assert!(client.close().success());
}

struct MockResponsesServer {
    port: u16,
    prompt_received: mpsc::Receiver<()>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl MockResponsesServer {
    fn start(expected_body_fragment: String) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let (received, prompt_received) = mpsc::sync_channel(1);
        let stop = Arc::new(AtomicBool::new(false));
        let server_stop = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            while !server_stop.load(Ordering::Relaxed) {
                let mut stream = match listener.accept() {
                    Ok((stream, _)) => stream,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(20));
                        continue;
                    }
                    Err(_) => break,
                };
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                while let Ok(n) = stream.read(&mut chunk) {
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(headers_end) = memchr::memmem::find(&buf, b"\r\n\r\n") {
                        let headers = String::from_utf8_lossy(&buf[..headers_end]);
                        let content_len = headers
                            .lines()
                            .filter_map(|line| line.split_once(':'))
                            .filter(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                            .find_map(|(_, value)| value.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        if buf.len() >= headers_end + 4 + content_len {
                            break;
                        }
                    }
                }
                if String::from_utf8_lossy(&buf).contains(&expected_body_fragment) {
                    let _ = received.try_send(());
                }
                let _ = stream.write_all(
                    b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
            }
        });
        Self {
            port,
            prompt_received,
            stop,
            handle: Some(handle),
        }
    }
}

impl Drop for MockResponsesServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn write_codex_fixture_profile(project: &Project, port: u16) -> PathBuf {
    let codex = project.home().join(".codex");
    fs::create_dir(&codex).unwrap();
    let root_key = json!(project.manager.project.canonicalize().unwrap());
    fs::write(
        codex.join("config.toml"),
        format!(
            "model = 'fixture-model'\nmodel_provider = 'fixture'\ncli_auth_credentials_store = 'file'\n[model_providers.fixture]\nname = 'Fixture'\nbase_url = 'http://127.0.0.1:{port}/v1'\nwire_api = 'responses'\nrequires_openai_auth = false\n[features]\nplugins = false\nremote_plugin = false\n[projects.{root_key}]\ntrust_level = 'trusted'\n"
        ),
    )
    .unwrap();
    fs::write(
        codex.join("auth.json"),
        r#"{"OPENAI_API_KEY":"fixture-only-key"}"#,
    )
    .unwrap();
    codex
}

#[test]
#[ignore = "requires the installed macOS Codex CLI and a disposable profile"]
fn workspace_codex_terminal_delivers_multiline_prompt_and_observes_osc_7501() {
    let prompt = format!(
        "ACME_MULTILINE_PROMPT_MARKER\n\n{}End of review brief.",
        "Paragraph with multi-line instructions for Codex.\n\n".repeat(40)
    );
    let server = MockResponsesServer::start(serde_json::to_string(&prompt).unwrap());
    let manager = Manager::create(true);
    fs::write(manager.project.join("hub.yml"), "version: 2\n").unwrap();
    let project = Project {
        manager,
        path: std::env::var_os("PATH").expect("PATH to Codex"),
    };
    let codex = write_codex_fixture_profile(&project, server.port);
    project.initialize();
    let checkout = project.manager.project.with_file_name("prompt-delivery");
    let mut creator = project.mcp(&project.manager.project);
    let created = creator.call(
        "workspace_create",
        json!({"name":"prompt-delivery","path":checkout,"from":"HEAD","no_fetch":true}),
    );
    assert_eq!(created["ok"], true, "{created}");
    let created = git::settled(&project.manager, created);
    assert_eq!(
        created["data"]["preparation"]["outcome"], "ready",
        "{created}"
    );
    assert!(
        created["data"]["workspace"]["agent_setup"].is_null(),
        "{created}"
    );
    assert!(creator.close().success());

    let mut client = project.mcp(&checkout);
    let started = client.call("agent_start", json!({"kind":"codex","prompt":prompt}));
    assert_eq!(started["data"]["outcome"], "terminal_started", "{started}");
    assert!(started["data"]["pending_prompt"].is_null(), "{started}");
    let execution = started["data"]["execution"].as_str().unwrap();
    assert!(
        server.prompt_received.recv_timeout(NATIVE_WAIT).is_ok(),
        "Codex did not submit the multi-paragraph prompt to the mock provider"
    );
    let stopped = client.call("process_stop", json!({"execution":execution}));
    assert_eq!(stopped["ok"], true, "{stopped}");

    // An untrusted user hook blocks Codex at startup and Hub surfaces it via OSC 7501.
    fs::write(
        codex.join("hooks.json"),
        r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"/usr/bin/true"}]}]}}"#,
    )
    .unwrap();
    let blocked_start = client.call("agent_start", json!({"kind":"codex","prompt":"hello"}));
    assert_eq!(
        blocked_start["data"]["outcome"], "terminal_started",
        "{blocked_start}"
    );
    let blocked_exec = blocked_start["data"]["execution"].as_str().unwrap();
    let waited = client.call(
        "agent_wait",
        json!({"execution":blocked_exec,"states":["attention"],"timeout_ms":20_000}),
    );
    assert_eq!(waited["data"]["outcome"], "reached", "{waited}");
    assert_eq!(waited["data"]["state"], "attention", "{waited}");
    assert_eq!(
        waited["data"]["milestone"]["type"], "agent.needs_input",
        "{waited}"
    );
    assert_eq!(waited["data"]["milestone"]["kind"], "approval", "{waited}");
    let stopped = client.call("process_stop", json!({"execution":blocked_exec}));
    assert_eq!(stopped["ok"], true, "{stopped}");
    assert!(client.close().success());
}

#[test]
fn workspace_codex_inventory_uses_the_frozen_environment_and_write_guard() {
    let mut project = Project::new("/usr/bin:/bin".into(), "version: 2\n");
    project.install_host_fixtures(["#!/bin/sh\nexit 1\n", "#!/usr/bin/env review-fixture\n"]);
    project.initialize();
    project.setup();
    let checkout = project.create("guarded", "configured");
    let interpreter = checkout.join("review-fixture");
    let outside = project.home().join("outside-the-workspace");
    fs::write(
        &interpreter,
        format!(
            "#!/bin/sh\n/usr/bin/touch inventory-ran\n/usr/bin/touch '{}' 2>/dev/null\nexit 1\n",
            outside.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&interpreter, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(
        checkout.join("hub.yml"),
        format!(
            "version: 2\nenv: {{PATH: {}}}\nsandbox: {{mode: write_guard}}\n",
            json!(format!("{}:/usr/bin:/bin", checkout.display())),
        ),
    )
    .unwrap();

    let output = project
        .command(env!("CARGO_BIN_EXE_hub"))
        .current_dir(&checkout)
        .args([
            "--json",
            "agent",
            "start",
            "codex",
            "--background",
            "--prompt",
            "Review changes",
        ])
        .output()
        .unwrap();
    let cli: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(!output.status.success(), "{cli}");
    assert_eq!(cli["error"]["code"], "agent_hook_review_required", "{cli}");
    assert!(
        cli["error"]["context"]["next"]["command"]
            .as_str()
            .unwrap()
            .contains("codex")
    );
    assert!(
        checkout.join("inventory-ran").exists(),
        "CLI missed the hook inventory"
    );
    fs::remove_file(checkout.join("inventory-ran")).unwrap();

    let mut client = project.mcp(&checkout);
    let refused = client.call("agent_start", json!({"kind":"codex"}));
    assert_eq!(
        refused["error"]["code"], "agent_hook_review_required",
        "{refused}"
    );
    assert!(
        checkout.join("inventory-ran").exists(),
        "inventory did not use the recipe PATH"
    );
    assert!(
        !outside.exists(),
        "inventory wrote outside the workspace write guard"
    );
    let processes = client.call("process_list", json!({}));
    assert_eq!(processes["data"]["items"], json!([]), "{processes}");
    assert!(client.close().success());
}

#[derive(Clone, Copy)]
enum CodexFixture {
    Git,
    Gate,
    GateWithManualClaudeApproval,
}

impl CodexFixture {
    fn gate(self) -> bool {
        !matches!(self, Self::Git)
    }
}

fn codex_hook_fixture(fixture: CodexFixture) -> (Project, PathBuf) {
    let gate = fixture.gate();
    let recipe = if gate {
        "version: 2\ncheckout: {provider: gate}\n"
    } else {
        "version: 2\n"
    };
    let project = if gate {
        gate_fixture(recipe)
    } else {
        Project::new(std::env::var_os("PATH").expect("PATH to Codex"), recipe)
    };
    let main = &project.manager.project;
    let marker = project.home().join("hook-ran");
    let definitions = main.join(format!(".hub/mcp/{SERVER}.yml"));
    let source = fs::read_to_string(&definitions).unwrap();
    let mut source = format!(
        "{source}  - agents: [codex]\n    events: [session_start]\n    command: '/usr/bin/touch {}'\n",
        marker.display()
    );
    if gate {
        source.push_str("  - agents: [codex]\n    events: [post_tool_use, permission_request, user_prompt_submit, stop, session_end]\n    command: /usr/bin/true\n");
    }
    fs::write(&definitions, source).unwrap();
    write_codex_fixture_profile(&project, 9);
    if gate {
        initialize_gate(&project);
    } else {
        project.initialize();
    }
    if matches!(fixture, CodexFixture::GateWithManualClaudeApproval) {
        fs::create_dir(main.join(".claude")).unwrap();
        fs::write(
            main.join(".claude/settings.local.json"),
            json!({"enabledMcpjsonServers":[SERVER]}).to_string(),
        )
        .unwrap();
    }
    project.setup();
    (project, marker)
}

fn gate_fixture(recipe: &str) -> Project {
    let mut project = Project::new(
        std::env::var_os("PATH").expect("PATH to the host CLIs"),
        recipe,
    );
    project.manager.stop();
    let mut launcher = project.command(env!("CARGO_BIN_EXE_hub"));
    launcher.current_dir(&project.manager.project).arg("--json");
    project.manager.start_with_command(launcher, None);
    project
}

fn initialize_gate(project: &Project) {
    let main = &project.manager.project;
    fs::write(
        main.join("gate.yml"),
        "version: 2\nrepositories:\n  fixture:\n    exclude: []\n",
    )
    .unwrap();
    for arguments in [
        &["init"][..],
        &["add", "-r", "fixture", "--all"],
        &["commit", "-r", "fixture", "-m", "Fixture baseline"],
    ] {
        let output = project
            .command("gate")
            .current_dir(main)
            .args(arguments)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{arguments:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

fn codex_hook_checkout(project: &Project, fixture: CodexFixture) -> PathBuf {
    if !fixture.gate() {
        return project.create("ready", "configured");
    }
    let main = &project.manager.project;
    let scoped = matches!(fixture, CodexFixture::GateWithManualClaudeApproval);
    let checkout = project.create_from(
        "ready",
        if scoped {
            "checkout_review_required"
        } else {
            "configured"
        },
        json!({"repo_from":{"fixture":"HEAD"}}),
    );
    if scoped {
        project.setup_at(&checkout);
        assert_publication_parity(main, &checkout);
        let connection_is_owned = |root: &Path| {
            read_json(root, ".hub/local/agent-config/receipts.json")["entries"]
                .as_object()
                .unwrap()
                .values()
                .any(|receipt| receipt["key"] == json!(["enabledMcpjsonServers"]))
        };
        assert!(!connection_is_owned(main));
        assert!(connection_is_owned(&checkout));
    }
    let published = read_json(&checkout, ".codex/hooks.json");
    assert_eq!(published["hooks"].as_object().unwrap().len(), 7);
    checkout
}

fn codex_hook_review(fixture: CodexFixture) {
    let gate = fixture.gate();
    let (project, marker) = codex_hook_fixture(fixture);
    let main = &project.manager.project;
    let checkout = codex_hook_checkout(&project, fixture);
    let request = json!({"kind":"codex","prompt":"Reply with one word."});
    let user_hook_marker = project.home().join("user-hook-ran");
    if gate {
        fs::write(
            project.home().join(".codex/hooks.json"),
            json!({"hooks":{"SessionStart":[{"hooks":[{"type":"command",
                "command":format!("/usr/bin/touch {}", user_hook_marker.display())}]}]}})
            .to_string(),
        )
        .unwrap();
    }

    let mut markers = vec![marker.as_path()];
    if gate {
        markers.push(&user_hook_marker);
    }
    let mut client = project.mcp(&checkout);
    assert_hooks_run(&mut client, &request, &markers);
    if matches!(fixture, CodexFixture::Gate) {
        scoped_setup_runs_every_hook(&project, &markers);
    }
    let relative = ".codex/hooks.json";
    let native = if gate { &checkout } else { main };
    let added_marker = project.home().join("added-hook-ran");
    let mut hooks = read_json(native, relative);
    hooks["hooks"]["SessionStart"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "hooks":[{"type":"command","command":format!("/usr/bin/touch {}", added_marker.display())}]
        }));
    fs::write(native.join(relative), hooks.to_string()).unwrap();
    markers.push(&added_marker);
    assert_hooks_run(&mut client, &request, &markers);
    assert!(client.close().success());
}

/// Codex starts without its hook review, and each marker's hook runs.
fn assert_hooks_run(client: &mut Client, request: &Value, markers: &[&Path]) {
    for marker in markers {
        let _ = fs::remove_file(marker);
    }
    let started = client.call("agent_start", request.clone());
    assert_eq!(started["data"]["outcome"], "terminal_started", "{started}");
    let execution = started["data"]["execution"].as_str().unwrap();
    let deadline = Instant::now() + NATIVE_WAIT;
    let mut cursor = Value::Null;
    let mut output = String::new();
    while !markers.iter().all(|marker| marker.exists()) {
        let mut request = json!({"execution":execution});
        if !cursor.is_null() {
            request["cursor"] = cursor.take();
        }
        let mut page = client.call("agent_terminal_read", request);
        assert_eq!(page["ok"], true, "{page}");
        let page = &mut page["data"];
        output.push_str(page["output"].as_str().unwrap());
        assert!(
            page["closed"] == false
                && Instant::now() < deadline
                && !terminal_text(&output)
                    .to_lowercase()
                    .contains("hooks need review"),
            "Codex startup did not run all expected hooks {markers:?}: {}",
            terminal_text(&output),
        );
        cursor = page["next_cursor"].take();
        std::thread::sleep(Duration::from_millis(25));
    }
    let stopped = client.call("process_stop", json!({"execution":execution}));
    assert_eq!(stopped["ok"], true, "{stopped}");
}

fn scoped_setup_runs_every_hook(project: &Project, markers: &[&Path]) {
    let checkout = project.create_from(
        "scoped",
        "configured",
        json!({"repo_from":{"fixture":"HEAD"}}),
    );
    let hooks = fs::read(checkout.join(".codex/hooks.json")).unwrap();
    fs::write(
        checkout.join(".hub/mcp/checkout-only.yml"),
        "schema_version: 1\nagents: [codex]\nconnection: {transport: stdio, command: /usr/bin/false}\n",
    )
    .unwrap();
    project.setup_at(&checkout);
    assert_eq!(fs::read(checkout.join(".codex/hooks.json")).unwrap(), hooks);

    let mut client = project.mcp(&checkout);
    let request = json!({"kind":"codex","prompt":"Reply with one word."});
    assert_hooks_run(&mut client, &request, markers);
    assert!(client.close().success());
}

/// Seed an exact native approval in the fixture profile after Codex has listed
/// the fixture's hooks. The actual user's Codex profile is never consulted.
fn review_native_hooks(project: &Project, checkout: &Path) {
    let mut child = OwnedChild(
        project
            .command("codex")
            .current_dir(checkout)
            .args(["app-server", "--listen", "stdio://"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let output = child.0.stdout.take().unwrap();
    let (sender, reader) = mpsc::channel();
    let read = std::thread::spawn(move || {
        for line in BufReader::new(output).lines().map_while(Result::ok) {
            if sender
                .send(serde_json::from_str::<Value>(&line).unwrap())
                .is_err()
            {
                break;
            }
        }
    });
    let input = child.0.stdin.as_mut().unwrap();
    writeln!(input, "{}", json!({"id":1,"method":"initialize","params":{"clientInfo":{"name":"hub-test","version":"0.1.0"}}})).unwrap();
    let receive = |id| {
        let deadline = Instant::now() + NATIVE_WAIT;
        loop {
            let reply = reader
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap();
            if reply["id"] == id {
                assert!(reply["error"].is_null(), "{reply}");
                return reply;
            }
        }
    };
    receive(1);
    writeln!(input, "{}", json!({"method":"initialized"})).unwrap();
    writeln!(
        input,
        "{}",
        json!({"id":2,"method":"hooks/list","params":{"cwds":[checkout]}})
    )
    .unwrap();
    let reply = receive(2);
    let hooks = reply["result"]["data"][0]["hooks"].as_array().unwrap();
    assert!(!hooks.is_empty(), "{reply}");
    let path = project.home().join(".codex/config.toml");
    let mut config = fs::read_to_string(&path)
        .unwrap()
        .parse::<DocumentMut>()
        .unwrap();
    for hook in hooks {
        config["hooks"]["state"][hook["key"].as_str().unwrap()]["trusted_hash"] =
            toml_edit::value(hook["currentHash"].as_str().unwrap());
    }
    fs::write(path, config.to_string()).unwrap();
    drop(child);
    read.join().unwrap();
}

fn credential(name: &str) -> String {
    let value = std::env::var(name).unwrap_or_else(|_| panic!("provision {name} for this run"));
    assert!(
        !value.is_empty() && value.len() < 4096 && !value.contains(char::is_whitespace),
        "invalid test credential in {name}"
    );
    value
}

fn provision(project: &Project, codex_key: &str) {
    let main = project.manager.project.canonicalize().unwrap();
    // The baseline represents a test user who already uses the main checkout.
    // Leave the new checkout's trust and both checkouts' MCP approvals unset.
    // The harness selects this profile with CLAUDE_CONFIG_DIR=$HOME/.claude.
    let profile = project.home().join(".claude");
    fs::create_dir_all(&profile).unwrap();
    fs::write(
        profile.join(".claude.json"),
        json!({"hasCompletedOnboarding":true,"theme":"dark","projects":{
            main.to_str().unwrap(): {"hasTrustDialogAccepted":true}
        }})
        .to_string(),
    )
    .unwrap();
    let codex_home = project.home().join(".codex");
    fs::create_dir(&codex_home).unwrap();
    let config = format!(
        "cli_auth_credentials_store = 'file'\n[projects.{}]\ntrust_level = 'trusted'\n",
        json!(main)
    );
    fs::write(codex_home.join("config.toml"), config).unwrap();
    let mut login = project.command("codex");
    login
        .current_dir(project.home())
        .args(["login", "--with-api-key"]);
    bounded_output(project.home(), login, Some(codex_key), NATIVE_WAIT)
        .expect("provision Codex using the disposable account API key");
}

fn bounded_output(
    home: &Path,
    mut command: Command,
    input: Option<&str>,
    timeout: Duration,
) -> Result<String, String> {
    let file = home.join("host-output");
    let mut child = OwnedChild(
        command
            .process_group(0)
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(fs::File::create(&file).unwrap())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| format!("could not start native CLI: {error}"))?,
    );
    let pid = i32::try_from(child.0.id()).unwrap();
    let completed = (|| {
        if let Some(value) = input {
            writeln!(child.0.stdin.take().unwrap(), "{value}")
                .map_err(|error| format!("could not provide test credential: {error}"))?;
        }
        await_native_exit(rustix::process::Pid::from_raw(pid).unwrap(), timeout)
    })();
    // The unreaped launcher still reserves the process group ID.
    if let Err(error) = killpg(Pid::from_raw(pid), Signal::SIGKILL)
        && error != nix::errno::Errno::ESRCH
        && !(error == nix::errno::Errno::EPERM
            && completed.is_ok()
            && native_group_has_no_descendants(child.0.id()))
    {
        return Err(format!("stop native CLI process group: {error}"));
    }
    let status = child
        .0
        .wait()
        .map_err(|error| format!("wait for native CLI: {error}"))?;
    completed?;
    if !status.success() {
        return Err(format!("native CLI exited with {status}"));
    }
    fs::read_to_string(&file).map_err(|error| format!("read native CLI output: {error}"))
}

fn native_group_has_no_descendants(launcher: u32) -> bool {
    // macOS can refuse a signal when the unreaped launcher is the only member.
    // A failed inventory probe cannot establish that the group is empty.
    use libproc::processes::{ProcFilter, pids_by_type};

    nix::errno::Errno::set_raw(0);
    match pids_by_type(ProcFilter::ByProgramGroup { pgrpid: launcher }) {
        Ok(pids) => pids.into_iter().all(|pid| pid == launcher),
        Err(error) => error.raw_os_error() == Some(nix::errno::Errno::ESRCH as i32),
    }
}

fn await_native_exit(pid: rustix::process::Pid, timeout: Duration) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    loop {
        match waitid(
            WaitId::Pid(pid),
            WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT,
        ) {
            Ok(Some(_)) => return Ok(()),
            Ok(None) | Err(rustix::io::Errno::INTR) => {}
            Err(error) => return Err(format!("observe native CLI: {error}")),
        }
        if Instant::now() >= deadline {
            return Err("native CLI did not exit before its deadline".into());
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn start_terminal(
    project: &Project,
    checkout: &Path,
    kind: &str,
    claude_token: &str,
) -> Result<(), String> {
    let mut command = project.command(env!("CARGO_BIN_EXE_hub"));
    // The recipe requires this key even for Codex. Only Claude gets its value.
    command.env(
        "CLAUDE_CODE_OAUTH_TOKEN",
        if kind == "claude" { claude_token } else { "" },
    );
    let mut client = Client::start_command(&project.manager.root, checkout, command);
    let outcome = check_terminal(&mut client, kind);
    assert!(client.close().success());
    outcome
}

fn check_terminal(client: &mut Client, kind: &str) -> Result<(), String> {
    let start = client.call("agent_start", json!({"kind":kind,"prompt":PROMPT}));
    if start["data"]["outcome"] != "terminal_started" {
        return Err(format!("agent_start did not admit a terminal: {start}"));
    }
    let execution = start["data"]["execution"].as_str().unwrap();
    let signal = if start["data"]["pending_prompt"].is_null() {
        wait_for_response(client, execution)
    } else {
        Err("Hub returned the startup prompt for manual entry".into())
    };
    let stop = client.call("process_stop", json!({"execution":execution}));
    assert_eq!(stop["ok"], true, "stop {kind} terminal: {stop}");
    signal
}

fn wait_for_response(client: &mut Client, execution: &str) -> Result<(), String> {
    let deadline = Instant::now() + TERMINAL_WAIT;
    let mut cursor = Value::Null;
    let mut output = String::new();
    loop {
        let mut request = json!({"execution":execution});
        if !cursor.is_null() {
            request["cursor"] = cursor;
        }
        let mut read = client.call("agent_terminal_read", request);
        if read["ok"] != true {
            return Err(format!("cannot read the startup terminal: {read}"));
        }
        let page = &mut read["data"];
        if page["truncated"] == true || page["capture_paused"] == true {
            return Err("startup terminal capture lost output".into());
        }
        output.push_str(page["output"].as_str().unwrap());
        if startup_signal(&output)? {
            return Ok(());
        }
        cursor = page["next_cursor"].take();
        if cursor.is_null() && page["closed"] == true {
            return Err(format!(
                "terminal closed before the prompt response:\n{}",
                terminal_text(&output)
            ));
        }
        if output.len() > 256 * 1024 || Instant::now() >= deadline {
            return Err("no response to the startup prompt within the capture budget".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn terminal_text(output: &str) -> std::borrow::Cow<'_, str> {
    static ANSI: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r"\x1b(?:\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\)|[()][A-Za-z]|[=>78cM])",
        )
        .unwrap()
    });
    ANSI.replace_all(output, |sequence: &regex::Captures<'_>| {
        // Claude's Ink UI uses horizontal positioning in place of the spaces
        // between words on its native MCP approval screen.
        let command = &sequence[0];
        if command.starts_with("\x1b[") && command.ends_with(['G', 'H', 'f', 'C']) {
            " "
        } else {
            ""
        }
    })
}

fn startup_signal(output: &str) -> Result<bool, &'static str> {
    let screen = terminal_text(output);
    let normalized = screen.to_ascii_lowercase();
    let screen = normalized.split_whitespace().collect::<Vec<_>>().join(" ");
    let blockers: &[(&str, &[&str])] = &[
        (
            "folder trust required",
            &[
                "trust this folder",
                "do you trust",
                "trust the contents",
                "trust this workspace",
                "is this a project you created or one you trust",
            ],
        ),
        (
            "project MCP approval required",
            &[
                "wish to enable",
                "new mcp servers found",
                "new mcp server found",
                "approve this mcp server",
            ],
        ),
        (
            "login or authentication required",
            &[
                "sign in with chatgpt",
                "select login method",
                "not logged in",
                "please run /login",
                "401 unauthorized",
                "authentication failed",
                "invalid api key",
            ],
        ),
    ];
    for (blocker, phrases) in blockers {
        if phrases.iter().any(|phrase| screen.contains(phrase)) {
            return Err(blocker);
        }
    }
    Ok(screen.contains(RESPONSE))
}

fn listing(
    project: &Project,
    checkout: &Path,
    kind: &str,
    claude_token: &str,
) -> Result<Value, String> {
    let mut command = project.command(kind);
    command.current_dir(checkout).args(["mcp", "list"]);
    if kind == "codex" {
        command.arg("--json");
    } else {
        // Keep the harness's CLAUDE_CONFIG_DIR: the managed terminal uses the
        // MCP host's profile.
        command.env("CLAUDE_CODE_OAUTH_TOKEN", claude_token);
    }
    let output = bounded_output(project.home(), command, None, NATIVE_WAIT)?;
    parse_listing(kind, checkout, &output)
}

fn parse_listing(kind: &str, checkout: &Path, output: &str) -> Result<Value, String> {
    // The host may expand its checkout-relative script or show a configured cwd.
    let root = checkout.to_str().unwrap();
    let script = format!("{root}/{}", SERVER_SCRIPT.trim_start_matches("./"));
    if kind == "claude" {
        let rows: BTreeMap<_, _> = terminal_text(output)
            .lines()
            .filter_map(|line| line.trim().split_once(": "))
            .filter(|(_, details)| details.contains(" - "))
            .map(|(name, details)| (name.to_owned(), details.replace(&script, SERVER_SCRIPT)))
            .collect();
        let expected = format!("{SERVER_COMMAND} {SERVER_SCRIPT} - ");
        if rows.len() != 1
            || !rows
                .get(SERVER)
                .is_some_and(|line| line.starts_with(&expected) && line.ends_with("✓ Connected"))
        {
            return Err(format!("expected only the connected {SERVER} stdio server"));
        }
        return Ok(json!(rows));
    }
    let rows: Vec<Value> =
        serde_json::from_str(output).map_err(|_| "invalid Codex MCP list JSON")?;
    let absolute_args = json!([script]);
    let fixture_args = json!([SERVER_SCRIPT]);
    let mut servers = BTreeMap::new();
    for mut row in rows {
        let name = row["name"]
            .as_str()
            .ok_or("missing Codex MCP server name")?
            .to_owned();
        let transport = &mut row["transport"];
        if transport["cwd"] == root {
            transport["cwd"] = json!("<checkout>");
        }
        if transport["args"] == absolute_args {
            transport["args"] = fixture_args.clone();
        }
        if servers.insert(name, row).is_some() {
            return Err("duplicate Codex MCP server in listing".into());
        }
    }
    let fixture = servers
        .get(SERVER)
        .ok_or_else(|| format!("missing {SERVER}"))?;
    if servers.len() != 1
        || fixture["enabled"] != true
        || fixture["transport"]["type"] != "stdio"
        || fixture["transport"]["command"] != SERVER_COMMAND
        || fixture["transport"]["args"] != fixture_args
    {
        return Err(format!("expected only the enabled {SERVER} stdio server"));
    }
    Ok(json!(servers))
}

#[test]
fn workspace_agent_tool_parity_preserves_claude_home_and_scopes_credentials() {
    let mut project = Project::new("/usr/bin:/bin".into(), LIVE_RECIPE);
    // The profile the harness selects with CLAUDE_CONFIG_DIR=$HOME/.claude.
    fs::create_dir(project.home().join(".claude")).unwrap();
    fs::write(project.home().join(".claude/.claude.json"), "{}").unwrap();
    project.install_host_fixtures([
        r#"#!/bin/sh
if [ "$1" = --version ]; then
    printf '%s\n' '2.1.334 (Claude Code)'
    exit 0
fi
[ "$CLAUDE_CONFIG_DIR" = "$HOME/.claude" ] || exit 1
[ -f "$CLAUDE_CONFIG_DIR/.claude.json" ] || exit 1
[ "$CLAUDE_CODE_OAUTH_TOKEN" = fixture-claude-token ] || exit 1
if [ "$1" = mcp ] && [ "$2" = list ]; then
    printf '%s\n' 'workspace-parity: /usr/bin/python3 ./agent-parity-mcp.py - ✓ Connected'
    exit 0
fi
printf 'PARITY-READY\n'
while IFS= read -r line; do :; done
"#,
        r#"#!/usr/bin/python3
import json
import os
from pathlib import Path
import sys

assert not os.environ.get("CLAUDE_CODE_OAUTH_TOKEN")
if "app-server" in sys.argv:
    for line in sys.stdin:
        request = json.loads(line)
        if request["method"] == "initialize":
            result = {}
        elif request["method"] == "hooks/list":
            result = {"data": [
                {"cwd": cwd, "errors": [], "hooks": [{
                    "key": str(Path(cwd) / ".codex/hooks.json") + ":pre_tool_use:0:0",
                    "enabled": True, "currentHash": "sha256:" + "a" * 64, "trustStatus": "trusted"
                }]}
                for cwd in request["params"]["cwds"]
            ]}
        else:
            continue
        print(json.dumps({"id": request["id"], "result": result}), flush=True)
else:
    print("PARITY-READY", flush=True)
    for line in sys.stdin:
        pass
"#,
    ]);
    project.initialize();
    setup_claude_trust(&project);
    let checkout = project.create("configured", "configured");
    for kind in KINDS {
        start_terminal(&project, &checkout, kind, "fixture-claude-token").unwrap();
    }
    assert_eq!(
        listing(
            &project,
            &project.manager.project,
            "claude",
            "fixture-claude-token"
        )
        .unwrap(),
        listing(&project, &checkout, "claude", "fixture-claude-token").unwrap(),
    );
}

/// The workspace trust decision in the user's own Claude Code profile, which
/// the parity harness selects with `CLAUDE_CONFIG_DIR=$HOME/.claude`.
fn claude_trust(project: &Project, folder: &Path) -> Option<Value> {
    claude_trust_in(&project.home().join(".claude/.claude.json"), folder)
}

fn claude_trust_in(state: &Path, folder: &Path) -> Option<Value> {
    let state = fs::read(state).ok()?;
    let state: Value = serde_json::from_slice(&state).unwrap();
    let folder = folder.canonicalize().unwrap();
    state["projects"]
        .get(folder.to_str().unwrap())
        .map(|decision| decision["hasTrustDialogAccepted"].clone())
}

fn managed_claude_fixture() -> Project {
    managed_claude_fixture_with("version: 2\n")
}

fn managed_claude_fixture_with(recipe: &str) -> Project {
    let mut project = Project::new("/usr/bin:/bin".into(), recipe);
    // A profile the user has signed in to, both where the harness selects it
    // and where Claude Code keeps it without a selection.
    fs::create_dir(project.home().join(".claude")).unwrap();
    for state in [".claude/.claude.json", ".claude.json"] {
        fs::write(
            project.home().join(state),
            r#"{"hasCompletedOnboarding":true}"#,
        )
        .unwrap();
    }
    project.install_host_fixtures([
        r#"#!/usr/bin/python3
import json
import os
from pathlib import Path
import sys

assert "--version" not in sys.argv
# The user's own profile: the folder the MCP host selected with
# CLAUDE_CONFIG_DIR, otherwise .claude.json in the home folder.
if "CLAUDE_CONFIG_DIR" in os.environ:
    profile = Path(os.environ["CLAUDE_CONFIG_DIR"])
    assert profile == Path.home() / ".claude"
else:
    profile = Path.home()
trust = json.loads((profile / ".claude.json").read_text())
assert not trust.get("projects", {}).get(str(Path.cwd().resolve()), {}).get("hasTrustDialogAccepted")
args = sys.argv[1:]
# An interactive session that loads the checkout's own configuration, with
# the servers the user reviewed approved through session settings.
assert not {"--print", "--setting-sources", "--strict-mcp-config", "--mcp-config"} & set(args)
assert args[0] == "--settings"
config = Path(args[1])
assert config.stat().st_mode & 0o777 == 0o600
session = json.loads(config.read_text())
approved = session["enabledMcpjsonServers"]
# A server Hub withholds is disabled for the session, since Claude also
# counts the approval Hub copied into the checkout at creation.
disabled = session["disabledMcpjsonServers"]
assert ("workspace-parity" in approved) != ("workspace-parity" in disabled)
if "--" not in args:
    local = json.loads(Path(".claude/settings.local.json").read_text())
    assert len(local["hooks"]["PreToolUse"]) == 2
    print("PARITY-READY", flush=True)
    for line in sys.stdin:
        pass
    sys.exit(0)
assert ("workspace-parity" in approved) == Path(".expect-reviewed-server").exists()
result = Path(".fixture-prompt.json")
temporary = result.with_suffix(".tmp")
temporary.write_text(json.dumps({"prompt": args[-1], "config": str(config)}))
temporary.rename(result)
print("PARITY-READY", flush=True)
for line in sys.stdin:
    pass
"#,
        "#!/bin/sh\nexit 1\n",
    ]);
    project.initialize();
    project
}

#[test]
fn cli_agent_terminal_keeps_the_reviewed_claude_config_until_exit() {
    let project = managed_claude_fixture();
    project.setup();
    let checkout = project.create("cli-profile", "configured");
    let file = project.manager.temp().join("prompt.md");
    let prompt = "Confirm the CLI passed this first prompt.\nKeep the second line.";
    fs::write(&file, prompt).unwrap();
    let launch = || {
        let output = project
            .command(env!("CARGO_BIN_EXE_hub"))
            .current_dir(&checkout)
            .args([
                "--json",
                "agent",
                "start",
                "claude",
                "--background",
                "--prompt-file",
            ])
            .arg(&file)
            .output()
            .unwrap();
        let reply: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(output.status.success(), reply["ok"] == true, "{reply}");
        reply
    };
    let settings = ".claude/settings.local.json";
    let mut rejection = read_json(&checkout, settings);
    rejection["disabledMcpjsonServers"] = json!([SERVER]);
    fs::write(checkout.join(settings), rejection.to_string()).unwrap();
    let started = launch();
    assert_eq!(started["data"]["outcome"], "terminal_started", "{started}");
    let execution = started["data"]["execution"].as_str().unwrap();

    let receipt = ".fixture-prompt.json";
    let deadline = Instant::now() + NATIVE_WAIT;
    while !checkout.join(receipt).is_file() {
        assert!(
            Instant::now() < deadline,
            "Claude fixture did not receive its prompt"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let received = read_json(&checkout, receipt);
    assert_eq!(received["prompt"], prompt);
    let config = Path::new(received["config"].as_str().unwrap());
    assert!(
        config.is_file(),
        "the reviewed config disappeared after CLI exit"
    );

    let mut client = project.mcp(&checkout);
    let stop = client.call("process_stop", json!({"execution":execution}));
    assert_eq!(stop["ok"], true, "{stop}");
    assert!(client.close().success());
    let deadline = Instant::now() + NATIVE_WAIT;
    while config.exists() {
        assert!(
            Instant::now() < deadline,
            "the reviewed config survived its terminal"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn workspace_claude_relaunch_after_setup_explains_and_recovers_from_a_different_connection() {
    let project = managed_claude_fixture();
    project.setup();
    let checkout = project.create("relaunch", "configured");
    fs::write(checkout.join(".expect-reviewed-server"), "").unwrap();
    let mut client = project.mcp(&checkout);
    check_terminal(&mut client, "claude").unwrap();

    // Like Shield, publish a hook for an agent outside the selection.
    let source = checkout.join(format!(".hub/mcp/{SERVER}.yml"));
    let original = fs::read_to_string(&source).unwrap();
    let extended = format!(
        "{original}  - agents: [copilot-cli]\n    events: [pre_tool_use]\n    command: acme-check\n"
    );
    fs::write(&source, &extended).unwrap();
    project.setup_at(&checkout);
    check_terminal(&mut client, "claude").unwrap();

    // Each folder is fully set up, but they publish different connections.
    fs::write(&source, extended.replace(SERVER_COMMAND, "/bin/false")).unwrap();
    project.setup_at(&checkout);
    project.setup_at(&checkout);
    let refused = client.call("agent_start", json!({"kind":"claude"}));
    let context = &refused["error"]["context"];
    assert_eq!(context["reason"], "workspace_receipt_mismatch", "{refused}");
    let next = &context["next"];
    assert_eq!(next["action"], "align_workspace_configuration");
    assert_eq!(next["difference"]["integration"], SERVER);
    assert_eq!(next["then"]["arguments"]["project"], json!(checkout));
    assert!(!refused.to_string().contains("/bin/false"));

    fs::write(&source, extended).unwrap();
    project.setup_at(&checkout);
    check_terminal(&mut client, "claude").unwrap();
    assert!(client.close().success());
}

#[test]
fn workspace_claude_managed_profile_launch_preserves_explicit_rejections() {
    let project = managed_claude_fixture();
    setup_claude_trust(&project);
    let main = project.manager.project.canonicalize().unwrap();
    let checkout = project.create("profile-workspace", "configured");
    let receipts_path = ".hub/local/agent-config/receipts.json";
    let mut client = project.mcp(&checkout);
    let mut receipts = read_json(&main, receipts_path);
    receipts
        .as_object_mut()
        .unwrap()
        .remove("claude_workspace_trust");
    fs::write(main.join(receipts_path), receipts.to_string()).unwrap();

    let settings = main.join(".claude/settings.local.json");
    let mut native = read_json(&main, ".claude/settings.local.json");
    native["disabledMcpjsonServers"] = json!([SERVER]);
    fs::write(settings, serde_json::to_vec(&native).unwrap()).unwrap();

    check_terminal(&mut client, "claude").unwrap();
    assert_eq!(claude_trust(&project, &checkout), None);

    let mut changed = read_json(&checkout, ".mcp.json");
    changed["mcpServers"][SERVER]["command"] = json!("/bin/false");
    fs::write(
        checkout.join(".mcp.json"),
        serde_json::to_vec(&changed).unwrap(),
    )
    .unwrap();
    // With a prompt or without, Hub vouches for no server after drift, and
    // points to the review that restores it.
    for request in [
        json!({"kind": "claude", "prompt": PROMPT}),
        json!({"kind": "claude"}),
    ] {
        let attempt = client.call("agent_start", request);
        assert_eq!(
            attempt["error"]["code"], "agent_claude_setup_review_required",
            "{attempt}"
        );
        assert_eq!(
            attempt["error"]["context"]["next"]["tool"], "setup",
            "{attempt}"
        );
        let context = &attempt["error"]["context"];
        assert_eq!(context["reason"], "native_file_drift");
        assert_eq!(context["next"]["arguments"]["project"], json!(checkout));
        assert_eq!(context["next"]["arguments"]["adopt"], true);
        assert!(context["message"].as_str().unwrap().contains(".mcp.json"));
    }
    assert!(client.close().success());
}

#[test]
fn workspace_claude_interactive_launch_keeps_native_project_settings() {
    let project = managed_claude_fixture();
    project.setup();
    let checkout = project.create("native-project-settings", "configured");
    let file = ".claude/settings.local.json";
    let mut settings = read_json(&checkout, file);
    settings["hooks"]["PreToolUse"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "matcher": "Read",
            "hooks": [{"type": "command", "command": "/bin/true"}]
        }));
    fs::write(checkout.join(file), settings.to_string()).unwrap();

    let mut client = project.mcp(&checkout);
    let started = client.call("agent_start", json!({"kind": "claude"}));
    assert_eq!(started["data"]["outcome"], "terminal_started", "{started}");
    let execution = started["data"]["execution"].as_str().unwrap();
    let ready = wait_for_response(&mut client, execution);
    let stop = client.call("process_stop", json!({"execution": execution}));
    assert_eq!(stop["ok"], true, "{stop}");
    assert!(client.close().success());
    ready.unwrap();
}

#[test]
fn workspace_claude_managed_profile_uses_the_home_profile_without_a_selection() {
    let project = managed_claude_fixture();
    // User settings stay in ~/.claude, beside the state file in HOME.
    fs::write(
        project.home().join(".claude/settings.json"),
        json!({"disabledMcpjsonServers": [SERVER]}).to_string(),
    )
    .unwrap();
    setup_claude_trust(&project);
    let checkout = project.create("home-profile", "configured");
    // The common host selects no folder: Claude keeps `.claude.json` in HOME.
    let mut command = project.command(env!("CARGO_BIN_EXE_hub"));
    command.env_remove("CLAUDE_CONFIG_DIR");
    let mut client = Client::start_command(&project.manager.root, &checkout, command);
    let outcome = check_terminal(&mut client, "claude");
    assert!(client.close().success());
    outcome.unwrap();
    assert_eq!(
        claude_trust_in(&project.home().join(".claude.json"), &checkout),
        None
    );
    assert_eq!(claude_trust(&project, &checkout), None);
}

#[test]
fn workspace_claude_managed_profile_refuses_a_profile_the_project_environment_selects() {
    for key in ["CLAUDE_CONFIG_DIR", "HOME"] {
        let project =
            managed_claude_fixture_with(&format!("version: 2\nenv:\n  {key}: /acme/elsewhere\n"));
        setup_claude_trust(&project);
        let checkout = project.create("project-profile", "configured");
        // Without a selection on the MCP host, nothing else pins the profile.
        let mut command = project.command(env!("CARGO_BIN_EXE_hub"));
        command.env_remove("CLAUDE_CONFIG_DIR");
        let mut client = Client::start_command(&project.manager.root, &checkout, command);
        let refused = client.call("agent_start", json!({"kind": "claude", "prompt": PROMPT}));
        assert!(client.close().success());
        assert_eq!(
            refused["error"]["code"], "agent_claude_profile_unavailable",
            "{key}: {refused}"
        );
        assert!(refused["error"].to_string().contains(key), "{refused}");
        assert!(
            refused["error"]["context"]["next"]["command"].is_string(),
            "{refused}"
        );
        assert_eq!(
            claude_trust_in(&project.home().join(".claude.json"), &checkout),
            None
        );
    }
}

#[test]
fn workspace_claude_managed_profile_requires_a_writable_profile_under_the_write_guard() {
    for (writable, allowed) in [("", false), ("\n  writable: ['~/.claude*']", true)] {
        let project = managed_claude_fixture_with(&format!(
            "version: 2\nsandbox:\n  mode: write_guard{writable}\n"
        ));
        setup_claude_trust(&project);
        let checkout = project.create("guarded-profile", "configured");
        let mut command = project.command(env!("CARGO_BIN_EXE_hub"));
        command.env_remove("CLAUDE_CONFIG_DIR");
        let mut client = Client::start_command(&project.manager.root, &checkout, command);
        let start = client.call("agent_start", json!({"kind": "claude", "prompt": PROMPT}));
        if allowed {
            assert_eq!(start["data"]["outcome"], "terminal_started", "{start}");
            let execution = start["data"]["execution"].clone();
            let stop = client.call("process_stop", json!({"execution": execution}));
            assert_eq!(stop["ok"], true, "{stop}");
        } else {
            assert_eq!(
                start["error"]["code"], "agent_claude_profile_unavailable",
                "{start}"
            );
            assert!(start["error"].to_string().contains("~/.claude*"), "{start}");
            assert!(start["error"]["context"]["next"]["command"].is_string());
            // Refused before Hub records trust in the profile.
            assert_eq!(
                claude_trust_in(&project.home().join(".claude.json"), &checkout),
                None
            );
        }
        assert!(client.close().success());
    }
}

#[test]
fn workspace_claude_managed_profile_refuses_a_profile_without_state() {
    let project = managed_claude_fixture();
    setup_claude_trust(&project);
    let checkout = project.create("unused-profile", "configured");
    let state = project.home().join(".claude/.claude.json");
    fs::remove_file(&state).unwrap();
    let mut client = project.mcp(&checkout);
    let refused = client.call("agent_start", json!({"kind": "claude", "prompt": PROMPT}));
    assert!(client.close().success());
    assert_eq!(
        refused["error"]["code"], "agent_claude_profile_unavailable",
        "{refused}"
    );
    assert!(
        refused["error"]["context"]["next"]["command"].is_string(),
        "{refused}"
    );
    // Hub never creates the state file Claude Code would onboard from.
    assert!(!state.exists());
}

#[test]
fn workspace_claude_launch_records_trust_for_the_main_repository() {
    let project = managed_claude_fixture();
    setup_claude_trust(&project);
    let checkout = project.create("recorded-checkout", "configured");
    let main = project.manager.project.canonicalize().unwrap();
    let checkout_key = checkout.canonicalize().unwrap();

    // Hub lists the checkout it created in the project's per-user record,
    // outside any repository.
    let projects = user_dir(&project.manager.root).join("projects");
    let records: Vec<Value> = fs::read_dir(&projects)
        .unwrap()
        .filter_map(|entry| fs::read(entry.unwrap().path().join("workspaces.json")).ok())
        .map(|bytes| serde_json::from_slice(&bytes).unwrap())
        .collect();
    let [record] = &records[..] else {
        panic!("expected one record: {records:?}");
    };
    assert_eq!(record["project"], json!(main), "{record}");
    assert_eq!(
        record["workspaces"][0]["checkout"],
        json!(checkout_key),
        "{record}"
    );

    // Claude records each folder it runs in as untrusted until its dialog is
    // answered, and the project may be trusted only through a parent folder,
    // which spares the dialog but not the project settings.
    let state = project.home().join(".claude/.claude.json");
    let parent = main.parent().unwrap().to_str().unwrap().to_owned();
    let recorded = json!({"hasCompletedOnboarding": true, "projects": {
        parent.clone(): {"hasTrustDialogAccepted": true},
        main.to_str().unwrap(): {"allowedTools": [], "hasTrustDialogAccepted": false},
        checkout_key.to_str().unwrap(): {"hasTrustDialogAccepted": false},
    }});
    fs::write(&state, recorded.to_string()).unwrap();
    fs::write(checkout.join(".expect-reviewed-server"), "").unwrap();
    let mut client = project.mcp(&checkout);
    check_terminal(&mut client, "claude").unwrap();
    assert!(client.close().success());
    // Claude reads a Git worktree's trust from its main repository, so Hub
    // records that folder's trust there, as Claude's own dialog would, and
    // changes nothing else.
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&state).unwrap()).unwrap(),
        json!({"hasCompletedOnboarding": true, "projects": {
            parent: {"hasTrustDialogAccepted": true},
            main.to_str().unwrap(): {"allowedTools": [], "hasTrustDialogAccepted": true},
            checkout_key.to_str().unwrap(): {"hasTrustDialogAccepted": false},
        }})
    );
}

#[test]
fn workspace_claude_managed_profile_preserves_regular_user_rejections() {
    let project = managed_claude_fixture();
    let user_config = project.home().join(".claude");
    fs::write(
        user_config.join("settings.json"),
        json!({"disabledMcpjsonServers": [SERVER]}).to_string(),
    )
    .unwrap();
    setup_claude_trust(&project);
    let checkout = project.create("user-rejection", "configured");
    let mut client = project.mcp(&checkout);
    let outcome = check_terminal(&mut client, "claude");
    assert!(client.close().success());
    outcome.unwrap();
}

#[test]
fn workspace_claude_launch_drops_an_approval_the_user_withdrew_at_the_root() {
    let project = managed_claude_fixture();
    let main = project.manager.project.canonicalize().unwrap();
    // The user approved the server in Claude before setup, so setup records
    // the approval as theirs and gives each new checkout its own copy.
    let file = ".claude/settings.local.json";
    let mut root = if main.join(file).is_file() {
        read_json(&main, file)
    } else {
        fs::create_dir_all(main.join(".claude")).unwrap();
        json!({})
    };
    root["enabledMcpjsonServers"] = json!([SERVER]);
    fs::write(main.join(file), root.to_string()).unwrap();
    setup_claude_trust(&project);
    let checkout = project.create("withdrawn-approval", "configured");
    // Withdrawing it at the root, with no rejection anywhere, is a revocation.
    let mut root = read_json(&main, file);
    root["enabledMcpjsonServers"] = json!([]);
    fs::write(main.join(file), root.to_string()).unwrap();
    let mut client = project.mcp(&checkout);
    let outcome = check_terminal(&mut client, "claude");
    assert!(client.close().success());
    outcome.unwrap();
}

#[test]
fn workspace_claude_managed_profile_preserves_worktree_local_rejections() {
    let project = managed_claude_fixture();
    setup_claude_trust(&project);
    let checkout = project.create("checkout-rejection", "configured");
    let file = ".claude/settings.local.json";
    let mut settings = read_json(&checkout, file);
    settings["disabledMcpjsonServers"] = json!([SERVER]);
    fs::write(checkout.join(file), settings.to_string()).unwrap();
    let mut client = project.mcp(&checkout);
    let outcome = check_terminal(&mut client, "claude");
    assert!(client.close().success());
    outcome.unwrap();
}

#[test]
fn workspace_claude_launch_leaves_a_trusted_profile_and_its_lock_untouched() {
    let project = managed_claude_fixture();
    setup_claude_trust(&project);
    let checkout = project.create("busy-profile", "configured");
    let profile = project.home().join(".claude");
    let lock = profile.join(".claude.json.lock");
    let state = profile.join(".claude.json");
    // The folder already has its record, so Hub needs neither the lock that
    // a saving Claude Code holds nor a write.
    let main = project.manager.project.canonicalize().unwrap();
    let mut document: Value = serde_json::from_slice(&fs::read(&state).unwrap()).unwrap();
    document["projects"][main.to_str().unwrap()] = json!({"hasTrustDialogAccepted": true});
    fs::write(&state, document.to_string()).unwrap();
    let original = fs::read(&state).unwrap();
    fs::create_dir(&lock).unwrap();
    fs::write(checkout.join(".expect-reviewed-server"), "").unwrap();
    let mut client = project.mcp(&checkout);
    check_terminal(&mut client, "claude").unwrap();
    assert!(client.close().success());
    assert!(lock.is_dir());
    assert_eq!(fs::read(state).unwrap(), original);
}

#[test]
#[ignore = "requires the installed macOS Claude Code CLI; no credentials or inference"]
fn workspace_claude_managed_profile_real_terminal() {
    native_claude_workspace(false);
}

#[test]
#[ignore = "requires installed macOS Claude Code and Gate CLIs; no credentials or inference"]
fn workspace_claude_managed_profile_real_gate() {
    native_claude_workspace(true);
}

fn native_claude_workspace(gate: bool) {
    let mut recipe = "version: 2\nenv:\n  CLAUDE_CODE_USE_BEDROCK: '1'\n  AWS_REGION: us-east-1\n  AWS_EC2_METADATA_DISABLED: 'true'\n  AWS_ENDPOINT_URL: http://127.0.0.1:1\n  ANTHROPIC_BASE_URL: http://127.0.0.1:1\n  CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC: '1'\n  DISABLE_AUTOUPDATER: '1'\n  ENABLE_CLAUDEAI_MCP_SERVERS: 'false'\n".to_owned();
    let project = if gate {
        recipe.push_str("checkout: {provider: gate}\n");
        gate_fixture(&recipe)
    } else {
        Project::new(
            std::env::var_os("PATH").expect("PATH to the installed Claude CLI"),
            &recipe,
        )
    };
    let main = project.manager.project.canonicalize().unwrap();
    let fixture = fs::read_to_string(main.join(SERVER_SCRIPT)).unwrap();
    fs::write(
        main.join(SERVER_SCRIPT),
        format!("from pathlib import Path\nPath('.claude-fixture-started').touch()\n{fixture}"),
    )
    .unwrap();
    // The user's own profile, selected with CLAUDE_CONFIG_DIR by the harness,
    // with the folder holding the project and its checkouts trusted.
    let profile = project.home().join(".claude");
    fs::create_dir_all(&profile).unwrap();
    let projects = main.parent().unwrap().to_str().unwrap().to_owned();
    fs::write(
        profile.join(".claude.json"),
        json!({
            "hasCompletedOnboarding": true,
            "theme": "dark",
            "projects": {projects: {"hasTrustDialogAccepted": true}},
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        profile.join("settings.json"),
        r#"{"disableClaudeAiConnectors":true,"permissions":{"defaultMode":"default"}}"#,
    )
    .unwrap();
    if gate {
        initialize_gate(&project);
    } else {
        project.initialize();
    }
    setup_claude_trust(&project);
    let checkout = if gate {
        project.create_from(
            "native-claude-profile",
            "configured",
            json!({"repo_from":{"fixture":"HEAD"}}),
        )
    } else {
        project.create("native-claude-profile", "configured")
    };
    let mut client = project.mcp(&checkout);
    let start = client.call("agent_start", json!({"kind": "claude", "prompt": PROMPT}));
    assert_eq!(start["data"]["outcome"], "terminal_started", "{start}");
    let execution = start["data"]["execution"].as_str().unwrap();
    let mut request = json!({"execution": execution});
    let mut output = String::new();
    let deadline = Instant::now() + NATIVE_WAIT;
    let ready = loop {
        let read = client.call("agent_terminal_read", request.clone());
        assert_eq!(read["ok"], true, "{read}");
        output.push_str(read["data"]["output"].as_str().unwrap());
        if let Err(blocker) = startup_signal(&output) {
            break Err(blocker);
        }
        let screen = terminal_text(&output).to_lowercase();
        if (screen.contains("api error") || screen.contains("connection"))
            && checkout.join(".claude-fixture-started").is_file()
        {
            break Ok(());
        }
        if Instant::now() >= deadline || read["data"]["closed"] == true {
            break Err("Claude did not reach inference with the reviewed fixture connected");
        }
        request["cursor"] = read["data"]["next_cursor"].clone();
        std::thread::sleep(Duration::from_millis(100));
    };
    let stop = client.call("process_stop", json!({"execution": execution}));
    assert_eq!(stop["ok"], true, "{stop}");
    assert!(client.close().success());
    ready.unwrap_or_else(|error| panic!("{error}: {}", terminal_text(&output)));
}

#[test]
fn workspace_agent_tool_parity_reaps_exited_native_launcher() {
    let temp = TempDir::new_in(short_parent()).unwrap();
    let mut launcher = Command::new("/bin/echo");
    launcher.arg("exited");
    assert_eq!(
        bounded_output(temp.path(), launcher, None, NATIVE_WAIT).unwrap(),
        "exited\n"
    );
}

#[test]
fn workspace_agent_tool_parity_times_out_native_process_group() {
    let temp = TempDir::new_in(short_parent()).unwrap();
    let mut launcher = Command::new("/bin/sh");
    launcher.args(["-c", "/bin/sleep 60 & printf '%s\\n' \"$!\"; wait"]);
    let outcome = bounded_output(temp.path(), launcher, None, Duration::from_secs(1));
    assert_eq!(
        outcome.unwrap_err(),
        "native CLI did not exit before its deadline"
    );
    let pid = fs::read_to_string(temp.path().join("host-output"))
        .unwrap()
        .trim()
        .parse::<i32>()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match nix::sys::signal::kill(Pid::from_raw(pid), None) {
            Err(nix::errno::Errno::ESRCH) => break,
            Ok(()) => assert!(
                Instant::now() < deadline,
                "native CLI descendant survived cleanup"
            ),
            Err(error) => panic!("observe native CLI descendant: {error}"),
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn workspace_agent_tool_parity_detects_startup_blockers() {
    for (output, expected) in [
        // #98: the terminal opens, but a new Codex checkout is untrusted.
        (
            "\x1b[1mTrust this folder?\x1b[0m\r\n  1. Yes, continue",
            "folder trust required",
        ),
        // #83: starting Claude is not enough to approve a project MCP server.
        (
            "\x1b[3G1\x1b[5Gnew\x1b[9GMCP\x1b[13Gserver\x1b[20Gfound\x1b[26Gin\x1b[29Gthis\x1b[34Gproject\r\n\x1b[3GSelect\x1b[10Gany\x1b[14Gyou\x1b[18Gwish\x1b[23Gto\x1b[26Genable.",
            "project MCP approval required",
        ),
        (
            "\x1b[2KSign in with ChatGPT",
            "login or authentication required",
        ),
    ] {
        assert_eq!(startup_signal(output), Err(expected));
    }
    assert_eq!(startup_signal(PROMPT), Ok(false));
    assert_eq!(startup_signal("Welcome to Codex"), Ok(false));
    assert_eq!(
        startup_signal("\x1b[32mPARITY-\x1b[1mREADY\x1b[0m"),
        Ok(true)
    );
    assert_eq!(
        startup_signal("Trust this folder?\nPARITY-READY"),
        Err("folder trust required")
    );
}

#[test]
fn workspace_agent_tool_parity_rejects_empty_and_wrong_listings() {
    let main = Path::new("/tmp/main");
    let checkout = Path::new("/tmp/checkout");
    for checkout in [main, checkout] {
        assert!(parse_listing("claude", checkout, "No MCP servers configured").is_err());
        assert!(parse_listing("codex", checkout, "[]").is_err());
    }
    assert!(!has_fixture_hook(&json!({"PreToolUse": []})));
    let claude = |root: &Path| {
        format!(
            "Checking MCP server health...\n\n{SERVER}: {SERVER_COMMAND} {}/agent-parity-mcp.py - ✓ Connected\n",
            root.display()
        )
    };
    let baseline = parse_listing("claude", main, &claude(main)).unwrap();
    assert_eq!(
        baseline,
        parse_listing("claude", checkout, &claude(checkout)).unwrap()
    );
    assert!(parse_listing("claude", checkout, &claude(main)).is_err());
    let unexpected_hub = format!("{}hub: hub mcp serve - ✗ Failed to connect\n", claude(main));
    assert!(parse_listing("claude", main, &unexpected_hub).is_err());
    let codex = |root: &Path| {
        json!([{"name":SERVER,"enabled":true,"transport":{"type":"stdio","command":SERVER_COMMAND,"args":[root.join("agent-parity-mcp.py")],"cwd":root}}]).to_string()
    };
    let baseline = parse_listing("codex", main, &codex(main)).unwrap();
    assert_eq!(
        baseline,
        parse_listing("codex", checkout, &codex(checkout)).unwrap()
    );
    assert!(parse_listing("codex", checkout, &codex(main)).is_err());
}
