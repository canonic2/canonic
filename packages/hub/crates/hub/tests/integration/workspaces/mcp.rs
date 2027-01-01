//! `hub mcp serve` driven as a host drives it: handshake, results, confirmation.

use super::*;
use std::process::{ChildStdin, ExitStatus};

mod human_input;
mod task_context;

/// Bounds every wait for the server.
const WAIT: Duration = Duration::from_secs(30);

#[cfg(unix)]
#[test]
fn mcp_proxy_connect_requires_private_configuration_for_hosted_delivery() {
    let project = tempfile::tempdir().unwrap();
    let mut client = Client::start(&project.path().join("state"), project.path(), json!({}));
    let reply = client.call(
        "proxy_connect",
        json!({"remote_project":"acme","workspace":"demo","services":["events"]}),
    );
    assert_eq!(reply["error"]["code"], "private_config_required", "{reply}");
    assert!(client.close().success());
}

#[test]
fn mcp_report_list_accepts_whole_json_numbers_and_refuses_overflow() {
    let project = tempfile::tempdir().unwrap();
    let mut client = Client::start(&project.path().join("state"), project.path(), json!({}));
    let call = |client: &mut Client, arguments| client.call("report_list", arguments);
    let floating = call(
        &mut client,
        json!({"project":project.path(),"since":1.0,"before":2.0,"limit":1.0}),
    );
    assert_eq!(floating["ok"], true, "{floating}");
    assert_eq!(floating["data"]["items"], json!([]), "{floating}");
    let overflow = call(&mut client, json!({"project":project.path(),"since":1e30}));
    assert_eq!(overflow["error"]["code"], "invalid_arguments", "{overflow}");
    assert_eq!(
        call(&mut client, json!({"project":project.path()}))["ok"],
        true
    );
    assert!(client.close().success());
}

#[test]
fn mcp_report_views_summarize_compare_and_score_without_writing() {
    let project = tempfile::tempdir().unwrap();
    let mut client = Client::start(&project.path().join("state"), project.path(), json!({}));
    let root = project.path();
    let summary = client.call(
        "report_summary",
        json!({"project":root,"last":"7d","group_by":["agent","day"],"sort":"runs","top":2.0}),
    );
    assert_eq!(summary["ok"], true, "{summary}");
    assert_eq!(summary["data"]["health"]["reports"], 0, "{summary}");
    assert_eq!(
        summary["data"]["group_by"],
        json!(["agent", "day"]),
        "{summary}"
    );
    assert_eq!(
        summary["data"]["warnings"][0]["code"], "no_matches",
        "{summary}"
    );
    let compare = client.call(
        "report_compare",
        json!({"project":root,"by":["agent","claude","codex"],"breakdown":"skill"}),
    );
    assert_eq!(compare["data"]["split"]["dimension"], "agent", "{compare}");
    let windows = client.call("report_compare", json!({"project":root,"window":"1d"}));
    assert_eq!(windows["data"]["split"]["mode"], "time", "{windows}");
    let benchmark = client.call(
        "report_benchmark",
        json!({"project":root,"since":1_700_000_000,"baseline_before":1_700_000_000,"max_token_regression_pct":10}),
    );
    assert_eq!(benchmark["data"]["check"]["enforced"], false, "{benchmark}");
    let overlapping = client.call(
        "report_benchmark",
        json!({"project":root,"baseline_before":1_700_000_000,"max_token_regression_pct":10}),
    );
    assert_eq!(
        overlapping["error"]["code"], "invalid_arguments",
        "{overlapping}"
    );
    let crossing = client.call(
        "report_compare",
        json!({"project":root,"baseline_since":100,"baseline_before":300,"candidate_since":200}),
    );
    assert_eq!(crossing["error"]["code"], "invalid_arguments", "{crossing}");
    for (tool, arguments) in [
        ("report_compare", json!({"project":root})),
        (
            "report_compare",
            json!({"project":root,"by":["agent","claude","codex"],"window":"1d"}),
        ),
        (
            "report_summary",
            json!({"project":root,"since":1,"last":"1h"}),
        ),
        ("report_summary", json!({"project":root,"top":17})),
        (
            "report_benchmark",
            json!({"project":root,"max_latency_regression_pct":5}),
        ),
    ] {
        let refused = client.call(tool, arguments.clone());
        assert_eq!(
            refused["error"]["code"], "invalid_arguments",
            "{tool} {arguments} {refused}"
        );
    }
    // Reading reports creates no report store.
    assert!(!root.join(".hub/local/state/run-reports").exists());
    assert!(client.close().success());
}

#[cfg(target_os = "macos")]
#[test]
fn mcp_workspace_tasks_keep_their_existing_contract() {
    let manager = Manager::new();
    manager.attach();
    let borrowed = manager.temp().join("deferred-directory");
    fs::create_dir(&borrowed).unwrap();
    let mut client = Client::start(&manager.root, &manager.checkout, json!({}));
    let args = json!({"name":"deferred-workspace", "path":borrowed, "deferred":true});
    let call = json!({"name":"workspace_attach", "arguments":args});
    let refused = client.modern("tools/call", call.clone());
    assert_eq!(refused["error"]["code"], -32021, "{refused}");
    let created = client.tasks("tools/call", call);
    assert_eq!(created["result"]["resultType"], "task", "{created}");
    let id = created["result"]["taskId"].as_str().unwrap();
    let input = client.tasks("tasks/update", json!({"taskId":id, "inputResponses":{}}));
    assert_eq!(input["error"]["code"], -32602, "{input}");
    let result = client.agent_result(id);
    assert_eq!(
        result["data"]["operation"]["phase"], "succeeded",
        "{result}"
    );
    let ordinary = client.call("workspace_show", json!({"workspace":"deferred-workspace"}));
    assert_eq!(ordinary["data"]["name"], "deferred-workspace", "{ordinary}");
    assert!(client.close().success());
}

#[cfg(target_os = "macos")]
#[test]
fn mcp_report_links_use_task_project_and_admission_keeps_resume() {
    let target = Manager::new();
    target.attach();
    let tools = target.temp().join("report-fixtures");
    fs::create_dir(&tools).unwrap();
    let codex = tools.join("codex");
    fs::write(&codex, include_str!("../../fixtures/agent-relay-host.py")).unwrap();
    fs::set_permissions(&codex, fs::Permissions::from_mode(0o700)).unwrap();
    let path = format!("{}:/usr/bin:/bin", tools.display());
    let mut caller = Client::start_with_env(&target.root, &target.checkout, &[("PATH", &path)]);
    let answer = |caller: &mut Client, call: Value| {
        let id = caller.agent_task(call["arguments"].clone());
        let interim =
            caller.wait_agent_task(&id, |snapshot| snapshot["status"] == "input_required");
        let key = interim["inputRequests"]
            .as_object()
            .unwrap()
            .keys()
            .next()
            .unwrap();
        let update = caller.tasks(
            "tasks/update",
            json!({"taskId":id,
            "inputResponses":{key:{"action":"accept","content":{"label":"fixture answer"}}}}),
        );
        assert_eq!(update["result"]["resultType"], "complete", "{update}");
        let settled = caller.agent_result(&id);
        let result = &settled["data"];
        assert_eq!(result["outcome"], "completed", "{settled}");
        result.clone()
    };
    let first = answer(
        &mut caller,
        json!({"name":"agent_run","arguments":{
            "kind":"codex","prompt":"Ask for the fixture label","measure":true
        }}),
    );
    let unrelated = tempfile::tempdir().unwrap();
    let mut inspector = Client::start(&unrelated.path().join("state"), unrelated.path(), json!({}));
    let task = inspector.call(
        "task_show",
        json!({
            "project":target.project, "workspace":first["workspace_id"], "section":"summary"
        }),
    );
    let links = &task["data"]["reports"];
    assert_eq!(links["tool"], "report_list", "{task}");
    let page = inspector.call("report_list", links["arguments"].clone());
    assert_eq!(page["data"]["items"][0]["id"], first["report_id"], "{page}");
    assert!(inspector.close().success());

    fs::write(
        target.project.join("hub.yml"),
        "version: 2\nreporting:\n  measure_by_default: true\n",
    )
    .unwrap();
    let reports = target.root.join("run-reports");
    fs::rename(&reports, target.root.join("retained-reports")).unwrap();
    fs::write(reports, "This fixture cannot be opened as a directory.").unwrap();
    let mut follow_up = json!({"name":"agent_run","arguments":{
        "kind":"codex","prompt":"Ask again","resume":first["resume"],"measure":true
    }});
    let id = caller.agent_task(follow_up["arguments"].clone());
    let refused = caller.agent_result(&id);
    let error = &refused["error"]["code"];
    assert!(
        error.is_string() && error != "agent_relay_resume",
        "{refused}"
    );
    follow_up["arguments"]
        .as_object_mut()
        .unwrap()
        .remove("measure");
    let degraded = answer(&mut caller, follow_up);
    assert_eq!(degraded["report_status"], "unavailable", "{degraded}");
    assert_eq!(degraded["report_error"], error.clone(), "{degraded}");
    assert!(caller.close().success());
}

#[test]
fn a_deleted_working_directory_is_named_and_explicit_selection_still_works() {
    let manager = Manager::new();
    manager.attach();
    let session = manager.temp().join("deleted-session");
    fs::create_dir(&session).unwrap();
    let mut client = Client::start(&manager.root, &session, json!({}));
    fs::remove_dir(&session).unwrap();

    let refused = client.call("task_show", json!({}));
    assert_eq!(
        refused["error"]["code"], "working_directory_unavailable",
        "{refused}"
    );
    let project = &manager.project;
    let refused = client.call("task_show", json!({"project":project}));
    assert_eq!(
        refused["error"]["code"], "working_directory_unavailable",
        "{refused}"
    );
    let shown = client.call("task_show", json!({"project":project,"workspace":"acme"}));
    assert_eq!(shown["ok"], true, "{shown}");
    let listed = client.call("workspace_list", json!({"project":project}));
    assert_eq!(listed["ok"], true, "{listed}");
    assert!(client.close().success());
}

#[cfg(target_os = "linux")]
#[test]
fn mcp_agent_start_on_linux_returns_a_terminal_handoff() {
    let manager = Manager::new();
    manager.attach();
    let mut client = Client::start(&manager.root, &manager.checkout, json!({}));
    let result = client.call(
        "agent_start",
        json!({"kind":"claude","prompt":"Review the task"}),
    );
    assert_eq!(result["ok"], true, "{result}");
    assert_eq!(result["data"]["outcome"], "requires_terminal", "{result}");
    assert_eq!(result["data"]["prompt"], "Review the task", "{result}");
    assert!(result["data"]["execution"].is_null(), "{result}");
    let read = client.call(
        "agent_terminal_read",
        json!({"execution":"1234567890abcdef1234567890abcdef"}),
    );
    assert_eq!(read["error"]["code"], "unsupported_platform", "{read}");
    assert!(client.close().success());
}

/// A host connected to one `hub mcp serve` process.
pub(crate) struct Client {
    child: Child,
    input: Option<ChildStdin>,
    lines: mpsc::Receiver<Value>,
    next: u64,
}

impl Client {
    /// Starts `hub mcp serve` in `cwd` and initializes with `capabilities`.
    pub(crate) fn start(root: &Path, cwd: &Path, capabilities: Value) -> Self {
        let mut client = Self::uninitialized(root, cwd);
        client.initialize("2025-11-25", capabilities);
        client
    }

    /// Starts `hub mcp serve` in `cwd`, which selects the project; `root` is
    /// that project's state, or a path no project owns.
    fn uninitialized(root: &Path, cwd: &Path) -> Self {
        Self::launch(root, cwd, None)
    }

    fn launch(root: &Path, cwd: &Path, home: Option<&Path>) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_hub"));
        if let Some(home) = home {
            command
                .env("HOME", home)
                .env("CODEX_HOME", home.join(".codex"))
                .env("XDG_CONFIG_HOME", home.join("config"));
        }
        Self::launch_command(root, cwd, command)
    }

    #[cfg(target_os = "macos")]
    pub(in crate::workspaces) fn start_with_env(
        root: &Path,
        cwd: &Path,
        environment: &[(&str, &str)],
    ) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_hub"));
        command.envs(environment.iter().copied());
        Self::start_command(root, cwd, command)
    }

    #[cfg(target_os = "macos")]
    pub(in crate::workspaces) fn start_with_env_and_capabilities(
        root: &Path,
        cwd: &Path,
        environment: &[(&str, &str)],
        capabilities: Value,
    ) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_hub"));
        command.envs(environment.iter().copied());
        let mut client = Self::launch_command(root, cwd, command);
        client.initialize("2025-11-25", capabilities);
        client
    }

    /// Starts an MCP client using the caller's prepared Hub command.
    pub(super) fn start_command(root: &Path, cwd: &Path, command: Command) -> Self {
        let mut client = Self::launch_command(root, cwd, command);
        client.initialize("2025-11-25", json!({}));
        client
    }

    pub(super) fn launch_command(root: &Path, cwd: &Path, mut command: Command) -> Self {
        let user = if root.ends_with(".hub/local/state") {
            user_dir(root)
        } else {
            root.with_file_name("u")
        };
        let mut child = command
            .env("HUB_TEST_USER_DIR", user)
            .args(["mcp", "serve"])
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn hub mcp");
        let stdout = child.stdout.take().expect("protocol output");
        let (sender, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { return };
                let value = serde_json::from_str(&line)
                    .unwrap_or_else(|_| json!({"corrupt_protocol_line": line}));
                if sender.send(value).is_err() {
                    return;
                }
            }
        });
        Self {
            input: child.stdin.take(),
            child,
            lines,
            next: 0,
        }
    }

    pub(super) fn initialize(&mut self, version: &str, capabilities: Value) -> Value {
        let mut initialize = json!({"jsonrpc":"2.0","id":"init","method":"initialize","params":{
            "protocolVersion":"2025-11-25","clientInfo":{"name":"acme-host","version":"1.0"}}});
        initialize["params"]["capabilities"] = capabilities;
        initialize["params"]["protocolVersion"] = json!(version);
        self.send(&initialize);
        let reply = self.recv();
        assert_eq!(reply["result"]["serverInfo"]["name"], "hub", "{reply}");
        self.send(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
        reply
    }

    pub(in crate::workspaces) fn modern(&mut self, method: &str, mut params: Value) -> Value {
        self.modern_with(method, &mut params, &json!({"elicitation":{"form":{}}}))
    }

    fn modern_with(&mut self, method: &str, params: &mut Value, capabilities: &Value) -> Value {
        self.next += 1;
        params["_meta"] = json!({
            canonic_mcp_kit::modern::VERSION_KEY:canonic_mcp_kit::modern::PROTOCOL_VERSION,
            canonic_mcp_kit::modern::CAPABILITIES_KEY:capabilities,
            canonic_mcp_kit::modern::CLIENT_KEY:{"name":"acme-host","version":"1.0"}
        });
        self.send(&json!({"jsonrpc":"2.0","id":self.next,"method":method,"params":params}));
        let reply = self.recv();
        assert_eq!(reply["id"], self.next, "{reply}");
        reply
    }

    #[cfg(target_os = "macos")]
    pub(in crate::workspaces) fn tasks(&mut self, method: &str, mut params: Value) -> Value {
        let until = Instant::now() + WAIT;
        let capabilities = json!({
            "elicitation":{"form":{}},"extensions":{"io.modelcontextprotocol/tasks":{}}
        });
        loop {
            let reply = self.modern_with(method, &mut params, &capabilities);
            if reply["error"]["data"]["retryable"] != true {
                return reply;
            }
            assert!(Instant::now() < until, "Task tracking stayed busy: {reply}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    #[cfg(target_os = "macos")]
    pub(in crate::workspaces) fn agent_task(&mut self, arguments: Value) -> String {
        let mut call = json!({"name":"agent_run"});
        call["arguments"] = arguments;
        let reply = self.tasks("tools/call", call);
        assert_eq!(reply["result"]["resultType"], "task", "{reply}");
        reply["result"]["taskId"].as_str().unwrap().to_owned()
    }

    #[cfg(target_os = "macos")]
    pub(in crate::workspaces) fn wait_agent_task(
        &mut self,
        id: &str,
        ready: impl Fn(&Value) -> bool,
    ) -> Value {
        let until = Instant::now() + WAIT;
        loop {
            let reply = self.tasks("tasks/get", json!({"taskId":id}));
            let snapshot = &reply["result"];
            assert_eq!(snapshot["resultType"], "complete", "{reply}");
            if ready(snapshot) {
                return snapshot.clone();
            }
            assert!(
                matches!(
                    snapshot["status"].as_str(),
                    Some("working" | "input_required")
                ),
                "{reply}"
            );
            assert!(Instant::now() < until, "Task {id} stayed pending: {reply}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    #[cfg(target_os = "macos")]
    pub(in crate::workspaces) fn agent_result(&mut self, id: &str) -> Value {
        let terminal = self.wait_agent_task(id, |snapshot| snapshot["status"] == "completed");
        terminal["result"]["structuredContent"].clone()
    }

    pub(super) fn send(&mut self, message: &Value) {
        let input = self.input.as_mut().expect("input is open");
        writeln!(input, "{message}").expect("write protocol input");
        input.flush().expect("flush protocol input");
    }

    pub(crate) fn recv(&self) -> Value {
        let message = self
            .lines
            .recv_timeout(WAIT)
            .expect("a server message before the wait bound");
        assert!(message.get("corrupt_protocol_line").is_none(), "{message}");
        message
    }

    /// Sends a tool call and returns its request ID.
    pub(crate) fn request(&mut self, name: &str, arguments: Value) -> u64 {
        self.next += 1;
        let mut call =
            json!({"jsonrpc":"2.0","id":self.next,"method":"tools/call","params":{"name":name}});
        call["params"]["arguments"] = arguments;
        self.send(&call);
        self.next
    }

    /// Calls a tool and returns its structured envelope.
    pub(super) fn call(&mut self, name: &str, arguments: Value) -> Value {
        let id = self.request(name, arguments);
        self.result(id)
    }

    /// The structured envelope of request `id`, skipping notifications.
    pub(crate) fn result(&self, id: u64) -> Value {
        loop {
            let message = self.recv();
            if message["id"] == id {
                let result = &message["result"];
                assert_eq!(
                    result["isError"],
                    result["structuredContent"]["ok"] != true,
                    "{message}"
                );
                return result["structuredContent"].clone();
            }
            assert!(
                message.get("method").is_some(),
                "unexpected reply: {message}"
            );
        }
    }

    /// Answers a confirmation request with `action`.
    pub(crate) fn answer(&mut self, request: &Value, action: &str) {
        let mut reply = json!({"jsonrpc":"2.0","result":{"action":action}});
        reply["id"] = request["id"].clone();
        self.send(&reply);
    }

    /// Closes the input and waits for the server to exit.
    pub(crate) fn close(mut self) -> ExitStatus {
        self.input = None;
        let deadline = Instant::now() + WAIT;
        loop {
            if let Some(status) = self.child.try_wait().expect("observe hub mcp") {
                return status;
            }
            assert!(Instant::now() < deadline, "hub mcp did not exit");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}

use crate::cli::short_temp as setup_fixture;

#[test]
fn setup_fails_closed_in_hosts_without_confirmation() {
    let temp = setup_fixture();
    let server = temp.path().canonicalize().unwrap();
    let project = server.join("selected project");
    let home = server.join("home");
    fs::create_dir(&home).unwrap();
    let source = project.join("custom config");
    let marker = source.join("config.yml");
    fs::create_dir_all(source.join("mcp")).unwrap();
    fs::write(&marker, "schema_version: 1\n").unwrap();
    fs::write(
        source.join("mcp/acme.yml"),
        "schema_version: 1\nconnection:\n  transport: stdio\n  command: acme-mcp\n",
    )
    .unwrap();
    let state = project.join(".hub/local/agent-config");
    let mut client = Client::launch(&server.join("absent-state"), &server, Some(&home));
    client.initialize("2025-11-25", json!({}));
    let setup = client.call("setup", json!({"project":project,"agent_config":marker,"agents":["codex"],"repair_hooks":true,"adopt":true}));
    assert_eq!(
        setup["error"]["code"], "confirmation_unavailable",
        "{setup}"
    );
    assert!(!state.exists());
    let message = setup["error"]["context"]["message"].as_str().unwrap();
    assert!(message.contains("MCP confirmation prompts"), "{message}");
    let command = format!(
        "hub --project '{}' setup --agent-config '{}' --agent codex",
        project.display(),
        marker.display()
    );
    assert!(
        message.contains(&format!("`{command} --adopt --repair-hooks`")),
        "{message}"
    );
    // With a saved choice and no arguments, the unavailable form still
    // publishes nothing.
    fs::create_dir_all(&state).unwrap();
    fs::write(
        state.join("receipts.json"),
        json!({"schema_version":1,"next_sequence":0,"agents":["codex"],"entries":{}}).to_string(),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for directory in [state.clone(), project.join(".hub/local")] {
            fs::set_permissions(directory, fs::Permissions::from_mode(0o700)).unwrap();
        }
        fs::set_permissions(
            state.join("receipts.json"),
            fs::Permissions::from_mode(0o600),
        )
        .unwrap();
    }
    let saved = client.call(
        "setup",
        json!({"project":project,"agent_config":marker,"repair_hooks":true}),
    );
    assert_eq!(
        saved["error"]["code"], "confirmation_unavailable",
        "{saved}"
    );
    let message = saved["error"]["context"]["message"].as_str().unwrap();
    assert!(
        message.contains(&format!("`{command} --repair-hooks`")),
        "{message}"
    );
    assert!(!state.join("operations").exists());
    assert!(!project.join(".codex/config.toml").exists());
    assert!(!project.join("hub.yml").exists());
    assert!(!server.join(".hub").exists());
    let personal = client.call("setup", json!({"scope":"user","agents":["codex"]}));
    assert_eq!(
        personal["error"]["code"], "confirmation_unavailable",
        "{personal}"
    );
    let message = personal["error"]["context"]["message"].as_str().unwrap();
    assert!(
        message.contains("`hub setup --scope user --agent codex`"),
        "{message}"
    );
    assert!(!home.join(".hub/config.yml").exists());
    assert!(!home.join(".codex/config.toml").exists());
    assert!(client.close().success());
}

#[test]
fn setup_preview_uses_the_same_per_server_layout_as_the_cli() {
    let temp = setup_fixture();
    let project = temp.path().canonicalize().unwrap();
    let home = project.join("home");
    fs::create_dir(&home).unwrap();
    fs::create_dir_all(project.join(".hub/local/mcp")).unwrap();
    let marker = project.join(".hub/config.yml");
    let local = project.join(".hub/local/config.yml");
    let server = project.join(".hub/local/mcp/acme.yml");
    let schema = "schema_version: 1\n";
    let old = "schema_version: 1\nmcp:\n  acme:\n    agents: [codex]\n";
    fs::write(&marker, schema).unwrap();
    fs::write(&local, schema).unwrap();
    fs::write(&server, "schema_version: 1\nconnection: {transport: stdio, command: acme}\nagents: [codex]\npermissions: {tools: {status: allow}}\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for path in [&local, &server] {
            fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
        }
        fs::set_permissions(
            project.join(".hub/local"),
            fs::Permissions::from_mode(0o700),
        )
        .unwrap();
    }
    let mut client = Client::launch(&project.join("absent-state"), &project, Some(&home));
    client.initialize("2025-11-25", json!({}));
    let mut preview = || {
        let mcp = client.call("setup_preview", json!({"agents":["codex"],"details":true}));
        let output = Command::new(env!("CARGO_BIN_EXE_hub"))
            .current_dir(&project)
            .env("HOME", &home)
            .env("CODEX_HOME", home.join(".codex"))
            .env("HUB_TEST_USER_DIR", project.join("absent-state"))
            .args([
                "setup",
                "--agent",
                "codex",
                "--dry-run",
                "--details",
                "--json",
            ])
            .output()
            .unwrap();
        let cli: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert!(!project.join(".codex/config.toml").exists());
        [cli, mcp]
    };
    for result in preview() {
        assert_eq!(result["ok"], true, "{result}");
        assert!(
            result["data"]["permission_notices"]
                .to_string()
                .contains("acme: confirm Allow"),
            "{result}"
        );
    }
    for path in [&marker, &local] {
        fs::write(path, old).unwrap();
        for result in preview() {
            assert_eq!(result["ok"], false, "{result}");
            assert!(
                result.to_string().contains("unknown field `mcp`"),
                "{result}"
            );
        }
        fs::write(path, schema).unwrap();
    }
    assert!(client.close().success());
}

#[test]
fn setup_reports_an_open_legacy_prompt_and_keeps_it_answerable() {
    let temp = setup_fixture();
    let project = temp.path().canonicalize().unwrap();
    let home = project.join("home");
    fs::create_dir(&home).unwrap();
    fs::create_dir_all(project.join(".hub/mcp")).unwrap();
    fs::write(project.join(".hub/config.yml"), "schema_version: 1\n").unwrap();
    fs::write(
        project.join(".hub/mcp/acme.yml"),
        "schema_version: 1\nconnection:\n  transport: stdio\n  command: acme-mcp\n",
    )
    .unwrap();
    let mut client = Client::launch(&project.join("absent-state"), &project, Some(&home));
    client.initialize("2025-11-25", json!({"elicitation":{"form":{}}}));
    let first = client.request("setup", json!({"agents":["codex"]}));
    let question = client.recv();
    assert_eq!(question["method"], "elicitation/create", "{question}");
    let second = client.request("setup", json!({"agents":["codex"]}));
    let busy = client.recv();
    assert_eq!(busy["id"], second, "{busy}");
    assert_eq!(busy["error"]["code"], -32000, "{busy}");
    assert_eq!(
        busy["error"]["data"],
        json!({"code":"human_input_busy","requestId":first}),
        "{busy}"
    );
    let destination = project.join(".codex/config.toml");
    assert!(!destination.exists());
    client.answer(&question, "accept");
    assert_eq!(client.result(first)["ok"], true);
    assert!(
        fs::read_to_string(destination)
            .unwrap()
            .contains("acme-mcp")
    );
    assert!(client.close().success());
}

#[test]
fn setup_confirms_through_legacy_and_modern_hosts_without_a_workspace() {
    for modern in [false, true] {
        let temp = setup_fixture();
        let project = temp.path().canonicalize().unwrap();
        fs::create_dir_all(project.join(".hub/local/agent-config")).unwrap();
        fs::create_dir(project.join(".hub/mcp")).unwrap();
        fs::create_dir(project.join(".codex")).unwrap();
        fs::write(project.join(".hub/config.yml"), "schema_version: 1\n").unwrap();
        fs::write(
            project.join(".hub/mcp/acme.yml"),
            "schema_version: 1\nconnection:\n  transport: stdio\n  command: acme-mcp\n",
        )
        .unwrap();
        // This checkout has selected Codex; no native entry has been published.
        fs::write(
            project.join(".hub/local/agent-config/receipts.json"),
            json!({
                "schema_version":1,"next_sequence":0,"agents":["codex"],"entries":{}
            })
            .to_string(),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for path in [
                project.join(".hub/local"),
                project.join(".hub/local/agent-config"),
            ] {
                fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
            }
            fs::set_permissions(
                project.join(".hub/local/agent-config/receipts.json"),
                fs::Permissions::from_mode(0o600),
            )
            .unwrap();
        }
        let destination = project.join(".codex/config.toml");
        fs::write(&destination, "model = \"acme\"\n").unwrap();
        let home = project.join("home");
        fs::create_dir(&home).unwrap();
        let mut client = Client::launch(&project.join("absent-state"), &project, Some(&home));
        client.initialize("2025-11-25", json!({"elicitation":{"form":{}}}));
        let preview = client.call("setup_preview", json!({"adopt":true}));
        assert_eq!(preview["ok"], true, "{preview}");
        assert_eq!(
            fs::read_to_string(&destination).unwrap(),
            "model = \"acme\"\n"
        );
        for action in ["decline", "accept"] {
            let result = if modern {
                let asked = client.modern(
                    "tools/call",
                    json!({"name":"setup","arguments":{"adopt":true}}),
                );
                assert_eq!(asked["result"]["resultType"], "input_required", "{asked}");
                let retry = json!({"name":"setup","arguments":{"adopt":true},"requestState":asked["result"]["requestState"],"inputResponses":{"confirmation":{"action":action}}});
                let answered = client.modern("tools/call", retry.clone());
                assert_eq!(client.modern("tools/call", retry)["error"]["code"], -32602);
                answered["result"]["structuredContent"].clone()
            } else {
                let id = client.request("setup", json!({"adopt":true}));
                let question = client.recv();
                assert_eq!(question["method"], "elicitation/create", "{question}");
                client.answer(&question, action);
                client.result(id)
            };
            assert_eq!(result["ok"], true, "{result}");
            let content = fs::read_to_string(&destination).unwrap();
            if action == "decline" {
                assert_eq!(result["data"]["cancelled_by_user"], true);
                assert_eq!(content, "model = \"acme\"\n");
            } else {
                assert!(content.contains("acme-mcp"), "{content}");
                assert!(content.contains("model = \"acme\""));
            }
        }
        // The saved choice republishes with nothing left to change.
        let unchanged = client.call("setup", json!({}));
        assert_eq!(unchanged["ok"], true, "{unchanged}");
        assert_eq!(unchanged["data"], json!({"state":"unchanged"}));
        assert_eq!(
            client.call("setup_preview", json!({}))["data"],
            unchanged["data"]
        );
        let minimal = client.call("setup_preview", json!({"compact":true}));
        assert_eq!(minimal["data"], json!({"state":"unchanged"}));
        let applied = client.call("setup", json!({"compact":true}));
        assert_eq!(applied["data"], minimal["data"]);
        let full = client.call("setup_preview", json!({"compact":false}));
        assert_eq!(full["data"]["root"], json!(project));
        assert!(unchanged.to_string().len() < full.to_string().len());
        assert!(client.close().success());
        assert!(project.join(".hub/local/state").exists());
        assert!(project.join("hub.yml").exists());
    }
}

#[test]
fn setup_selection_refuses_when_the_reviewed_marker_moves() {
    let temp = setup_fixture();
    let project = temp.path().canonicalize().unwrap();
    let marker = project.join(".hub/config.yml");
    let replacement = project.join(".config/hub/config.yml");
    fs::create_dir_all(marker.parent().unwrap()).unwrap();
    fs::create_dir_all(replacement.parent().unwrap()).unwrap();
    fs::write(&marker, "schema_version: 1\n").unwrap();
    let mut client = Client::start(&project.join("absent-state"), &project, json!({}));
    let args = json!({"select":true});
    let asked = client.modern("tools/call", json!({"name":"setup","arguments":args}));
    assert_eq!(asked["result"]["resultType"], "input_required", "{asked}");
    fs::rename(&marker, &replacement).unwrap();
    let response = client.modern(
        "tools/call",
        json!({"name":"setup","arguments":args,
        "requestState":asked["result"]["requestState"],
        "inputResponses":{"selection":{"action":"accept","content":{"agents":["codex"]}}}}),
    );
    let refused = &response["result"]["structuredContent"];
    assert_eq!(refused["error"]["code"], "selection_changed", "{response}");
    assert!(!project.join(".codex/config.toml").exists());
    assert!(!project.join("hub.yml").exists());
    assert!(client.close().success());
}

#[test]
fn scoped_setup_reports_named_approvals_after_confirmation() {
    use std::fmt::Write as _;

    let temp = setup_fixture();
    let project = temp.path().canonicalize().unwrap();
    let home = project.join("home");
    let state = project.join("absent-state");
    let sources = project.join(".hub/mcp");
    let destination = project.join(".codex/config.toml");
    fs::create_dir(&home).unwrap();
    fs::create_dir_all(&sources).unwrap();
    fs::write(project.join(".hub/config.yml"), "schema_version: 1\n").unwrap();
    let mut client = Client::launch(&state, &project, Some(&home));
    client.initialize("2025-11-25", json!({"elicitation":{"form":{}}}));
    let initial = client.request("setup", json!({"agents":["codex"]}));
    let form = client.recv();
    client.answer(&form, "accept");
    assert_eq!(client.result(initial)["ok"], true);
    let before = fs::read(&destination).unwrap();

    let tools: Vec<_> = (0..11).map(|index| format!("read_{index}")).collect();
    let mut definition = String::from(
        "schema_version: 1\nconnection: {transport: stdio, command: acme-mcp}\npermissions:\n  agents: [codex]\n  default: ask\n  tools:\n",
    );
    for tool in &tools {
        writeln!(definition, "    {tool}: allow").unwrap();
    }
    fs::write(sources.join("acme.yml"), definition).unwrap();
    import_setup_catalog(&project, &home, "acme", &tools);

    let arguments = json!({"servers":["acme"]});
    let mut without_forms = Client::launch(&state, &project, Some(&home));
    without_forms.initialize("2025-11-25", json!({}));
    let refused = without_forms.call("setup", arguments.clone());
    assert_eq!(
        refused["error"]["code"], "confirmation_unavailable",
        "{refused}"
    );
    assert!(
        refused["error"]["context"]["message"]
            .as_str()
            .unwrap()
            .contains("setup --server acme"),
        "{refused}"
    );
    assert_eq!(fs::read(&destination).unwrap(), before);
    assert!(without_forms.close().success());

    let pending = client.request("setup", arguments.clone());
    let form = client.recv();
    assert_eq!(form["method"], "elicitation/create", "{form}");
    assert!(
        form["params"]["message"]
            .as_str()
            .unwrap()
            .contains("confirm Allow for 11 named tools"),
        "{form}"
    );
    assert_eq!(fs::read(&destination).unwrap(), before);
    client.answer(&form, "accept");
    let result = client.result(pending);
    assert_eq!(result["data"]["applied"], true, "{result}");
    assert_eq!(result["data"]["changed"], true, "{result}");
    let settings = fs::read_to_string(&destination)
        .unwrap()
        .parse::<toml_edit::DocumentMut>()
        .unwrap();
    let server = &settings["mcp_servers"]["acme"];
    assert_eq!(
        server["default_tools_approval_mode"].as_str(),
        Some("prompt")
    );
    for tool in &tools {
        assert_eq!(
            server["tools"][tool.as_str()]["approval_mode"].as_str(),
            Some("approve")
        );
    }
    assert!(
        result["data"]["permission_notices"]
            .as_array()
            .unwrap()
            .contains(&json!(
                "acme: Allow configured for 11 named tools in agent settings"
            )),
        "{result}"
    );

    let mut arguments = arguments;
    arguments["compact"] = json!(false);
    let repeat = client.call("setup", arguments);
    assert_eq!(repeat["data"]["changed"], false, "{repeat}");
    assert_eq!(repeat["data"]["permission_notices"], json!([]), "{repeat}");
    assert!(client.close().success());
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "The same MCP session verifies initial publication, confirmation and the final large configuration"
)]
fn setup_confirms_an_added_alias_in_a_large_published_configuration() {
    let temp = setup_fixture();
    let project = temp.path().canonicalize().unwrap();
    let home = project.join("home");
    let sources = project.join(".hub/mcp");
    fs::create_dir(&home).unwrap();
    fs::create_dir_all(&sources).unwrap();
    fs::write(project.join(".hub/config.yml"), "schema_version: 1\n").unwrap();
    let definition = "schema_version: 1\nconnection:\n  transport: http\n  url: https://mcp.example.com/v2/mcp\n  auth:\n    owner: hub\n    method: oauth\npermissions:\n  default: allow\n  tools:\n    get_issue: allow\n";
    for index in 0..127 {
        fs::write(
            sources.join(format!("existing-{index}-integration.yml")),
            definition,
        )
        .unwrap();
    }
    let mut client = Client::launch(&project.join("absent-state"), &project, Some(&home));
    client.initialize("2025-11-25", json!({"elicitation":{"form":{}}}));
    let first = client.request("setup", json!({"agents":["codex","claude"]}));
    let question = client.recv();
    assert_eq!(question["method"], "elicitation/create", "{question}");
    let summary = question["params"]["message"].as_str().unwrap();
    assert!(summary.len() < 2000, "{summary}");
    assert!(summary.contains("128 integrations"), "{summary}");
    assert!(summary.contains("more"), "{summary}");
    assert!(!project.join(".codex/config.toml").exists());
    assert!(!project.join(".mcp.json").exists());
    client.answer(&question, "accept");
    let published = client.result(first);
    assert_eq!(published["ok"], true, "{published}");

    let destinations = [
        project.join(".codex/config.toml"),
        project.join(".mcp.json"),
    ];
    let read_destinations = || {
        destinations
            .each_ref()
            .map(|path| fs::read_to_string(path).unwrap())
    };
    let before = read_destinations();
    // Keep the new catalog from retiring the existing aliases' shared OAuth route.
    fs::write(
        sources.join("issue-tracker.yml"),
        definition.replace("mcp.example.com", "tracker.example.com"),
    )
    .unwrap();
    import_setup_catalog(&project, &home, "issue-tracker", ["get_issue"]);

    let preview = client.call("setup_preview", json!({}));
    assert_eq!(preview["ok"], true, "{preview}");
    assert_eq!(preview["data"]["applied"], false, "{preview}");
    assert!(preview.to_string().len() < 2000, "{preview}");
    assert_eq!(
        preview["data"]["changes"][0],
        "Configure 1 integration: issue-tracker"
    );
    assert!(preview["data"].get("entries").is_none(), "{preview}");
    let details = client.call("setup_preview", json!({"details":true}));
    assert_large_setup_preview(&details);
    assert_eq!(read_destinations(), before);
    let asked = client.modern("tools/call", json!({"name":"setup","arguments":{}}));
    let review = asked["result"]["inputRequests"]["confirmation"]["params"]["message"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(review.len() < 2000, "{review}");
    assert!(review.contains("approval settings"), "{review}");
    assert!(review.contains("run every tool without asking"), "{review}");
    let decline = client.modern("tools/call", json!({"name":"setup","arguments":{},"requestState":asked["result"]["requestState"],"inputResponses":{"confirmation":{"action":"decline"}}}));
    assert_eq!(
        decline["result"]["structuredContent"]["data"]["cancelled_by_user"], true,
        "{decline}"
    );

    assert_eq!(read_destinations(), before);
    let id = client.request("setup", json!({}));
    let form = client.recv();
    assert_eq!(form["method"], "elicitation/create", "{form}");
    assert_eq!(form["params"]["message"], review);
    assert!(
        review.contains("issue-tracker") && !review.contains("get_issue"),
        "{review}"
    );
    assert!(!review.contains(".codex/config.toml"), "{review}");
    assert!(!review.contains("existing-0"), "{review}");
    assert_eq!(read_destinations(), before);
    client.answer(&form, "accept");
    let result = client.result(id);
    assert_eq!(result["ok"], true, "{result}");
    for after in read_destinations() {
        assert!(
            after.contains("issue-tracker") && after.contains("existing-0"),
            "{after}"
        );
    }
    let settings = fs::read_to_string(project.join(".codex/config.toml"))
        .unwrap()
        .parse::<toml_edit::DocumentMut>()
        .unwrap();
    let servers = &settings["mcp_servers"];
    assert_eq!(
        servers["issue-tracker"]["default_tools_approval_mode"].as_str(),
        Some("approve")
    );
    assert_eq!(
        servers["existing-0-integration"]["default_tools_approval_mode"].as_str(),
        Some("approve")
    );
    assert!(client.close().success());
}

fn import_setup_catalog(
    project: &Path,
    home: &Path,
    server: &str,
    tools: impl IntoIterator<Item = impl AsRef<str>>,
) {
    let catalog = project.join(format!("{server}-catalog.json"));
    let advertised: Vec<_> = tools
        .into_iter()
        .map(|tool| json!({"name":tool.as_ref(),"inputSchema":{"type":"object"}}))
        .collect();
    fs::write(&catalog, json!([{"tools":advertised}]).to_string()).unwrap();
    let recorded = Command::new(env!("CARGO_BIN_EXE_hub"))
        .env("HOME", home)
        .env("CODEX_HOME", home.join(".codex"))
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("HUB_TEST_USER_DIR", project.join("u"))
        .arg("--project")
        .arg(project)
        .args(["mcp", "catalog", "import", server, "--from"])
        .arg(&catalog)
        .output()
        .unwrap();
    assert!(recorded.status.success(), "{recorded:?}");
}

fn assert_large_setup_preview(preview: &Value) {
    assert_eq!(preview["ok"], true, "{preview}");
    // Every definition's `default: allow` is published as written.
    let whole: Vec<_> = preview["data"]["permission_notices"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .filter(|note| note.contains("run every tool without asking"))
        .collect();
    assert_eq!(whole.len(), 128);
    assert!(whole.iter().map(|note| note.len()).sum::<usize>() > 16 * 1024);
    assert!(
        preview["data"]["notes"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .any(|note| note.starts_with("issue-tracker: ")
                && note.contains("run every tool without asking"))
    );
    assert!(
        preview["data"]["owned_entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["server"] == "existing-0-integration")
    );
    for entry in preview["data"]["entries"].as_array().unwrap() {
        if entry["server"] != "issue-tracker" {
            assert_eq!(entry["action"], "unchanged", "{entry}");
        }
    }
}

#[test]
fn workspace_tool_names_are_grouped_on_the_wire_and_keep_root_activation() {
    let temp = TempDir::new_in(short_parent()).unwrap();
    let project = temp.path().join("project");
    let root = project_dir(&project);
    let checkout = temp.path().join("review");
    fs::create_dir(&checkout).unwrap();
    let mut client = Client::start(&root, &project, json!({}));
    for old in [
        "create",
        "attach",
        "list",
        "update",
        "remove",
        "cleanup",
        "workspace_cleanup",
        "data_reset",
    ] {
        let id = client.request(old, json!({}));
        let refused = client.recv();
        assert_eq!(refused["id"], id);
        assert_eq!(refused["error"]["code"], -32602, "{refused}");
    }
    assert!(!root.exists());
    let attached = client.call("workspace_attach", json!({"name":"review","path":checkout}));
    assert_eq!(attached["ok"], true, "{attached}");
    assert_eq!(attached["data"]["root_workspace"]["outcome"], "created");
    let listed = client.call("workspace_list", json!({}));
    let workspaces = listed["data"]["workspaces"].as_array().unwrap();
    assert_eq!(workspaces.len(), 2);
    assert!(
        workspaces
            .iter()
            .any(|workspace| workspace["name"] == "main")
    );
    let changed = client.call(
        "task_update",
        json!({"workspace":"review","if_revision":0,"goal":"Ship review"}),
    );
    assert_eq!(changed["ok"], true, "{changed}");
    let noted = client.call(
        "task_note_add",
        json!({"workspace":"review","if_revision":1,"text":"Next: open the pull request"}),
    );
    assert_eq!(noted["ok"], true, "{noted}");
    let task = client.call("task_show", json!({"workspace":"review"}));
    assert_eq!(task["data"]["goal"], "Ship review");
    assert_eq!(task["data"]["revision"], 2);
    let summary = client.call(
        "task_show",
        json!({"workspace":"review","section":"summary"}),
    );
    assert_eq!(
        summary["data"]["notes"][0]["text"], "Next: open the pull request",
        "{summary}"
    );
    assert!(client.close().success());
}

#[test]
fn check_lists_the_catalog_without_starting_a_manager() {
    let temp = TempDir::new().unwrap();
    let root = project_dir(&temp.path().join("project"));
    let output = command(&root)
        .args(["mcp", "serve", "--check"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let checked: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(checked["ok"], true);
    assert_eq!(checked["server"]["name"], "hub");
    let tools: Vec<&str> = checked["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    for tool in [
        "workspace_list",
        "process_run",
        "process_exec",
        "process_stop",
        "process_logs",
        "process_url",
        "process_gateway_enable",
        "process_gateway_disable",
        "process_gateway_status",
        "docs_list",
        "docs_search",
        "docs_read",
    ] {
        assert!(tools.contains(&tool), "{tool} missing from {tools:?}");
    }
    let task: Vec<_> = tools
        .iter()
        .filter(|tool| tool.starts_with("task_"))
        .copied()
        .collect();
    assert_eq!(
        task,
        [
            "task_show",
            "task_update",
            "task_history",
            "task_export",
            "task_import",
            "task_step_list",
            "task_step_next",
            "task_step_add",
            "task_step_update",
            "task_step_remove",
            "task_check_add",
            "task_check_update",
            "task_check_remove",
            "task_note_add",
            "task_note_update",
            "task_note_remove",
            "task_update_preview",
            "task_import_preview",
            "task_step_add_preview",
            "task_step_update_preview",
            "task_step_remove_preview",
            "task_check_add_preview",
            "task_check_update_preview",
            "task_check_remove_preview",
            "task_note_add_preview",
            "task_note_update_preview",
            "task_note_remove_preview",
        ]
    );
    for removed in [
        "shell",
        "process_shell",
        "run",
        "exec",
        "stop",
        "logs",
        "url_list",
        "watch",
        "gateway_enable",
        "gateway_disable",
        "gateway_status",
        "repair",
        "profile_repair",
        "workspace_update",
        "content_show",
        "content_apply",
        "roadmap_next",
        "criterion_add",
        "evidence_add",
        "reference_add",
        "note_add",
        "blocker_add",
        "handoff_set",
        "review_acknowledge",
    ] {
        assert!(!tools.contains(&removed), "{removed} is published");
    }
    assert!(!root.exists());
}

#[test]
fn modern_skills_discover_before_initialization_and_read_offline() {
    let temp = TempDir::new().unwrap();
    let state = temp.path().join("absent-state");
    let mut client = Client::uninitialized(&state, temp.path());
    let discovery = client.modern("server/discover", json!({}));
    assert_eq!(discovery["result"]["resultType"], "complete");
    assert_eq!(
        discovery["result"]["capabilities"]["extensions"],
        json!({"io.modelcontextprotocol/skills":{},"io.modelcontextprotocol/tasks":{},"io.modelcontextprotocol/ui":{}})
    );
    let listed = client.modern("skills/list", json!({}));
    let skills = listed["result"]["skills"].as_array().unwrap();
    assert_eq!(skills.len(), 3);
    for (uri, source) in [
        (
            "skill://hub/project-setup/SKILL.md",
            include_str!("../../../../../skills/project-setup/SKILL.md"),
        ),
        (
            "skill://hub/workspace-cleanup/SKILL.md",
            include_str!("../../../../../skills/workspace-cleanup/SKILL.md"),
        ),
        (
            "skill://hub/workspace-progress/SKILL.md",
            include_str!("../../../../../skills/workspace-progress/SKILL.md"),
        ),
    ] {
        let got = client.modern("skills/get", json!({"uri":uri}));
        assert!(skills.contains(&got["result"]["skill"]), "{got}");
        let read = client.modern("resources/read", json!({"uri":uri}));
        assert_eq!(read["result"]["contents"][0]["text"], source);
        assert_eq!(read["result"]["cacheScope"], "private");
    }
    let unknown = client.modern(
        "resources/read",
        json!({"uri":"skill://hub/workspace-failures/SKILL.md"}),
    );
    assert_eq!(unknown["error"]["code"], -32602);
    let docs = client.modern("tools/call", json!({"name":"docs_list","arguments":{}}));
    assert_eq!(docs["result"]["structuredContent"]["ok"], true);
    assert_eq!(docs["result"]["resultType"], "complete");
    assert!(docs["result"].get("ttlMs").is_none());
    assert!(client.close().success());
    assert!(!state.exists());
}

#[test]
fn both_legacy_revisions_read_bundled_skills_without_advertising_skills() {
    let temp = TempDir::new().unwrap();
    let state = temp.path().join("absent-state");
    for version in canonic_mcp_kit::SUPPORTED_PROTOCOL_VERSIONS {
        let mut client = Client::uninitialized(&state, temp.path());
        let initialized = client.initialize(version, json!({}));
        assert_eq!(
            initialized["result"]["capabilities"]["resources"],
            json!({})
        );
        if *version == canonic_mcp_kit::LATEST_PROTOCOL_VERSION {
            assert_eq!(
                initialized["result"]["capabilities"]["extensions"],
                json!({"io.modelcontextprotocol/ui":{}})
            );
        } else {
            assert!(
                initialized["result"]["capabilities"]
                    .get("extensions")
                    .is_none()
            );
        }
        client.send(&json!({"jsonrpc":"2.0","id":1,"method":"skills/list","params":{}}));
        assert_eq!(client.recv()["error"]["code"], -32601);
        for (uri, source) in [
            (
                "skill://hub/project-setup/SKILL.md",
                include_str!("../../../../../skills/project-setup/SKILL.md"),
            ),
            (
                "skill://hub/workspace-cleanup/SKILL.md",
                include_str!("../../../../../skills/workspace-cleanup/SKILL.md"),
            ),
            (
                "skill://hub/workspace-progress/SKILL.md",
                include_str!("../../../../../skills/workspace-progress/SKILL.md"),
            ),
        ] {
            client.send(
                &json!({"jsonrpc":"2.0","id":2,"method":"resources/read","params":{"uri":uri}}),
            );
            let read = client.recv();
            assert_eq!(read["result"]["contents"][0]["text"], source);
            assert!(read["result"].get("resultType").is_none());
        }
        assert!(client.close().success());
    }
    assert!(!state.exists());
}

#[test]
fn unknown_resource_reads_return_not_found_on_modern_and_legacy_connections() {
    let temp = TempDir::new().unwrap();
    let state = temp.path().join("absent-state");
    let uris = [
        "skill://hub/other/SKILL.md",
        "file:///x",
        "skill://hub/workspace-failures/SKILL.md",
    ];
    for version in canonic_mcp_kit::SUPPORTED_PROTOCOL_VERSIONS {
        let mut client = Client::uninitialized(&state, temp.path());
        client.initialize(version, json!({}));
        for (index, uri) in uris.iter().enumerate() {
            let id = index + 1;
            client.send(
                &json!({"jsonrpc":"2.0","id":id,"method":"resources/read","params":{"uri":uri}}),
            );
            let reply = client.recv();
            assert_eq!(reply["id"], id);
            assert_eq!(reply["error"]["code"], -32002, "{version}: {reply}");
            assert_eq!(reply["error"]["message"], "Resource not found");
            assert_eq!(reply["error"]["data"]["uri"], *uri);
        }
        assert!(client.close().success());
    }
    let mut client = Client::uninitialized(&state, temp.path());
    for uri in uris {
        let reply = client.modern("resources/read", json!({"uri":uri}));
        assert_eq!(reply["error"]["code"], -32602, "{reply}");
        assert_eq!(reply["error"]["message"], "Resource not found");
        assert_eq!(reply["error"]["data"]["uri"], uri);
    }
    assert!(client.close().success());
    assert!(!state.exists());
}

#[test]
fn modern_self_stop_requires_bound_single_use_user_approval() {
    let manager = Manager::new();
    manager.attach();
    let mut client = Client::start(&manager.root, &manager.checkout, json!({}));
    let arguments = json!({"workspace":"acme","allow_self_stop":true});
    let asked = client.modern(
        "tools/call",
        json!({"name":"process_stop","arguments":arguments}),
    );
    assert_eq!(asked["result"]["resultType"], "input_required");
    let state = asked["result"]["requestState"].clone();
    let retry = json!({"name":"process_stop","arguments":arguments,"requestState":state,"inputResponses":{"confirmation":{"action":"decline"}}});
    let declined = client.modern("tools/call", retry.clone());
    assert_eq!(
        declined["result"]["structuredContent"]["data"]["cancelled_by_user"],
        true
    );
    assert_eq!(client.modern("tools/call", retry)["error"]["code"], -32602);
    let asked = client.modern(
        "tools/call",
        json!({"name":"process_stop","arguments":arguments}),
    );
    let mut retry = json!({"name":"process_stop","arguments":arguments,"requestState":asked["result"]["requestState"],"inputResponses":{"confirmation":{"action":"accept"}}});
    retry["arguments"]["workspace"] = json!("other-workspace");
    assert_eq!(client.modern("tools/call", retry)["error"]["code"], -32602);
    assert!(client.close().success());
}

#[test]
fn modern_self_stop_approval_never_reaches_a_workspace_that_reuses_the_name() {
    let manager = Manager::new();
    manager.attach();
    let mut client = Client::start(&manager.root, &manager.project, json!({}));
    let arguments = json!({"workspace":"acme","allow_self_stop":true,
        "keep":["checkout","branches","data"]});
    let asked = client.modern(
        "tools/call",
        json!({"name":"workspace_remove","arguments":arguments}),
    );
    assert_eq!(asked["result"]["resultType"], "input_required", "{asked}");
    assert_eq!(call(&manager.root, &keep_all("acme"))["ok"], true);
    let replacement = manager.attach()["data"]["workspace"]["id"].clone();
    let accepted = client.modern("tools/call", json!({"name":"workspace_remove","arguments":arguments,"requestState":asked["result"]["requestState"],"inputResponses":{"confirmation":{"action":"accept"}}}));
    let status = call(&manager.root, &["workspace", "show", "-w", "acme"]);
    assert_eq!(status["data"]["id"], replacement, "{accepted} {status}");
    assert!(client.close().success());
}

#[test]
fn modern_workspace_self_stop_accepts_for_its_workspace_and_refuses_a_replacement() {
    let manager = Manager::new();
    manager.attach();
    let mut client = Client::start(&manager.root, &manager.project, json!({}));
    let arguments = json!({"workspace":"acme","allow_self_stop":true});
    let asked = client.modern(
        "tools/call",
        json!({"name":"process_stop","arguments":arguments}),
    );
    let stopped = client.modern("tools/call", json!({"name":"process_stop","arguments":arguments,"requestState":asked["result"]["requestState"],"inputResponses":{"confirmation":{"action":"accept"}}}));
    assert_eq!(
        stopped["result"]["structuredContent"]["ok"], true,
        "{stopped}"
    );
    // The approval names the workspace asked about, not a later workspace with its name.
    let asked = client.modern(
        "tools/call",
        json!({"name":"process_stop","arguments":arguments}),
    );
    assert_eq!(call(&manager.root, &keep_all("acme"))["ok"], true);
    let replacement = manager.attach()["data"]["workspace"]["id"].clone();
    let refused = client.modern("tools/call", json!({"name":"process_stop","arguments":arguments,"requestState":asked["result"]["requestState"],"inputResponses":{"confirmation":{"action":"accept"}}}));
    assert_eq!(
        refused["result"]["structuredContent"]["error"]["code"], "workspace_removed",
        "{refused}"
    );
    assert_eq!(
        call(&manager.root, &["workspace", "show", "-w", "acme"])["data"]["id"],
        replacement
    );
    assert!(client.close().success());
}

#[test]
fn modern_named_removal_reviews_and_keeps_a_borrowed_checkout() {
    let manager = Manager::new();
    assert_eq!(manager.attach()["ok"], true);
    let shown = call(&manager.root, &["workspace", "show", "-w", "acme"]);
    let data = PathBuf::from(shown["data"]["data_path"].as_str().unwrap());
    let counter = data.join("counter");
    fs::write(&counter, "reviewed").unwrap();
    let mut client = Client::start(&manager.root, &manager.project, json!({}));
    let args = json!({"workspace":shown["data"]["address"]});
    let asked = client.modern(
        "tools/call",
        json!({"name":"workspace_remove","arguments":args}),
    );
    assert_eq!(asked["result"]["resultType"], "input_required", "{asked}");
    let review = asked["result"]["inputRequests"]["confirmation"]["params"]["message"]
        .as_str()
        .unwrap();
    assert!(
        review.contains("borrowed checkout and branches"),
        "{review}"
    );
    assert!(review.contains("workspace record and history"), "{review}");
    assert!(counter.exists());

    let accepted = client.modern(
        "tools/call",
        json!({"name":"workspace_remove","arguments":args,"requestState":asked["result"]["requestState"],"inputResponses":{"confirmation":{"action":"accept"}}}),
    );
    let result = &accepted["result"]["structuredContent"];
    assert_eq!(result["ok"], true, "{accepted}");
    assert_eq!(result["data"]["outcomes"]["registration"], "closed");
    assert_eq!(result["data"]["outcomes"]["data"], "cleared");
    // With nothing of Hub's left, the record goes too.
    assert_eq!(
        result["data"]["outcomes"]["history"], "forgotten",
        "{accepted}"
    );
    assert!(!counter.exists());
    assert_eq!(
        fs::read_to_string(manager.checkout.join("sentinel")).unwrap(),
        "user changes"
    );
    assert!(client.close().success());
}

#[test]
fn modern_removal_keeps_the_reviewed_inventory_and_rejects_stale_state() {
    let manager = Manager::new();
    manager.attach();
    let data = PathBuf::from(
        call(&manager.root, &["workspace", "show", "-w", "acme"])["data"]["data_path"]
            .as_str()
            .unwrap(),
    );
    fs::write(data.join("counter"), "reviewed").unwrap();
    assert_eq!(call(&manager.root, &keep_all("acme"))["ok"], true);
    let mut client = Client::start(&manager.root, &manager.project, json!({}));
    // Removing a removed workspace again deletes what it kept: here, its data.
    let args = json!({"workspace":"acme","keep":["checkout","branches"]});
    let asked = client.modern(
        "tools/call",
        json!({"name":"workspace_remove","arguments":args}),
    );
    assert_eq!(asked["result"]["resultType"], "input_required", "{asked}");
    fs::write(data.join("added-after-review"), "keep").unwrap();
    let refused = client.modern("tools/call", json!({"name":"workspace_remove","arguments":args,"requestState":asked["result"]["requestState"],"inputResponses":{"confirmation":{"action":"accept"}}}));
    assert_eq!(
        refused["result"]["structuredContent"]["ok"], false,
        "{refused}"
    );
    assert!(data.join("counter").exists());
    assert!(data.join("added-after-review").exists());
    let asked = client.modern(
        "tools/call",
        json!({"name":"workspace_remove","arguments":args}),
    );
    let retry = json!({"name":"workspace_remove","arguments":args,"requestState":asked["result"]["requestState"],"inputResponses":{"confirmation":{"action":"accept"}}});
    let accepted = client.modern("tools/call", retry.clone());
    assert_eq!(
        accepted["result"]["structuredContent"]["ok"], true,
        "{accepted}"
    );
    assert!(!data.join("counter").exists());
    assert_eq!(client.modern("tools/call", retry)["error"]["code"], -32602);
    assert!(client.close().success());
}

#[test]
fn bundled_docs_work_outside_a_project_without_state_or_confirmation() {
    let temp = TempDir::new().unwrap();
    let state = temp.path().join("absent-state");
    let cwd = temp.path().join("outside");
    fs::create_dir(&cwd).unwrap();
    // Local files cannot replace the guides in the installed binary.
    fs::create_dir(cwd.join("docs")).unwrap();
    fs::write(cwd.join("docs/mcp.md"), "local replacement").unwrap();
    let mut client = Client::start(&state, &cwd, json!({}));
    let listed = client.call("docs_list", json!({"limit":100}));
    assert_eq!(listed["ok"], true, "{listed}");
    assert_eq!(listed["data"]["version"], env!("CARGO_PKG_VERSION"));
    for path in ["mcp.md", "workspaces.md"] {
        let read = client.call("docs_read", json!({"path":path,"limit":1}));
        assert_eq!(read["ok"], true, "{read}");
        assert!(read["data"]["content"].as_str().unwrap().starts_with("# "));
        let line = read["data"]["content"]
            .as_str()
            .unwrap()
            .lines()
            .next()
            .unwrap();
        let search = client.call("docs_search", json!({"path":path,"query":line,"limit":1}));
        assert_eq!(search["data"]["matches"][0]["line"], 1, "{search}");
        assert_eq!(search["data"]["matches"][0]["text"], line);
    }
    let invalid = client.call("docs_list", json!({"limit":101}));
    assert_eq!(invalid["error"]["code"], "invalid_arguments");
    assert!(client.close().success());
    assert!(
        !state.exists(),
        "documentation must not initialize any runtime state"
    );
    assert!(!cwd.join("hub.yml").exists());
    assert_eq!(
        fs::read_to_string(cwd.join("docs/mcp.md")).unwrap(),
        "local replacement"
    );
}

fn checked_tool_names(directory: &Path) -> Vec<Value> {
    let output = Command::new(env!("CARGO_BIN_EXE_hub"))
        .current_dir(directory)
        .env("HUB_TEST_USER_DIR", directory.join("u"))
        .args(["mcp", "serve", "--check"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let checked: Value = serde_json::from_slice(&output.stdout).unwrap();
    checked["tools"].as_array().unwrap().clone()
}

#[test]
fn wire_catalog_follows_cursors_without_losing_tools() {
    let temp = TempDir::new().unwrap();
    let state = temp.path().join("state");
    let expected = checked_tool_names(temp.path());
    for version in ["2025-06-18", "2025-11-25", "2026-07-28"] {
        let mut client = Client::uninitialized(&state, temp.path());
        let modern = version == canonic_mcp_kit::modern::PROTOCOL_VERSION;
        if !modern {
            client.initialize(version, json!({}));
        }
        let mut params = json!({});
        let mut names = Vec::new();
        let mut pages = 0;
        loop {
            let reply = if modern {
                client.modern("tools/list", params.clone())
            } else {
                client
                    .send(&json!({"jsonrpc":"2.0","id":77,"method":"tools/list","params":params}));
                client.recv()
            };
            let result = &reply["result"];
            let tools = result["tools"].as_array().expect("tool page");
            assert!(tools.len() <= canonic_mcp_kit::tool::PAGE_SIZE);
            names.extend(tools.iter().map(|tool| tool["name"].clone()));
            pages += 1;
            assert!(pages <= expected.len() + 1, "cursor must terminate");
            let Some(cursor) = result.get("nextCursor") else {
                break;
            };
            params = json!({"cursor":cursor});
        }
        assert!(pages > 1, "Hub exercises a multi-page catalog");
        assert_eq!(&names, &expected, "complete ordered catalog for {version}");
        assert!(names.contains(&json!("agent_run")), "{version}");
        assert!(!names.contains(&json!("agent_run_relay")), "{version}");
        let arguments = json!({"kind":"codex","prompt":"Answer the fixture question"});
        let refused = if modern {
            client.modern(
                "tools/call",
                json!({"name":"agent_run_relay","arguments":arguments}),
            )
        } else {
            let id = client.request("agent_run_relay", arguments);
            let reply = client.recv();
            assert_eq!(reply["id"], id, "{reply}");
            reply
        };
        assert_eq!(refused["error"]["code"], -32602, "{version}: {refused}");
        assert_eq!(refused["error"]["message"], "Unknown tool", "{version}");
        assert!(client.close().success());
    }
    assert!(!state.exists(), "catalog discovery starts no runtime state");
}

#[test]
fn finite_input_receives_initialization_and_catalog_replies() {
    let temp = TempDir::new().unwrap();
    let expected = checked_tool_names(temp.path());
    let mut input = [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"acme-host","version":"1.0"}}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
    ]
    .map(|message| message.to_string())
    .join("\n");
    input.push('\n');
    let frames = temp.path().join("frames.jsonl");
    fs::write(&frames, input).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_hub"))
        .current_dir(temp.path())
        .env("HUB_TEST_USER_DIR", temp.path().join("u"))
        .args(["mcp", "serve"])
        .stdin(fs::File::open(&frames).unwrap())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let replies: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).expect("only protocol frames on stdout"))
        .collect();
    assert_eq!(replies.len(), 2, "{replies:?}");
    assert!(
        replies[0]["result"]["instructions"]
            .as_str()
            .is_some_and(|text| text.contains("process_run"))
    );
    let tools = replies[1]["result"]["tools"]
        .as_array()
        .expect("first tool page");
    assert_eq!(tools.len(), canonic_mcp_kit::tool::PAGE_SIZE);
    assert_eq!(
        tools
            .iter()
            .map(|tool| tool["name"].clone())
            .collect::<Vec<_>>(),
        expected
            .into_iter()
            .take(canonic_mcp_kit::tool::PAGE_SIZE)
            .collect::<Vec<_>>()
    );
    assert!(
        tools
            .iter()
            .all(|tool| !tool["name"].as_str().unwrap().starts_with("docs_"))
    );
    assert!(replies[1]["result"]["nextCursor"].is_string());
}

#[test]
fn tool_results_are_the_cli_json_envelopes() {
    let manager = Manager::new();
    manager.attach();
    fs::write(
        manager.project.join("hub.yml"),
        r#"{"version":2,"commands":{"hello":{"command":["/bin/echo","hello"]}}}"#,
    )
    .unwrap();
    let project = manager.project.to_str().unwrap();
    let mut client = Client::start(&manager.root, &manager.project, json!({}));
    let checked = client.call("config_check", json!({"project":project}));
    assert_eq!(
        checked,
        call(&manager.root, &["--project", project, "config", "check"])
    );
    let planned = client.call(
        "config_plan",
        json!({"project":project,"targets":["hello"]}),
    );
    assert_eq!(
        planned,
        call(
            &manager.root,
            &["--project", project, "config", "plan", "hello"]
        )
    );
    let schema = client.call("config_schema", json!({"local":true}));
    assert_eq!(schema["version"], 2);
    assert!(schema["data"]["$schema"].is_string(), "{schema}");
    let status = client.call("workspace_show", json!({"workspace":"acme"}));
    assert_eq!(status["version"], 2);
    assert_eq!(status["data"]["name"], "acme", "{status}");
    let missing = client.call("workspace_show", json!({"workspace":"unknown-workspace"}));
    assert_eq!(missing["ok"], false);
    let invalid = client.call("workspace_show", json!({"workspace":7}));
    assert_eq!(invalid["error"]["code"], "invalid_arguments", "{invalid}");
    assert!(client.close().success());
}

#[test]
fn legacy_removal_form_stays_short_for_a_large_dirty_checkout() {
    let manager = Manager::new();
    super::git::git(&manager.project, &["init"]);
    super::git::git(
        &manager.project,
        &["commit", "--allow-empty", "-m", "Start"],
    );
    let checkout = manager.project.with_file_name("large");
    let created = call(
        &manager.root,
        &[
            "workspace",
            "create",
            "large",
            "--from",
            "HEAD",
            "--path",
            checkout.to_str().unwrap(),
        ],
    );
    assert_eq!(
        created["data"]["operation"]["phase"], "succeeded",
        "{created}"
    );
    let nested = checkout.join("a".repeat(110)).join("b".repeat(110));
    fs::create_dir_all(&nested).unwrap();
    for index in 0..64 {
        fs::write(
            nested.join(format!("{}-{index}", "c".repeat(110))),
            "uncommitted",
        )
        .unwrap();
    }
    let args = [
        "workspace",
        "remove",
        "-w",
        "large",
        "--keep",
        "branches",
        "--keep",
        "data",
        "--discard-changes",
    ];
    let details = call(&manager.root, &args);
    let changes = &details["data"]["targets"]["checkout"]["changes"];
    assert_eq!(changes["count"], 64, "{details}");
    let bytes = changes["examples"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["path"].as_str().unwrap().len())
        .sum::<usize>();
    assert!(bytes > 16_384, "old form included {bytes} bytes of paths");

    let mut client = Client::start(
        &manager.root,
        &manager.project,
        json!({"elicitation":{"form":{}}}),
    );
    let refused = client.call("workspace_remove", json!({"workspace":"large"}));
    assert_eq!(refused["error"]["code"], "checkout_dirty", "{refused}");
    let id = client.request(
        "workspace_remove",
        json!({"workspace":"large", "keep":["branches","data"], "discard_changes":true}),
    );
    let form = client.recv();
    assert_eq!(form["method"], "elicitation/create", "{form}");
    let review = form["params"]["message"].as_str().unwrap();
    assert!(review.len() < 2000, "{review}");
    assert!((4..=10).contains(&review.lines().count()), "{review}");
    assert!(
        review.contains("Uncommitted changes will be permanently lost"),
        "{review}"
    );
    assert!(
        review.contains("--keep branches --keep data --discard-changes"),
        "{review}"
    );
    client.answer(&form, "decline");
    assert_eq!(client.result(id)["data"]["cancelled_by_user"], true);
    assert_eq!(fs::read_dir(nested).unwrap().count(), 64);
    assert!(client.close().success());
}

#[test]
fn data_reset_keeps_a_large_inventory_review_short_and_checks_fresh_consent() {
    let manager = Manager::new();
    manager.attach();
    let data = PathBuf::from(
        call(&manager.root, &["workspace", "show", "-w", "acme"])["data"]["data_path"]
            .as_str()
            .unwrap(),
    );
    fs::write(data.join("counter"), "acme").unwrap();
    let name = "payload".repeat(25);
    for index in 0..128 {
        fs::write(data.join(format!("{name}-{index}")), "owned").unwrap();
    }

    let mut plain = Client::start(&manager.root, &manager.project, json!({}));
    let unavailable = plain.call("workspace_data_reset", json!({"workspace":"acme"}));
    assert_eq!(
        unavailable["error"]["code"], "confirmation_unavailable",
        "{unavailable}"
    );
    let message = unavailable["error"]["context"]["message"].as_str().unwrap();
    let workspace = call(&manager.root, &["workspace", "show", "-w", "acme"]);
    let workspace = workspace["data"]["id"].as_str().unwrap();
    assert!(
        message.contains(&format!("workspace data-reset -w {workspace}")),
        "{message}"
    );
    assert!(data.join("counter").exists());
    plain.close();

    let mut client = Client::start(
        &manager.root,
        &manager.project,
        json!({"elicitation":{"form":{}}}),
    );
    let id = client.request("workspace_data_reset", json!({"workspace":"acme"}));
    let form = client.recv();
    assert_eq!(form["method"], "elicitation/create", "{form}");
    let review = form["params"]["message"].as_str().unwrap();
    assert!(review.contains("acme"), "{review}");
    assert!(review.contains("129 entries"), "{review}");
    assert!(review.len() < 2_000 && !review.contains(&name), "{review}");
    assert!(review.contains("Details:"), "{review}");
    client.answer(&form, "decline");
    assert_eq!(
        client.result(id),
        json!({"version":2,"ok":true,"data":{"cancelled_by_user":true}})
    );
    assert_eq!(fs::read_dir(&data).unwrap().count(), 129);

    let id = client.request("workspace_data_reset", json!({"workspace":"acme"}));
    let form = client.recv();
    fs::write(data.join("after-review"), "keep until reviewed").unwrap();
    client.answer(&form, "accept");
    let stale = client.result(id);
    assert_eq!(stale["error"]["code"], "inventory_changed", "{stale}");
    assert_eq!(fs::read_dir(&data).unwrap().count(), 130);

    let id = client.request("workspace_data_reset", json!({"workspace":"acme"}));
    let form = client.recv();
    let review = form["params"]["message"].as_str().unwrap();
    assert!(review.contains("130 entries"), "{review}");
    client.answer(&form, "accept");
    let reset = client.result(id);
    assert_eq!(reset["data"]["operation"]["phase"], "succeeded", "{reset}");
    assert_eq!(fs::read_dir(&data).unwrap().count(), 0);
    assert_eq!(
        fs::read_to_string(manager.checkout.join("sentinel")).unwrap(),
        "user changes"
    );
    assert!(client.close().success());
}

/// Prepares a fake Gate CLI fixture plus an alternate `git` wrapper directory
/// whose canonical path differs from the manager's `git`.
fn setup_gate_fixture_with_alt_git(
    manager: &Manager,
) -> (PathBuf, std::ffi::OsString, std::ffi::OsString) {
    let git_source = manager.temp().join("git-source");
    fs::create_dir(&git_source).unwrap();
    git::initialize_using(&git_source, || Command::new("git"));
    fs::write(git_source.join(".gitignore"), ".env\n").unwrap();
    git::git(&git_source, &["add", ".gitignore"]);
    git::git(&git_source, &["commit", "-m", "ignore env"]);
    fs::create_dir(manager.project.join(".gate")).unwrap();
    fs::write(
        manager.project.join("gate.yml"),
        "version: 2\nrepositories:\n  a:\n    exclude: []\n",
    )
    .unwrap();
    fs::write(
        manager.project.join("hub.yml"),
        "version: 2\ncheckout:\n  provider: gate\nservices: {}\ncommands: {}\n",
    )
    .unwrap();

    let gate_bin = manager.temp().join("gate-bin");
    fs::create_dir(&gate_bin).unwrap();
    let gate = gate_bin.join("gate");
    fs::write(&gate, include_bytes!("../../fixtures/gate_cli.py")).unwrap();
    fs::set_permissions(&gate, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(
        gate.with_extension("json"),
        serde_json::to_vec(&json!({
            "source": manager.project.canonicalize().unwrap(),
            "git_source": git_source.canonicalize().unwrap(),
        }))
        .unwrap(),
    )
    .unwrap();

    let base_path = std::env::var_os("PATH").unwrap_or_default();
    let real_git = std::env::split_paths(&base_path)
        .map(|dir| dir.join("git"))
        .find(|path| path.is_file())
        .expect("git on PATH")
        .canonicalize()
        .unwrap();
    let alt_bin = manager.temp().join("alt-git-bin");
    fs::create_dir(&alt_bin).unwrap();
    let alt_git = alt_bin.join("git");
    fs::write(
        &alt_git,
        format!("#!/bin/sh\nexec '{}' \"$@\"\n", real_git.display()),
    )
    .unwrap();
    fs::set_permissions(&alt_git, fs::Permissions::from_mode(0o755)).unwrap();

    let manager_path =
        std::env::join_paths(std::iter::once(gate_bin).chain(std::env::split_paths(&base_path)))
            .unwrap();
    let mcp_path =
        std::env::join_paths(std::iter::once(alt_bin).chain(std::env::split_paths(&manager_path)))
            .unwrap();
    (git_source, manager_path, mcp_path)
}

#[test]
fn gate_workspace_remove_succeeds_when_mcp_and_manager_resolve_different_git_paths() {
    let mut manager = Manager::new();
    manager.stop();
    let (git_source, manager_path, mcp_path) = setup_gate_fixture_with_alt_git(&manager);
    manager.path = Some(manager_path.clone());
    manager.start();
    let target = manager.temp().canonicalize().unwrap().join("gate-worktree");
    let created = command(&manager.root)
        .env("PATH", &manager_path)
        .args([
            "workspace",
            "create",
            "review",
            "--provider",
            "gate",
            "--path",
            target.to_str().unwrap(),
            "--no-fetch",
        ])
        .output()
        .unwrap();
    assert!(
        created.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&created.stdout),
        String::from_utf8_lossy(&created.stderr)
    );
    assert!(target.is_dir());

    let mut mcp_command = Command::new(env!("CARGO_BIN_EXE_hub"));
    mcp_command.env("PATH", mcp_path);
    let mut client = Client::launch_command(&manager.root, &manager.project, mcp_command);
    client.initialize("2025-11-25", json!({"elicitation":{"form":{}}}));

    let id = 90;
    client.send(
        &json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{
            "name":"workspace_remove",
            "arguments":{"workspace":"review"},
            "_meta":{"progressToken":"removal-token"}
        }}),
    );
    let form = client.recv();
    assert_eq!(form["method"], "elicitation/create", "{form}");
    client.answer(&form, "accept");
    let progress = client.recv();
    assert_eq!(progress["method"], "notifications/progress", "{progress}");
    assert_eq!(progress["params"]["progressToken"], "removal-token");
    assert_eq!(progress["params"]["message"], "Checking the workspace");
    let removed = client.result(id);
    assert_eq!(
        removed["data"]["operation"]["phase"], "succeeded",
        "{removed}"
    );
    assert_eq!(
        removed["data"]["outcomes"]["checkout"], "deleted",
        "{removed}"
    );
    assert!(!target.exists());
    assert_eq!(
        git::git(&git_source, &["for-each-ref", "refs/heads/review"]),
        ""
    );
    assert!(client.close().success());
}

#[test]
fn antigravity_workspace_remove_fails_fast_and_operation_show_retains_forgotten_outcome() {
    let mut manager = Manager::new();
    git::initialize_using(&manager.project, || Command::new("git"));
    for name in ["alpha", "beta"] {
        let created = call(&manager.root, &["workspace", "create", name, "--no-fetch"]);
        assert_eq!(created["ok"], true, "{created}");
    }

    let init_antigravity = |client: &mut Client| {
        client.send(&json!({
            "jsonrpc": "2.0",
            "id": "init",
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-11-25",
                "capabilities": {"elicitation": {"form": {}, "url": {}}},
                "clientInfo": {"name": "antigravity-client", "version": "v1.0.0"}
            }
        }));
        let init = client.recv();
        assert_eq!(init["result"]["serverInfo"]["name"], "hub", "{init}");
        client.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    };

    // Legacy Antigravity CLI advertising elicitation fails fast without sending elicitation/create.
    let mut legacy = Client::launch(&manager.root, &manager.project, None);
    init_antigravity(&mut legacy);
    let id = legacy.request(
        "workspace_remove",
        json!({"workspaces": ["alpha", "beta"], "keep": ["record"]}),
    );
    let reply = legacy.recv();
    assert_eq!(reply["id"], id, "must not send elicitation/create: {reply}");
    let content = &reply["result"]["structuredContent"];
    assert_eq!(
        content["error"]["code"], "confirmation_unavailable",
        "{reply}"
    );
    let message = content["error"]["context"]["message"].as_str().unwrap();
    assert!(message.contains("--keep record"), "{message}");
    assert!(legacy.close().success());

    // Modern Antigravity CLI advertising elicitation also returns confirmation_unavailable directly.
    let mut modern = Client::launch(&manager.root, &manager.project, None);
    modern.send(&json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": "workspace_remove",
            "arguments": {"workspace": "alpha"},
            "_meta": {
                canonic_mcp_kit::modern::VERSION_KEY: canonic_mcp_kit::modern::PROTOCOL_VERSION,
                canonic_mcp_kit::modern::CAPABILITIES_KEY: {"elicitation": {"form": {}, "url": {}}},
                canonic_mcp_kit::modern::CLIENT_KEY: {"name": "antigravity-client", "version": "v1.0.0"}
            }
        }
    }));
    let reply = modern.recv();
    assert_eq!(reply["result"]["resultType"], "complete", "{reply}");
    assert_eq!(
        reply["result"]["structuredContent"]["error"]["code"], "confirmation_unavailable",
        "{reply}"
    );
    assert!(modern.close().success());

    // With approvals.workspace_remove=allow, Antigravity removes cleanly and
    // operation_show continues reporting the forgotten outcome after manager stop.
    fs::create_dir_all(manager.project.join(".hub")).unwrap();
    fs::write(
        manager.project.join(".hub/config.yml"),
        "schema_version: 1\napprovals:\n  workspace_remove: allow\n",
    )
    .unwrap();
    let mut allowed = Client::launch(&manager.root, &manager.project, None);
    init_antigravity(&mut allowed);
    let removed = allowed.call("workspace_remove", json!({"workspace": "alpha"}));
    assert_eq!(removed["ok"], true, "{removed}");
    assert_eq!(removed["data"]["forgotten"]["forgotten"], true, "{removed}");
    let operation = removed["data"]["operation"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Stop the project manager so operation_show reads offline project state.
    manager.stop();
    let shown = allowed.call("operation_show", json!({"id": operation, "wait_ms": 5000}));
    assert_eq!(shown["ok"], true, "{shown}");
    assert_eq!(shown["data"]["operation"]["phase"], "succeeded", "{shown}");
    assert_eq!(shown["data"]["forgotten"]["forgotten"], true, "{shown}");
    assert!(allowed.close().success());
}
