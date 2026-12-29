//! Real Hub frontend/worker processes in an owned installation and user root.
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

const WAIT: Duration = Duration::from_secs(20);
fn fixture_directory() -> tempfile::TempDir {
    #[cfg(unix)]
    {
        tempfile::tempdir_in("/tmp").expect("fixture fixture directory")
    }
    #[cfg(windows)]
    {
        tempfile::tempdir().expect("fixture fixture directory")
    }
}
struct Host {
    child: Child,
    input: Option<ChildStdin>,
    lines: mpsc::Receiver<Value>,
}
impl Host {
    fn start(executable: &std::path::Path, directory: &std::path::Path) -> Self {
        Self::start_with_output(executable, directory, false)
    }
    fn start_with_output(
        executable: &std::path::Path,
        directory: &std::path::Path,
        blocked_stderr: bool,
    ) -> Self {
        let mut child = Command::new(executable)
            .args(["mcp", "serve"])
            .current_dir(directory)
            .env("HUB_TEST_USER_DIR", directory.join("user"))
            .env("HUB_TEST_MCP_FAULTS", "1")
            .env("HOME", directory.join("home"))
            .env("XDG_CONFIG_HOME", directory.join("home/config"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(if blocked_stderr {
                Stdio::piped()
            } else {
                Stdio::inherit()
            })
            .spawn()
            .expect("fixture start with output");
        let input = child.stdin.take();
        let output = child.stdout.take().expect("fixture start with output");
        let (sender, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(output).lines() {
                let Ok(line) = line else {
                    break;
                };
                let Ok(value) = serde_json::from_str(&line) else {
                    panic!("corrupt host protocol: {line}");
                };
                if sender.send(value).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            input,
            lines,
        }
    }
    fn send(&mut self, value: &Value) {
        writeln!(self.input.as_mut().expect("fixture send"), "{value}").expect("fixture send");
        self.input
            .as_mut()
            .expect("fixture send")
            .flush()
            .expect("fixture send");
    }
    fn receive(&self) -> Value {
        self.lines.recv_timeout(WAIT).expect("Hub protocol reply")
    }
    fn call(&mut self, name: &str, args: Value) -> Value {
        let mut request =
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name}});
        request["params"]["arguments"] = args;
        self.send(&request);
        let reply = self.receive();
        assert_eq!(reply["id"], 1, "{reply}");
        reply
    }
    #[cfg(target_os = "macos")]
    fn envelope(&mut self, name: &str, args: Value) -> Value {
        let mut reply = self.call(name, args);
        assert!(reply["result"]["structuredContent"].is_object(), "{reply}");
        reply["result"]["structuredContent"].take()
    }
    fn modern(&mut self, mut params: Value) -> Value {
        params["_meta"] = json!({canonic_mcp_kit::modern::VERSION_KEY:canonic_mcp_kit::modern::PROTOCOL_VERSION,
            canonic_mcp_kit::modern::CAPABILITIES_KEY:{"elicitation":{"form":{}}},
            canonic_mcp_kit::modern::CLIENT_KEY:{"name":"acme-host","version":"1"}});
        self.send(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":params}));
        self.receive()
    }
    fn initialize(&mut self) {
        self.send(&json!({"jsonrpc":"2.0","id":"init","method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{"elicitation":{"form":{}}},"clientInfo":{"name":"acme-host","version":"1"}}}));
        assert_eq!(self.receive()["result"]["serverInfo"]["name"], "hub");
        self.send(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
    }
    fn close(mut self) {
        self.input.take();
        let until = Instant::now() + WAIT;
        loop {
            if let Some(status) = self.child.try_wait().expect("fixture close") {
                assert!(status.success());
                break;
            }
            assert!(Instant::now() < until, "frontend cleanup deadline");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

fn setup_fixture(project: &std::path::Path) {
    for folder in [".hub/local/agent-config", ".hub/mcp", ".codex", "home"] {
        fs::create_dir_all(project.join(folder)).expect("fixture setup fixture");
    }
    fs::write(project.join(".hub/config.yml"), "schema_version: 1\n")
        .expect("fixture setup fixture");
    fs::write(
        project.join(".hub/mcp/acme.yml"),
        "schema_version: 1\nconnection:\n  transport: stdio\n  command: acme-mcp\n",
    )
    .expect("fixture setup fixture");
    let receipts = project.join(".hub/local/agent-config/receipts.json");
    fs::write(
        &receipts,
        json!({"schema_version":1,"next_sequence":0,"agents":["codex"],"entries":{}}).to_string(),
    )
    .expect("fixture setup fixture");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for folder in [".hub/local", ".hub/local/agent-config"] {
            fs::set_permissions(project.join(folder), fs::Permissions::from_mode(0o700))
                .expect("fixture setup fixture");
        }
        fs::set_permissions(receipts, fs::Permissions::from_mode(0o600))
            .expect("fixture setup fixture");
    }
    fs::write(project.join(".codex/config.toml"), "model = \"acme\"\n")
        .expect("fixture setup fixture");
}
impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn install(source: &std::path::Path, anchor: &std::path::Path) {
    let pending = anchor.with_extension("pending");
    fs::copy(source, &pending).expect("fixture install");
    if anchor.exists() {
        fs::rename(
            anchor,
            anchor.with_extension(format!(
                "previous-{}",
                source
                    .file_name()
                    .expect("fixture install")
                    .to_string_lossy()
            )),
        )
        .expect("fixture install");
    }
    fs::rename(pending, anchor).expect("fixture install");
    let result = Command::new(anchor)
        .arg("__mcp-installation")
        .arg(anchor)
        .output()
        .expect("fixture install");
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

fn events(directory: &std::path::Path, event: &str) -> Vec<Value> {
    let Ok(entries) = fs::read_dir(directory.join("user/mcp-events")) else {
        return vec![];
    };
    entries
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let value: Value = serde_json::from_slice(&fs::read(entry.path()).ok()?).ok()?;
            (value["event"] == event).then_some(value)
        })
        .collect()
}

fn wait_for(directory: &std::path::Path, event: &str, count: usize) -> Vec<Value> {
    let until = Instant::now() + WAIT;
    loop {
        let values = events(directory, event);
        if values.len() >= count {
            return values;
        }
        assert!(
            Instant::now() < until,
            "{event} workers: expected {count}, got {}",
            values.len()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn fault(directory: &std::path::Path, action: &str, id: &str) {
    let folder =
        canonic_supervisor_kit::endpoint::prepare_directory(directory.join("user/mcp-faults"))
            .expect("fixture fault");
    fs::write(folder.join(format!("{action}-{id}")), b"once").expect("fixture fault");
}
fn wait_fault(directory: &std::path::Path, action: &str, id: &str) {
    let until = Instant::now() + WAIT;
    while !directory
        .join("user/mcp-faults")
        .join(format!("{action}-{id}"))
        .exists()
    {
        assert!(
            Instant::now() < until,
            "missing fixture checkpoint {action}-{id}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn mcp_updates_cancelled_call_settles_without_disabling_generation() {
    let temp = fixture_directory();
    let anchor = temp
        .path()
        .join(if cfg!(windows) { "hub.exe" } else { "hub" });
    install(std::path::Path::new(env!("CARGO_BIN_EXE_hub")), &anchor);
    let mut host = Host::start(&anchor, temp.path());
    host.initialize();
    fault(temp.path(), "hold", "config_check");
    host.send(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"config_check","arguments":{},"_meta":{"progressToken":"acme-token"}}}));
    wait_fault(temp.path(), "held", "config_check");
    let progress = host.receive();
    assert_eq!(progress["method"], "notifications/progress", "{progress}");
    assert_eq!(progress["params"]["progressToken"], "acme-token");
    host.send(
        &json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":1}}),
    );
    // Cancellation suppresses the host reply, while the original assignment
    // remains retained until its actual worker-side settlement.
    wait_fault(temp.path(), "settled", "config_check");
    assert!(host.call("config_check", json!({}))["error"].is_null());
    host.close();
    wait_for(temp.path(), "stopped", 1);
}

#[test]
fn mcp_updates_cancel_after_reply_is_buffered_keeps_worker_available() {
    let temp = fixture_directory();
    let anchor = temp
        .path()
        .join(if cfg!(windows) { "hub.exe" } else { "hub" });
    install(std::path::Path::new(env!("CARGO_BIN_EXE_hub")), &anchor);
    let mut host = Host::start(&anchor, temp.path());
    host.initialize();
    fault(temp.path(), "hold_reply_read", "config_check");
    fault(temp.path(), "observe_reply_close", "config_check");
    host.send(&json!({"jsonrpc":"2.0","id":"late-cancel","method":"tools/call","params":{"name":"config_check","arguments":{}}}));
    wait_fault(temp.path(), "reply_closed", "config_check");
    host.send(&json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":"late-cancel"}}));
    wait_fault(temp.path(), "reply_received", "config_check");
    assert!(host.call("config_check", json!({}))["error"].is_null());
    assert_eq!(events(temp.path(), "uncertain"), [] as [Value; 0]);
    host.close();
}

#[test]
fn mcp_updates_restarts_an_exited_idle_worker_on_the_same_connection() {
    let temp = fixture_directory();
    let anchor = temp
        .path()
        .join(if cfg!(windows) { "hub.exe" } else { "hub" });
    setup_fixture(temp.path());
    let destination = temp.path().join(".codex/config.toml");
    let before = fs::read(&destination).unwrap();
    install(std::path::Path::new(env!("CARGO_BIN_EXE_hub")), &anchor);
    let mut host = Host::start(&anchor, temp.path());
    host.initialize();
    let args = json!({"select":true,"adopt":true});
    let old = wait_for(temp.path(), "serving", 1).pop().unwrap();
    let old_id = old["worker"].as_str().unwrap();
    let selection = host.modern(json!({"name":"setup","arguments":args}));
    assert_eq!(
        selection["result"]["resultType"], "input_required",
        "{selection}"
    );
    let direct = json!({"adopt":true,"agents":["codex"]});
    let approval = host.modern(json!({"name":"setup","arguments":direct}));
    assert_eq!(
        approval["result"]["resultType"], "input_required",
        "{approval}"
    );
    fault(temp.path(), "exit_idle", old_id);
    let workers = wait_for(temp.path(), "serving", 2);
    // The worker acknowledges activation before the frontend reopens admission.
    wait_fault(temp.path(), "phase", "Replaced");
    let new = workers
        .iter()
        .find(|worker| worker["worker"] != old_id)
        .unwrap();
    assert_eq!(new["build"], old["build"]);
    assert_eq!(new["frontend"], old["frontend"]);
    let stopped = wait_for(temp.path(), "stopped", 1);
    assert_eq!(stopped[0]["worker"], old_id);
    let chosen = host.modern(json!({"name":"setup","arguments":args,
        "requestState":selection["result"]["requestState"],
        "inputResponses":{"selection":{"action":"accept","content":{"agents":["codex"]}}}}));
    assert_eq!(chosen["result"]["resultType"], "input_required", "{chosen}");
    assert_eq!(fs::read(&destination).unwrap(), before);
    let declined = host.modern(json!({"name":"setup","arguments":args,
        "requestState":chosen["result"]["requestState"],
        "inputResponses":{"confirmation":{"action":"decline"}}}));
    assert_eq!(
        declined["result"]["structuredContent"]["data"]["cancelled_by_user"], true,
        "{declined}"
    );
    let answer = json!({"name":"setup","arguments":direct,
        "requestState":approval["result"]["requestState"],
        "inputResponses":{"confirmation":{"action":"accept"}}});
    let published = host.modern(answer.clone());
    assert_eq!(
        published["result"]["structuredContent"]["ok"], true,
        "{published}"
    );
    assert!(
        fs::read_to_string(destination)
            .unwrap()
            .contains("acme-mcp")
    );
    assert_eq!(host.modern(answer)["error"]["code"], -32602);
    // The prompt state stayed with the frontend. New command assignments
    // must still go to the active generation, identified by its exact ID.
    fault(temp.path(), "dispatch", new["worker"].as_str().unwrap());
    let refused = host.call("config_check", json!({}));
    assert!(
        refused["error"]["message"]
            .as_str()
            .unwrap()
            .contains("not dispatched"),
        "{refused}"
    );
    let checked = host.call("config_check", json!({}));
    assert_eq!(
        checked["result"]["structuredContent"]["ok"], true,
        "{checked}"
    );
    let reply = host.call("docs_list", json!({}));
    assert_eq!(reply["result"]["structuredContent"]["ok"], true, "{reply}");
    host.close();
    wait_for(temp.path(), "stopped", 2);
}

#[test]
fn mcp_updates_previews_and_worker_rejections_leave_the_connection_usable() {
    let temp = fixture_directory();
    let anchor = temp
        .path()
        .join(if cfg!(windows) { "hub.exe" } else { "hub" });
    let checkout = temp.path().join("review");
    fs::create_dir(&checkout).unwrap();
    install(std::path::Path::new(env!("CARGO_BIN_EXE_hub")), &anchor);
    let mut host = Host::start(&anchor, temp.path());
    host.initialize();
    wait_for(temp.path(), "serving", 1);
    let initialized = host.call("init", json!({}));
    assert_eq!(
        initialized["result"]["structuredContent"]["ok"], true,
        "{initialized}"
    );
    let attached = host.call("workspace_attach", json!({"name":"review","path":checkout}));
    assert_eq!(
        attached["result"]["structuredContent"]["ok"], true,
        "{attached}"
    );
    for (name, args) in [
        ("workspace_remove_preview", json!({"workspace":"review"})),
        (
            "task_update_preview",
            json!({"workspace":"review","if_revision":0,"goal":"New goal"}),
        ),
        (
            "task_step_add_preview",
            json!({"workspace":"review","if_revision":0,"title":"New step"}),
        ),
    ] {
        let reply = host.call(name, args);
        assert_eq!(
            reply["result"]["structuredContent"]["ok"], true,
            "{name}: {reply}"
        );
    }
    let task = host.call("task_show", json!({"workspace":"review"}));
    assert_eq!(
        task["result"]["structuredContent"]["data"]["revision"], 0,
        "{task}"
    );
    assert!(checkout.is_dir());
    let plugin = host.call(
        "plugin_binding_remove_preview",
        json!({"workspace":"review","binding":"missing","if_revision":0}),
    );
    assert_eq!(
        plugin["result"]["structuredContent"]["ok"], false,
        "{plugin}"
    );
    for action in ["invalid_context", "unmapped_command"] {
        fault(temp.path(), action, "config_check");
        let refused = host.call("config_check", json!({}));
        assert!(
            refused["error"]["message"]
                .as_str()
                .unwrap()
                .contains("not dispatched"),
            "{action}: {refused}"
        );
        assert!(host.call("config_check", json!({}))["error"].is_null());
    }
    let docs = host.call("docs_list", json!({}));
    assert_eq!(docs["result"]["structuredContent"]["ok"], true, "{docs}");
    assert_eq!(events(temp.path(), "uncertain"), [] as [Value; 0]);
    assert_eq!(events(temp.path(), "serving").len(), 1);
    host.close();
}

#[test]
fn mcp_updates_modern_confirmations_cannot_resume_as_previews() {
    let temp = fixture_directory();
    let anchor = temp
        .path()
        .join(if cfg!(windows) { "hub.exe" } else { "hub" });
    let checkout = temp.path().join("review");
    fs::create_dir(&checkout).unwrap();
    setup_fixture(temp.path());
    let config = temp.path().join(".codex/config.toml");
    let before = fs::read(&config).unwrap();
    install(std::path::Path::new(env!("CARGO_BIN_EXE_hub")), &anchor);
    let mut host = Host::start(&anchor, temp.path());
    host.initialize();
    wait_for(temp.path(), "serving", 1);
    for (name, args) in [
        ("init", json!({})),
        ("workspace_attach", json!({"name":"review","path":checkout})),
    ] {
        let reply = host.call(name, args);
        assert_eq!(reply["result"]["structuredContent"]["ok"], true, "{reply}");
    }
    for (name, args) in [
        ("workspace_remove", json!({"workspace":"review"})),
        ("setup", json!({"adopt":true})),
    ] {
        let asked = host.modern(json!({"name":name,"arguments":args}));
        assert_eq!(asked["result"]["resultType"], "input_required", "{asked}");
        let reply = host.modern(json!({"name":format!("{name}_preview"),"arguments":args,
            "requestState":asked["result"]["requestState"],"inputResponses":{"confirmation":{"action":"accept"}}}));
        assert_eq!(reply["error"]["code"], -32602, "{reply}");
        assert!(
            reply["error"]["message"]
                .as_str()
                .unwrap()
                .contains("does not match"),
            "{reply}"
        );
    }
    let args = json!({"select":true,"adopt":true});
    let asked = host.modern(json!({"name":"setup","arguments":args}));
    let state = asked["result"]["requestState"]
        .as_str()
        .expect("selection state");
    assert!(state.starts_with("selection:"), "{asked}");
    let reply = host.modern(
        json!({"name":"setup_preview","arguments":{"adopt":true},"requestState":state,
        "inputResponses":{"selection":{"action":"accept","content":{"agents":["codex"]}}}}),
    );
    assert_eq!(reply["error"]["code"], -32602, "{reply}");
    assert!(
        reply["error"]["message"]
            .as_str()
            .unwrap()
            .contains("does not match"),
        "{reply}"
    );
    let workspace = host.call("workspace_show", json!({"workspace":"review"}));
    assert_eq!(
        workspace["result"]["structuredContent"]["ok"], true,
        "{workspace}"
    );
    assert!(checkout.is_dir());
    assert_eq!(fs::read(config).unwrap(), before);
    assert!(!temp.path().join(".mcp.json").exists());
    host.close();
}

#[test]
fn mcp_updates_lost_reply_does_not_replay_the_completed_effect() {
    let temp = fixture_directory();
    let anchor = temp
        .path()
        .join(if cfg!(windows) { "hub.exe" } else { "hub" });
    install(std::path::Path::new(env!("CARGO_BIN_EXE_hub")), &anchor);
    let mut host = Host::start(&anchor, temp.path());
    host.initialize();
    fault(temp.path(), "drop_reply", "init");
    let lost = host.call("init", json!({}));
    assert_eq!(lost["error"]["code"], -32603, "{lost}");
    let completed = fs::read(temp.path().join("hub.yml")).unwrap();
    assert_eq!(host.call("init", json!({}))["error"]["code"], -32000);
    assert_eq!(fs::read(temp.path().join("hub.yml")).unwrap(), completed);
    host.send(&json!({"jsonrpc":"2.0","id":"ping","method":"ping"}));
    assert_eq!(host.receive()["id"], "ping");
    host.close();
    wait_for(temp.path(), "stopped", 1);
}

#[test]
fn mcp_updates_owner_query_error_keeps_the_same_worker_usable() {
    let temp = fixture_directory();
    let anchor = temp
        .path()
        .join(if cfg!(windows) { "hub.exe" } else { "hub" });
    install(std::path::Path::new(env!("CARGO_BIN_EXE_hub")), &anchor);
    let mut host = Host::start(&anchor, temp.path());
    host.initialize();
    let serving = wait_for(temp.path(), "serving", 1);
    let frontend = serving[0]["frontend"].as_str().unwrap();
    fault(temp.path(), "owner_query", frontend);
    wait_fault(temp.path(), "used", &format!("owner_query-{frontend}"));
    for _ in 0..2 {
        assert!(host.call("config_check", json!({}))["error"].is_null());
    }
    assert_eq!(events(temp.path(), "serving").len(), 1);
    host.close();
}

#[test]
fn mcp_updates_uncertain_sibling_does_not_erase_a_proven_successful_reply() {
    let temp = fixture_directory();
    let anchor = temp
        .path()
        .join(if cfg!(windows) { "hub.exe" } else { "hub" });
    install(std::path::Path::new(env!("CARGO_BIN_EXE_hub")), &anchor);
    let mut host = Host::start(&anchor, temp.path());
    host.initialize();
    fault(temp.path(), "hold", "config_check");
    host.send(&json!({"jsonrpc":"2.0","id":"successful","method":"tools/call","params":{"name":"config_check","arguments":{}}}));
    wait_fault(temp.path(), "held", "config_check");
    fault(temp.path(), "drop_reply", "init");
    let lost = host.call("init", json!({}));
    assert!(
        lost["error"]["message"]
            .as_str()
            .unwrap()
            .contains("reconnect")
    );
    fs::write(
        temp.path().join("user/mcp-faults/release-config_check"),
        b"release",
    )
    .unwrap();
    let success = host.receive();
    assert_eq!(success["id"], "successful");
    assert!(success["error"].is_null(), "{success}");
    assert!(
        success["result"]["structuredContent"].is_object(),
        "{success}"
    );
    host.close();
}

#[test]
fn mcp_updates_pre_dispatch_refusal_preserves_healthy_generation() {
    let temp = fixture_directory();
    let anchor = temp
        .path()
        .join(if cfg!(windows) { "hub.exe" } else { "hub" });
    install(std::path::Path::new(env!("CARGO_BIN_EXE_hub")), &anchor);
    let mut host = Host::start(&anchor, temp.path());
    host.initialize();
    let active = wait_for(temp.path(), "serving", 1);
    fault(
        temp.path(),
        "dispatch",
        active[0]["worker"].as_str().unwrap(),
    );
    let refused = host.call("init", json!({}));
    assert!(
        refused["error"]["message"]
            .as_str()
            .unwrap()
            .contains("not dispatched"),
        "{refused}"
    );
    assert!(!temp.path().join("hub.yml").exists());
    assert_eq!(events(temp.path(), "uncertain"), [] as [Value; 0]);
    assert!(host.call("config_check", json!({}))["error"].is_null());
    host.close();
}

#[test]
fn mcp_updates_unread_worker_output_does_not_block_controls_or_exact_shutdown() {
    let temp = fixture_directory();
    let anchor = temp
        .path()
        .join(if cfg!(windows) { "hub.exe" } else { "hub" });
    install(std::path::Path::new(env!("CARGO_BIN_EXE_hub")), &anchor);
    let mut host = Host::start_with_output(&anchor, temp.path(), true);
    host.initialize();
    if events(temp.path(), "serving").is_empty() {
        let _ = host.child.kill();
        host.child.wait().unwrap();
        let mut stderr = String::new();
        host.child
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut stderr)
            .unwrap();
        panic!("worker did not start: {stderr}");
    }
    fault(temp.path(), "stderr", "config_check");
    host.send(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"config_check","arguments":{}}}));
    wait_fault(temp.path(), "blocked", "config_check");
    host.send(&json!({"jsonrpc":"2.0","id":"ping","method":"ping"}));
    assert_eq!(host.receive()["id"], "ping");
    host.send(
        &json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":1}}),
    );
    wait_for(temp.path(), "uncertain", 1);
    assert!(host.call("config_check", json!({}))["error"].is_object());
    host.close();
    wait_for(temp.path(), "stopped", 1);
}

#[test]
#[ignore = "scripts/check-mcp-updates.mjs builds independent release identities"]
fn mcp_updates_independent_releases_refuses_claimed_build_and_suppresses_repeat_selection() {
    let binaries: Vec<std::path::PathBuf> =
        serde_json::from_str(&std::env::var("HUB_TEST_MCP_BINARIES").unwrap()).unwrap();
    let temp = fixture_directory();
    let anchor = temp
        .path()
        .join(if cfg!(windows) { "hub.exe" } else { "hub" });
    install(&binaries[0], &anchor);
    let mut host = Host::start(&anchor, temp.path());
    host.initialize();
    wait_for(temp.path(), "serving", 1);
    let receipt = temp.path().join(if cfg!(windows) {
        "hub.exe.mcp-update.json"
    } else {
        "hub.mcp-update.json"
    });
    let mut forged: Value = serde_json::from_slice(&fs::read(&receipt).unwrap()).unwrap();
    forged["build"] = json!("999.0.0");
    fs::write(&receipt, serde_json::to_vec(&forged).unwrap()).unwrap();
    wait_for(temp.path(), "stopped", 1);
    wait_fault(temp.path(), "phase", "Deferred");
    let until = Instant::now() + Duration::from_secs(2);
    while Instant::now() < until {
        assert!(host.call("config_check", json!({}))["error"].is_null());
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(events(temp.path(), "serving").len(), 1);
    assert_eq!(events(temp.path(), "stopped").len(), 1);
    install(&binaries[1], &anchor);
    wait_for(temp.path(), "serving", 2);
    host.close();
    wait_for(temp.path(), "stopped", 3);
}

#[test]
#[ignore = "scripts/check-mcp-updates.mjs builds three independent release identities"]
fn mcp_updates_independent_releases_recover_pinned_image_and_suppress_failed_restart() {
    use std::path::Path;

    let (temp, anchor, binaries) = release_fixture();
    let directory = temp.path();
    fs::write(directory.join("hub.yml"), "version: 2\n").unwrap();
    let mut host = Host::start(&anchor, directory);
    host.initialize();
    let initial = wait_for(directory, "serving", 1).pop().unwrap();
    let frontend = initial["frontend"].as_str().unwrap();
    install(&binaries[1], &anchor);
    let upgraded = wait_for(directory, "serving", 2)
        .into_iter()
        .find(|worker| worker["worker"] != initial["worker"])
        .unwrap();
    assert_ne!(upgraded["build"], initial["build"]);
    let upgraded_id = upgraded["worker"].as_str().unwrap();
    let mut receipt_name = anchor.as_os_str().to_owned();
    receipt_name.push(".mcp-update.json");
    let receipt = std::path::PathBuf::from(receipt_name);
    let installed: Value = serde_json::from_slice(&fs::read(&receipt).unwrap()).unwrap();
    let old_image = Path::new(installed["image"].as_str().unwrap());

    fault(directory, "hold-restart", upgraded_id);
    fault(directory, "exit_idle", upgraded_id);
    wait_fault(directory, "held", &format!("restart-{upgraded_id}"));
    install(&binaries[2], &anchor);
    let compatible = fs::read(&receipt).unwrap();
    let mut incompatible: Value = serde_json::from_slice(&compatible).unwrap();
    incompatible["resident"] = json!("fixture-incompatible-resident");
    fs::write(&receipt, serde_json::to_vec(&incompatible).unwrap()).unwrap();
    assert!(
        old_image.is_file(),
        "installer collected the exited worker's image"
    );
    fs::remove_file(directory.join(format!("user/mcp-faults/hold-restart-{upgraded_id}"))).unwrap();

    let restarted = wait_for(directory, "serving", 3)
        .into_iter()
        .find(|worker| {
            worker["worker"] != initial["worker"] && worker["worker"] != upgraded["worker"]
        })
        .unwrap();
    assert_eq!(restarted["build"], upgraded["build"]);
    assert_eq!(restarted["frontend"], frontend);
    let reply = host.call("config_check", json!({}));
    assert_eq!(reply["result"]["structuredContent"]["ok"], true, "{reply}");

    fault(directory, "prepare", frontend);
    fault(
        directory,
        "exit_idle",
        restarted["worker"].as_str().unwrap(),
    );
    wait_fault(directory, "used", &format!("prepare-{frontend}"));
    // The source, the initially upgraded worker, and the candidate that
    // refused preparation have all been reaped. The dead active slot stays.
    wait_for(directory, "stopped", 3);
    std::thread::sleep(Duration::from_millis(2300));
    assert_eq!(events(directory, "serving").len(), 3);
    assert_eq!(events(directory, "stopped").len(), 3);

    fs::write(&receipt, compatible).unwrap();
    let updated = wait_for(directory, "serving", 4);
    assert!(
        updated.iter().any(
            |worker| worker["build"] == incompatible["build"] && worker["frontend"] == frontend
        )
    );
    let reply = host.call("config_check", json!({}));
    assert_eq!(reply["result"]["structuredContent"]["ok"], true, "{reply}");
    host.close();
    wait_for(directory, "stopped", 5);
}

#[test]
#[ignore = "scripts/check-mcp-updates.mjs builds independent release identities"]
fn mcp_updates_independent_releases_failure_retains_handles_and_never_reopens_source() {
    let binaries: Vec<std::path::PathBuf> =
        serde_json::from_str(&std::env::var("HUB_TEST_MCP_BINARIES").unwrap()).unwrap();
    for action in ["cleanup", "commit"] {
        let temp = fixture_directory();
        let anchor = temp
            .path()
            .join(if cfg!(windows) { "hub.exe" } else { "hub" });
        install(&binaries[0], &anchor);
        let mut host = Host::start(&anchor, temp.path());
        host.initialize();
        let active = wait_for(temp.path(), "serving", 1);
        let target = active[0][if action == "commit" {
            "frontend"
        } else {
            "worker"
        }]
        .as_str()
        .unwrap();
        fault(temp.path(), action, target);
        install(&binaries[1], &anchor);
        wait_fault(temp.path(), "phase", "Reconcile");
        wait_fault(temp.path(), "used", &format!("{action}-{target}"));
        assert_eq!(events(temp.path(), "serving").len(), 1);
        assert_eq!(host.call("init", json!({}))["error"]["code"], -32000);
        assert!(!temp.path().join("hub.yml").exists());
        host.send(&json!({"jsonrpc":"2.0","id":"ping","method":"ping"}));
        assert_eq!(host.receive()["id"], "ping");
        host.close();
        wait_for(temp.path(), "stopped", 2);
    }
}

#[test]
#[ignore = "scripts/check-mcp-updates.mjs builds three independent release identities"]
fn mcp_updates_independent_releases() {
    let (temp, anchor, binaries) = release_fixture();
    #[cfg(target_os = "macos")]
    let _cleanup = ManagerCleanup {
        executable: binaries[0].clone(),
        directory: temp.path().into(),
    };
    let mut host = Host::start(&anchor, temp.path());
    let pid = host.child.id();
    host.initialize();
    wait_for(temp.path(), "serving", 1);
    #[cfg(target_os = "macos")]
    let (execution, mut manager) = start_retained_owner(&mut host, temp.path());
    for (index, binary) in binaries.iter().enumerate().skip(1) {
        let pending = if index == 1 {
            host.send(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"setup","arguments":{"adopt":true}}}));
            let question = host.receive();
            assert_eq!(question["method"], "elicitation/create", "{question}");
            fault(temp.path(), "hold", "config_check");
            host.send(&json!({"jsonrpc":"2.0","id":"active","method":"tools/call","params":{"name":"config_check","arguments":{}}}));
            wait_fault(temp.path(), "held", "config_check");
            question
        } else {
            let asked = host.modern(json!({"name":"setup","arguments":{"adopt":true}}));
            assert_eq!(asked["result"]["resultType"], "input_required", "{asked}");
            asked
        };
        if index == 2 {
            // Preserve the resident parser's partial host frame through cutover.
            write!(
                host.input.as_mut().unwrap(),
                "{{\"jsonrpc\":\"2.0\",\"id\":\"partial\",\"method\":\"ping\""
            )
            .unwrap();
            host.input.as_mut().unwrap().flush().unwrap();
        }
        install(binary, &anchor);
        if index == 1 {
            // A legacy closure retains its original dispatch reservation. A
            // candidate may prepare, but cannot fence while the user is pending.
            wait_for(temp.path(), "stopped", 1);
            assert_eq!(events(temp.path(), "serving").len(), 1);
            host.send(&json!({"jsonrpc":"2.0","id":"ping","method":"ping"}));
            assert_eq!(host.receive()["id"], "ping");
            host.send(&json!({"jsonrpc":"2.0","id":pending["id"],"result":{"action":"decline"}}));
            assert_eq!(
                host.receive()["result"]["structuredContent"]["data"]["cancelled_by_user"],
                true
            );
            assert_eq!(events(temp.path(), "serving").len(), 1);
            fs::write(
                temp.path().join("user/mcp-faults/release-config_check"),
                b"release",
            )
            .unwrap();
            wait_fault(temp.path(), "settled", "config_check");
            assert_eq!(host.receive()["id"], "active");
        }
        let serving = wait_for(temp.path(), "serving", index + 1);
        let stopped = wait_for(temp.path(), "stopped", index + 1);
        assert_eq!(
            serving.iter().filter(|value| value["pid"] == pid).count(),
            0
        );
        let workers = serving
            .iter()
            .map(|value| value["worker"].as_str().unwrap())
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(workers.len(), index + 1);
        assert!(stopped.len() > index);
        if index == 2 {
            writeln!(host.input.as_mut().unwrap(), "}}").unwrap();
            host.input.as_mut().unwrap().flush().unwrap();
            assert_eq!(host.receive()["id"], "partial");
            let retry = json!({"name":"setup","arguments":{"adopt":true},"requestState":pending["result"]["requestState"],"inputResponses":{"confirmation":{"action":"decline"}}});
            assert_eq!(
                host.modern(retry.clone())["result"]["structuredContent"]["data"]["cancelled_by_user"],
                true
            );
            assert_eq!(host.modern(retry)["error"]["code"], -32602);
        }
        // Reuse the same public JSON-RPC ID across every generation.
        let result = host.call("config_check", json!({}));
        assert!(result["error"].is_null(), "{result}");
        assert!(
            result["result"]["structuredContent"].is_object(),
            "{result}"
        );
        assert_eq!(host.child.id(), pid);
        #[cfg(target_os = "macos")]
        {
            manager =
                run_after_worker_update(&mut host, temp.path(), &serving, &manager, index == 2);
            check_retained_owner(&mut host, &execution, &manager);
        }
        assert_eq!(
            host.call("docs_list", json!({}))["result"]["structuredContent"]["ok"],
            true
        );
    }
    host.close();
    wait_for(temp.path(), "stopped", 4);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "scripts/check-mcp-updates.mjs builds independent release identities"]
fn mcp_updates_independent_releases_update_manager_without_an_mcp_client() {
    let (temp, anchor, binaries) = release_fixture();
    let directory = temp.path();
    let _cleanup = ManagerCleanup {
        executable: anchor.clone(),
        directory: directory.into(),
    };
    let births = directory.join("births");
    fs::write(
        directory.join("hub.yml"),
        json!({"version":2,"services":{"web":{"kind":"process",
            "command":["/bin/sh","-c","printf '%s\\n' \"$$\" >> \"$1\"; exec /bin/sleep 300","fixture",births],
            "ready":{"exec":{"command":["/bin/test","-s",births]}}}}})
        .to_string(),
    )
    .unwrap();
    let mut old = Host::start(&anchor, directory);
    old.initialize();
    attach_review(&mut old, directory);
    let started = old.envelope(
        "process_run",
        json!({"targets":["web"],"workspace":"review","detach":true}),
    );
    assert_eq!(started["ok"], true, "{started}");
    let execution = started["data"]["execution"]["id"].as_str().unwrap();
    wait_workspace_state(&mut old, "running");
    let original_birth = fs::read(&births).unwrap();
    let mut manager = old.envelope("manager_status", json!({}));
    assert!(manager["data"]["manager_id"].is_string(), "{manager}");
    old.close();

    for binary in &binaries[1..] {
        install(binary, &anchor);
        manager = wait_for_installed_manager(directory, &anchor, &manager["data"]["manager_id"]);
        assert_eq!(manager["data"]["handover"]["phase"], "active", "{manager}");
        let blockers = manager["data"]["blockers"]["items"].as_array().unwrap();
        assert!(
            blockers
                .iter()
                .any(|item| item["id"] == execution && item["phase"] == "running"),
            "{manager}"
        );
        assert_eq!(fs::read(&births).unwrap(), original_birth);
    }
    let stopped = state_upgrade_cli(directory, &anchor)
        .args(["--json", "process", "stop", "--execution", execution])
        .output()
        .unwrap();
    assert!(
        stopped.status.success(),
        "{}",
        String::from_utf8_lossy(&stopped.stdout)
    );
}

#[cfg(target_os = "macos")]
fn wait_for_installed_manager(
    directory: &std::path::Path,
    anchor: &std::path::Path,
    predecessor: &Value,
) -> Value {
    let deadline = Instant::now() + WAIT;
    let successor = loop {
        let result = state_upgrade_cli(directory, anchor)
            .args(["manager", "status", "--json"])
            .output()
            .unwrap();
        let status: Value = serde_json::from_slice(&result.stdout).unwrap();
        if status["ok"] == true && &status["data"]["manager_id"] != predecessor {
            break status;
        }
        assert!(Instant::now() < deadline, "{status}");
        std::thread::sleep(Duration::from_millis(50));
    };
    let receipt: Value =
        serde_json::from_slice(&fs::read(directory.join("hub.mcp-update.json")).unwrap()).unwrap();
    assert_eq!(
        successor["data"]["binary_version"], receipt["build"],
        "{successor}"
    );
    successor
}

#[cfg(target_os = "macos")]
fn run_after_worker_update(
    host: &mut Host,
    directory: &std::path::Path,
    serving: &[Value],
    previous_manager: &Value,
    detach: bool,
) -> Value {
    // Each ownership mode can admit a new run after installation while the
    // original owner stays live.
    let (target, phase) = if detach {
        ("web", "running")
    } else {
        ("probe", "succeeded")
    };
    let launched = host.envelope(
        "process_run",
        json!({"targets":[target],"workspace":"review","detach":detach,"wait_ms":30_000}),
    );
    assert_eq!(launched["ok"], true, "{launched}");
    assert_eq!(launched["data"]["execution"]["phase"], phase, "{launched}");
    let receipt: Value =
        serde_json::from_slice(&fs::read(directory.join("hub.mcp-update.json")).unwrap()).unwrap();
    assert!(
        serving
            .iter()
            .any(|worker| worker["build"] == receipt["build"])
    );
    let status = host.envelope("manager_status", json!({}));
    assert_eq!(
        status["data"]["binary_version"], receipt["build"],
        "{status}"
    );
    assert_eq!(status["data"]["handover"]["phase"], "active", "{status}");
    assert_ne!(&status["data"]["manager_id"], previous_manager, "{status}");
    status["data"]["manager_id"].clone()
}

#[cfg(target_os = "macos")]
fn state_upgrade_fixture() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    use std::path::PathBuf;

    let binaries: Vec<PathBuf> = serde_json::from_str(
        &std::env::var("HUB_TEST_MCP_BINARIES").expect("use the state-upgrade campaign"),
    )
    .unwrap();
    let [source, successor]: [PathBuf; 2] = binaries.try_into().unwrap();
    let temp = fixture_directory();
    let directory = temp.path();
    let anchor = directory.join("hub");
    let births = directory.join("births");
    fs::write(
        directory.join("hub.yml"),
        json!({"version":2,"services":{"web":{"kind":"process",
            "command":["/bin/sh","-c","printf '%s\\n' \"$$\" >> \"$1\"; exec /bin/sleep 300","fixture",births],
            "ready":{"exec":{"command":["/bin/test","-s",births]}}}}})
        .to_string(),
    )
    .unwrap();
    install(&source, &anchor);
    (temp, anchor, successor)
}

#[cfg(target_os = "macos")]
fn state_format(directory: &std::path::Path) -> Value {
    let marker = directory.join(".hub/local/state/format.json");
    serde_json::from_slice::<Value>(&fs::read(marker).unwrap()).unwrap()["version"].clone()
}

#[cfg(target_os = "macos")]
fn source_state_format() -> u32 {
    std::env::var("HUB_TEST_MCP_SOURCE_STATE").map_or(18, |version| version.parse().unwrap())
}

#[cfg(target_os = "macos")]
fn trigger_state_upgrade(
    directory: &std::path::Path,
    anchor: &std::path::Path,
) -> std::process::Output {
    let checkout = directory.join("follow-up");
    fs::create_dir(&checkout).unwrap();
    state_upgrade_cli(directory, anchor)
        .args(["--json", "workspace", "attach", "follow-up"])
        .arg(&checkout)
        .output()
        .unwrap()
}

#[cfg(target_os = "macos")]
fn state_upgrade_cli(directory: &std::path::Path, anchor: &std::path::Path) -> Command {
    let mut command = Command::new(anchor);
    command
        .current_dir(directory)
        .env("HUB_TEST_USER_DIR", directory.join("user"));
    command
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "scripts/check-mcp-updates.mjs --state-upgrade builds separate state-format fixtures"]
fn mcp_state_upgrade_defers_while_a_foreground_client_needs_the_old_format() {
    assert_state_upgrade_defers(
        false,
        "foreground clients still need the source state format",
    );
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "scripts/check-mcp-updates.mjs --state-upgrade builds separate state-format fixtures"]
fn mcp_state_upgrade_defers_while_a_guard_needs_the_old_format() {
    assert_state_upgrade_defers(true, "running guards still need the source state format");
}

#[cfg(target_os = "macos")]
fn assert_state_upgrade_defers(detach: bool, reason: &str) {
    let (temp, anchor, successor) = state_upgrade_fixture();
    let directory = temp.path();
    let _cleanup = ManagerCleanup {
        executable: anchor.clone(),
        directory: directory.into(),
    };
    let mut old = Host::start(&anchor, directory);
    old.initialize();
    attach_review(&mut old, directory);
    let admitted = old.envelope(
        "process_run",
        json!({"targets":["web"],"workspace":"review","detach":detach}),
    );
    assert_eq!(admitted["ok"], true, "{admitted}");
    let execution = &admitted["data"]["execution"]["id"];
    assert!(execution.is_string(), "{admitted}");
    wait_workspace_state(&mut old, "running");
    let status = old.envelope("manager_status", json!({}));
    let predecessor = &status["data"]["manager_id"];
    assert!(predecessor.is_string(), "{status}");
    let births = directory.join("births");
    let original_birth = fs::read(&births).unwrap();
    install(&successor, &anchor);
    wait_fault(directory, "phase", "Replaced");
    let mutation = trigger_state_upgrade(directory, &anchor);
    assert!(
        !mutation.status.success(),
        "{}",
        String::from_utf8_lossy(&mutation.stdout)
    );
    let failure: Value = serde_json::from_slice(&mutation.stdout).unwrap();
    assert_eq!(failure["error"]["code"], "handover_deferred", "{failure}");
    assert_eq!(
        failure["error"]["context"]["request_sent"], false,
        "{failure}"
    );
    assert!(
        failure["error"]["context"]["message"]
            .as_str()
            .is_some_and(|message| message.contains(reason)),
        "{failure}"
    );
    assert_eq!(state_format(directory), source_state_format());
    check_retained_owner(&mut old, execution, predecessor);
    assert_eq!(fs::read(&births).unwrap(), original_birth);
    let missing = old.envelope("workspace_show", json!({"workspace":"follow-up"}));
    assert_eq!(missing["ok"], false, "{missing}");
    let stopped = state_upgrade_cli(directory, &anchor)
        .args([
            "--json",
            "process",
            "stop",
            "--execution",
            execution.as_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        stopped.status.success(),
        "{} {}",
        String::from_utf8_lossy(&stopped.stdout),
        String::from_utf8_lossy(&stopped.stderr)
    );
    old.close();
}

#[cfg(target_os = "macos")]
fn wait_workspace_state(host: &mut Host, state: &str) {
    let deadline = Instant::now() + WAIT;
    loop {
        let shown = host.call("workspace_show", json!({"workspace":"review"}));
        if shown["result"]["structuredContent"]["data"]["state"] == state {
            return;
        }
        assert!(Instant::now() < deadline, "{shown}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "scripts/check-mcp-updates.mjs --state-upgrade builds separate state-format fixtures"]
fn mcp_state_upgrade_hands_over_settled_manager_and_recovers_connection() {
    let (temp, anchor, successor) = state_upgrade_fixture();
    let directory = temp.path();
    let _cleanup = ManagerCleanup {
        executable: anchor.clone(),
        directory: directory.into(),
    };
    let mut old = Host::start(&anchor, directory);
    old.initialize();
    let original_worker = wait_for(directory, "serving", 1).pop().unwrap();
    let (execution, predecessor) = start_retained_owner(&mut old, directory);
    let stopped = old.envelope("process_stop", json!({"execution":execution}));
    assert_eq!(stopped["ok"], true, "{stopped}");
    wait_workspace_state(&mut old, "stopped");
    let source = source_state_format();
    assert_eq!(state_format(directory), source);
    let summary = json!({"workspace":"review","section":"summary"});
    let task = old.envelope("task_show", summary.clone());
    assert_eq!(task["ok"], true, "{task}");
    let goal = "Preserve the task through the upgrade";
    let saved = old.envelope(
        "task_update",
        json!({"workspace":"review","if_revision":task["data"]["revision"],"goal":goal}),
    );
    assert_eq!(saved["ok"], true, "{saved}");

    install(&successor, &anchor);
    wait_fault(directory, "phase", "Replaced");
    let workers = wait_for(directory, "serving", 2);
    let replacement = workers
        .iter()
        .find(|worker| worker["worker"] != original_worker["worker"])
        .unwrap();
    assert_eq!(replacement["frontend"], original_worker["frontend"]);
    wait_for_installed_manager(directory, &anchor, &predecessor);
    let mutation = trigger_state_upgrade(directory, &anchor);
    assert!(
        mutation.status.success(),
        "{} {}",
        String::from_utf8_lossy(&mutation.stdout),
        String::from_utf8_lossy(&mutation.stderr)
    );
    let target = state_format(directory).as_u64().unwrap();
    assert!(
        target > u64::from(source),
        "state format stayed at {target}"
    );

    let docs = old.envelope("docs_read", json!({"path":"upgrade-fixture.md"}));
    assert_eq!(docs["ok"], true, "{docs}");
    assert_eq!(docs["data"]["content"], "# Successor documentation\n");
    let listed = old.envelope("workspace_list", json!({}));
    assert_eq!(listed["ok"], true, "{listed}");
    assert!(
        listed["data"]["workspaces"]
            .as_array()
            .unwrap()
            .iter()
            .any(|workspace| { workspace["name"] == "follow-up" }),
        "{listed}"
    );
    let receipt: Value =
        serde_json::from_slice(&fs::read(directory.join("hub.mcp-update.json")).unwrap()).unwrap();
    let task = old.envelope("task_show", summary);
    assert_eq!(task["ok"], true, "{task}");
    assert_eq!(task["data"]["goal"], goal);
    let status = old.envelope("manager_status", json!({}));
    let manager = &status["data"];
    assert_ne!(manager["manager_id"], predecessor, "{status}");
    assert_eq!(manager["binary_version"], receipt["build"], "{status}");
    assert_eq!(manager["handover"]["phase"], "active", "{status}");
    let shown = old.envelope("workspace_show", json!({"workspace":"review"}));
    assert_eq!(shown["ok"], true, "{shown}");
    assert_eq!(shown["data"]["state"], "stopped", "{shown}");
    assert!(
        shown["data"]["executions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["id"] == execution),
        "{shown}"
    );
    old.close();
    wait_for(directory, "stopped", 2);
}

fn release_fixture() -> (
    tempfile::TempDir,
    std::path::PathBuf,
    Vec<std::path::PathBuf>,
) {
    let binaries: Vec<std::path::PathBuf> = serde_json::from_str(
        &std::env::var("HUB_TEST_MCP_BINARIES").expect("initialize release fixture"),
    )
    .expect("initialize release fixture");
    assert_eq!(binaries.len(), 3);
    let temp = fixture_directory();
    setup_fixture(temp.path());
    #[cfg(target_os = "macos")]
    fs::write(
        temp.path().join("hub.yml"),
        json!({"version":2,
            "commands":{"probe":{"command":["/usr/bin/true"]}},
            "services":{"web":{"kind":"process","command":["/bin/sleep","300"],
                "ready":{"exec":{"command":["/usr/bin/true"]}}}}
        })
        .to_string(),
    )
    .expect("initialize release fixture");
    let anchor = temp
        .path()
        .join(if cfg!(windows) { "hub.exe" } else { "hub" });
    install(&binaries[0], &anchor);
    (temp, anchor, binaries)
}

#[cfg(target_os = "macos")]
fn attach_review(host: &mut Host, directory: &std::path::Path) {
    let checkout = directory.join("review");
    fs::create_dir(&checkout).expect("fixture start retained owner");
    fs::copy(directory.join("hub.yml"), checkout.join("hub.yml"))
        .expect("fixture start retained owner");
    let attached = host.envelope("workspace_attach", json!({"name":"review","path":checkout}));
    assert_eq!(attached["ok"], true, "{attached}");
}

#[cfg(target_os = "macos")]
fn start_retained_owner(host: &mut Host, directory: &std::path::Path) -> (Value, Value) {
    attach_review(host, directory);
    let running = host.envelope(
        "process_run",
        json!({"targets":["web"],"workspace":"review"}),
    );
    assert_eq!(running["data"]["ready"], true, "{running}");
    let manager = host.envelope("manager_status", json!({}))["data"]["manager_id"].take();
    assert!(manager.is_string(), "{manager}");
    (running["data"]["execution"]["id"].clone(), manager)
}

#[cfg(target_os = "macos")]
fn check_retained_owner(host: &mut Host, execution: &Value, manager: &Value) {
    let revision =
        host.envelope("task_show", json!({"workspace":"review"}))["data"]["revision"].take();
    let edited = host.envelope(
        "task_note_add",
        json!({"workspace":"review","if_revision":revision,"text":"acme retained owner"}),
    );
    assert_eq!(edited["ok"], true, "{edited}");
    assert_eq!(
        host.envelope("manager_status", json!({}))["data"]["manager_id"],
        *manager
    );
    let command = host.envelope(
        "process_exec",
        json!({"workspace":"review","execution":execution,"command":["/bin/echo","still-owned"]}),
    );
    assert_eq!(command["data"]["exit_status"], 0, "{command}");
}

#[test]
fn mcp_updates_verified_installation_runs_commands_through_native_worker() {
    let temp = fixture_directory();
    let anchor = temp
        .path()
        .join(if cfg!(windows) { "hub.exe" } else { "hub" });
    fs::copy(env!("CARGO_BIN_EXE_hub"), &anchor).unwrap();
    let result = Command::new(&anchor)
        .arg("__mcp-installation")
        .arg(&anchor)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let receipt: Value = serde_json::from_slice(
        &fs::read(temp.path().join(if cfg!(windows) {
            "hub.exe.mcp-update.json"
        } else {
            "hub.mcp-update.json"
        }))
        .unwrap(),
    )
    .unwrap();
    assert!(std::path::Path::new(receipt["image"].as_str().unwrap()).is_file());
    let mut host = Host::start(&anchor, temp.path());
    let pid = host.child.id();
    host.send(&json!({"jsonrpc":"2.0","id":"init","method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"acme-host","version":"1"}}}));
    let initialized = host.receive();
    assert_eq!(
        initialized["result"]["serverInfo"]["name"], "hub",
        "{initialized}"
    );
    host.send(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
    for _ in 0..2 {
        let reply = host.call("config_check", json!({}));
        assert!(reply["result"]["structuredContent"].is_object(), "{reply}");
        assert!(reply["error"].is_null(), "{reply}");
    }
    let docs = host.call("docs_list", json!({}));
    assert_eq!(docs["result"]["structuredContent"]["ok"], true, "{docs}");
    assert_eq!(host.child.id(), pid);
    host.close();
}

#[test]
fn mcp_updates_frontend_death_releases_the_exact_worker_lease() {
    let temp = fixture_directory();
    let anchor = temp
        .path()
        .join(if cfg!(windows) { "hub.exe" } else { "hub" });
    install(std::path::Path::new(env!("CARGO_BIN_EXE_hub")), &anchor);
    let mut host = Host::start(&anchor, temp.path());
    let serving = wait_for(temp.path(), "serving", 1);
    let root =
        canonic_supervisor_kit::endpoint::Root::explicit(serving[0]["root"].as_str().unwrap())
            .unwrap();
    assert!(root.leased().unwrap());
    host.child.kill().unwrap();
    host.child.wait().unwrap();
    let until = Instant::now() + WAIT;
    while root.leased().unwrap() {
        assert!(
            Instant::now() < until,
            "worker retained its lease after authenticated frontend death"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    // Only this fixture's authenticated ephemeral worker directory is removed.
    fs::remove_dir_all(root.path().parent().unwrap().parent().unwrap()).unwrap();
}

#[test]
fn mcp_updates_stale_receipt_or_worker_startup_failure_serves_original_in_process() {
    for failure in ["version", "digest", "missing-image"] {
        let temp = fixture_directory();
        let anchor = temp
            .path()
            .join(if cfg!(windows) { "hub.exe" } else { "hub" });
        install(std::path::Path::new(env!("CARGO_BIN_EXE_hub")), &anchor);
        let receipt = temp.path().join(if cfg!(windows) {
            "hub.exe.mcp-update.json"
        } else {
            "hub.mcp-update.json"
        });
        let mut changed: Value = serde_json::from_slice(&fs::read(&receipt).unwrap()).unwrap();
        match failure {
            "version" => changed["build"] = json!("999.0.0"),
            "digest" => {
                changed["digest"] = json!("0".repeat(64));
                let store = std::path::Path::new(changed["image"].as_str().unwrap())
                    .parent()
                    .unwrap()
                    .parent()
                    .unwrap()
                    .to_path_buf();
                changed["image"] = json!(store.join("0".repeat(64)).join(if cfg!(windows) {
                    "hub.exe"
                } else {
                    "hub"
                }));
            }
            "missing-image" => fs::remove_file(changed["image"].as_str().unwrap()).unwrap(),
            _ => unreachable!(),
        }
        fs::write(receipt, serde_json::to_vec(&changed).unwrap()).unwrap();
        let mut host = Host::start(&anchor, temp.path());
        host.initialize();
        assert!(host.call("config_check", json!({}))["result"]["structuredContent"].is_object());
        assert_eq!(
            host.call("docs_list", json!({}))["result"]["structuredContent"]["ok"],
            true
        );
        host.close();
        assert_eq!(events(temp.path(), "serving"), [] as [Value; 0]);
    }
}

#[cfg(target_os = "macos")]
struct ManagerCleanup {
    executable: std::path::PathBuf,
    directory: std::path::PathBuf,
}
#[cfg(target_os = "macos")]
impl Drop for ManagerCleanup {
    fn drop(&mut self) {
        let _ = Command::new(&self.executable)
            .args(["--json", "manager", "drain"])
            .current_dir(&self.directory)
            .env("HUB_TEST_USER_DIR", self.directory.join("user"))
            .output();
    }
}
