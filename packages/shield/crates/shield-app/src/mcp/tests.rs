//! Exercises Shield's tools, guidance, limits and confirmation through the
//! stdio driver, with connection-local project fixtures.

use super::*;
use crate::configuration::Bundle;
use canonic_mcp_kit::LATEST_PROTOCOL_VERSION as VERSION;
use serde_json::{Value, json};
use std::{
    io::{self, BufReader, Cursor, Read, Write},
    sync::mpsc,
    thread::{self, JoinHandle},
    time::Duration,
};
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
mod action_requests;
mod admin_parity;
mod agent_isolation;
mod confirmation;
mod elicitation;
mod pack_discovery;
#[cfg(unix)]
mod patch_prepare;
pub(crate) mod progress;
mod prompts;
mod recovery;
mod registry_enrollment;
mod request_parity;
mod review_resources;
mod session_grants;
mod session_modes;
mod setup_continuity;
mod skills;
mod tasks;

#[test]
fn shields_own_approvals_always_ask_and_other_tools_ask_when_configured() {
    use canonic_mcp_kit::Approval;
    let catalog = catalog(None).unwrap();
    for tool in [
        "policy_apply",
        "request_approve",
        "session_grant_approve",
        "enable",
    ] {
        assert!(catalog.asks(tool), "{tool}");
        assert!(!catalog.driver_asks(tool), "{tool} asks with Shield's form");
    }
    assert!(!catalog.asks("status"));
    assert!(
        catalog
            .clone()
            .with_approvals([("policy_apply", Approval::Allow)])
            .is_err()
    );
    let configured = catalog.with_approvals([("status", Approval::Ask)]).unwrap();
    assert!(configured.driver_asks("status"));
}

#[test]
fn doctor_nonblocking_storage_warnings_do_not_send_agents_to_repair() {
    let mut envelope = json!({"error":null,"data":{"repair_needed":false,"checks":[{"check":"object_storage","blocking":false}]}});
    assert!(messages::summary("doctor", None, &envelope).ends_with("1 warning."));
    envelope["data"]["checks"][0]["blocking"] = json!(true);
    assert!(messages::summary("doctor", None, &envelope).ends_with("1 check needs attention."));
}

#[test]
fn mcp_doctor_reports_a_recorded_worker_startup_failure() {
    let (server, _project) = fixture(Some("claude"));
    assert!(
        server
            .worker_startup_issue
            .set(crate::review::McpWorkerIssue::Startup(
                "the worker process exited before it was ready".into()
            ))
            .is_ok()
    );
    let mut messages = initialize(&json!({}), "claude-code").to_vec();
    messages.push(tool(json!(2), "doctor", &json!({})));
    let outputs = exchange(server, &messages);
    let response = &reply(&outputs, &json!(2))["result"]["structuredContent"];
    let checks = response["data"]["checks"].as_array().unwrap();
    let check = checks
        .iter()
        .find(|check| check["check"] == "mcp_worker_startup")
        .unwrap_or_else(|| panic!("{response}"));
    assert_eq!(check["blocking"], false, "{response}");
    let detail = check["detail"].as_str().unwrap();
    assert!(detail.contains("exited before it was ready"), "{response}");
    assert!(
        detail.contains("hook enforcement does not depend on it"),
        "{response}"
    );
}

#[test]
fn status_and_doctor_name_the_running_version_and_build() {
    let (server, _project) = fixture(Some("claude"));
    let mut messages = initialize(&json!({}), "claude-code").to_vec();
    let names = ["status", "doctor"];
    for (index, name) in names.iter().enumerate() {
        messages.push(tool(json!(index + 2), name, &json!({})));
    }
    let outputs = exchange(server, &messages);
    for (index, name) in names.iter().enumerate() {
        let result = &reply(&outputs, &json!(index + 2))["result"];
        assert_eq!(
            result["structuredContent"]["data"]["shield"],
            json!({"version":env!("CARGO_PKG_VERSION"),"build":env!("SHIELD_BUILD")}),
            "{name}: {result}"
        );
        let text = result["content"][0]["text"].as_str().unwrap();
        assert!(
            text.contains(concat!("Running Shield ", env!("CARGO_PKG_VERSION"), ".")),
            "{name}: {text}"
        );
    }
}

/// Hooks run the installed Shield, so a session that cannot load it must not
/// report the project as configured.
#[test]
fn status_and_doctor_report_an_installed_shield_that_needs_a_reconnect() {
    use crate::mcp_io::update::install_fixture;
    let directory = assert_fs::TempDir::new().unwrap();
    let command =
        canonic_supervisor_kit::endpoint::local_path(directory.path().canonicalize().unwrap())
            .unwrap()
            .join(if cfg!(windows) {
                "shield.exe"
            } else {
                "shield"
            });
    let running = env!("CARGO_PKG_VERSION");
    let calls = [
        ("status", json!({})),
        ("status", json!({"compact":true})),
        ("doctor", json!({})),
        ("status", json!({"readiness_agent":"claude"})),
    ];
    for (installed, resident, reconnect) in [
        ("999.0.0", Some("another contract"), true),
        // The worker loads this one in place.
        ("999.0.0", None, false),
        // An installation that is not newer changes nothing.
        ("0.0.1", Some("another contract"), false),
    ] {
        install_fixture(&command, installed, resident);
        let (mut server, _project) = fixture(Some("claude"));
        server.installed_command = Some(command.clone());
        let mut messages = initialize(&json!({}), "claude-code").to_vec();
        for (index, (name, arguments)) in calls.iter().enumerate() {
            messages.push(tool(json!(index + 2), name, arguments));
        }
        let outputs = exchange(server, &messages);
        for (index, (name, arguments)) in calls.iter().enumerate() {
            let result = &reply(&outputs, &json!(index + 2))["result"];
            assert_eq!(result["isError"], false, "{result}");
            let data = &result["structuredContent"]["data"];
            if !reconnect {
                assert!(data["newer_shield"].is_null(), "{result}");
                continue;
            }
            assert_eq!(
                data["newer_shield"],
                json!({"running":running,"installed":installed}),
                "{result}"
            );
            // The readiness form has no state; its next action carries this.
            if arguments["readiness_agent"].is_null() {
                assert_eq!(data["state"], "attention", "{result}");
            }
            assert!(data["next"].is_null(), "{result}");
            let text = result["content"][0]["text"].as_str().unwrap();
            for part in [installed, running, "reconnect the Shield MCP server"] {
                assert!(text.contains(part), "{part}: {text}");
            }
            if *name == "doctor" {
                assert!(
                    data["checks"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|check| check["check"] == "mcp_outdated"),
                    "{result}"
                );
            }
        }
    }
}

/// A fixture project. The temporary root lives as long as this value.
pub(crate) struct Project {
    root: assert_fs::TempDir,
    pub(crate) review: Arc<crate::review::Context>,
}

impl Project {
    pub(crate) fn revision(&self) -> Value {
        crate::review::inspect(&self.review).unwrap()["policy_revision"].clone()
    }
}

/// A server for a fresh project whose enrolled agent is `agent`.
pub(crate) fn fixture(agent: Option<&str>) -> (Server, Project) {
    let root = assert_fs::TempDir::new().unwrap();
    let bundle = Bundle::capture("schema_version: 1\npacks: []\n", &[], None).unwrap();
    let mut context = crate::review::mcp::initialize_fixture(root.path(), &bundle);
    context.agent = agent.map(str::to_owned);
    let server = Server::for_review(context).unwrap();
    let review = server.review();
    (server, Project { root, review })
}

#[test]
fn readonly_tools_keep_the_project_and_handles_when_another_process_opens_it() {
    let (server, project) = fixture(Some("claude"));
    let old = server.review();
    // The first status retains a connection-scoped diagnostic handle.
    let status =
        crate::review::mcp::call(&old, &server.connection, "status", &json!({}), &|| Ok(()));
    assert!(
        status["data"]["policy_candidate_id"].is_string(),
        "{status}"
    );
    // A hook or CLI process opening the project changes no identity.
    assert_eq!(
        crate::review::open(project.root.path()).unwrap().project_id,
        old.project_id
    );
    let mut messages = initialize(&json!({}), "claude-code").to_vec();
    for (id, name) in [(2, "status"), (3, "pack_list"), (4, "doctor")] {
        messages.push(tool(json!(id), name, &json!({})));
    }
    let outputs = exchange(server, &messages);
    for id in [2, 3, 4] {
        let result = &reply(&outputs, &json!(id))["result"];
        assert_eq!(result["isError"], false, "{result}");
        assert_eq!(
            result["structuredContent"]["project_id"],
            old.project_id.as_str()
        );
    }
}

pub(crate) fn initialize(capabilities: &Value, client: &str) -> [Value; 2] {
    [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":VERSION,
            "capabilities":capabilities,"clientInfo":{"name":client,"version":"1"}}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
    ]
}

fn tool(id: Value, name: &str, arguments: &Value) -> Value {
    let mut request =
        json!({"jsonrpc":"2.0","method":"tools/call","params":{"name":name,"arguments":arguments}});
    request["id"] = id;
    request
}

fn frames(messages: &[Value]) -> Vec<u8> {
    messages
        .iter()
        .flat_map(|message| {
            let mut frame = serde_json::to_vec(message).unwrap();
            frame.push(b'\n');
            frame
        })
        .collect()
}

fn lines(output: &[u8]) -> Vec<Value> {
    String::from_utf8_lossy(output)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

pub(crate) fn test_options() -> stdio::Options {
    options(None)
}

/// Sends every message at once, then returns every output frame. Input stays
/// open until each request has a reply, because ending it cancels calls that
/// outlast the disconnect grace.
fn exchange(server: Server, messages: &[Value]) -> Vec<Value> {
    let transport = Transport::start(server);
    let input = transport.input.as_ref().unwrap();
    input.send(frames(messages)).unwrap();
    let requests = messages
        .iter()
        .filter(|message| message.get("id").is_some() && message.get("method").is_some())
        .count();
    let mut outputs = Vec::new();
    let mut replies = 0;
    while replies < requests {
        let output = transport.receive();
        replies += usize::from(output.get("method").is_none());
        outputs.push(output);
    }
    let (rest, result) = transport.close();
    result.unwrap();
    outputs.extend(rest);
    outputs
}

fn reply(outputs: &[Value], id: &Value) -> Value {
    outputs
        .iter()
        .find(|output| &output["id"] == id && output.get("method").is_none())
        .unwrap_or_else(|| panic!("no reply to {id}: {outputs:?}"))
        .clone()
}

fn evaluation(project: &Project, input: &Value) -> Value {
    json!({"input":input,"context":{"cwd":project.review.project_root,"environment":{}}})
}

fn argv(project: &Project) -> Value {
    evaluation(
        project,
        &json!({"kind":"argv","executable":"acme","arguments":["a b","λ","$(touch secret)"],"original_input":{"command":"acme"}}),
    )
}

/// One live connection: frames are sent and read one at a time.
pub(crate) struct Transport {
    input: Option<mpsc::SyncSender<Vec<u8>>>,
    output: mpsc::Receiver<Vec<u8>>,
    serving: Option<JoinHandle<Result<(), ServeError>>>,
}

pub(crate) struct Frames {
    incoming: mpsc::Receiver<Vec<u8>>,
    current: Cursor<Vec<u8>>,
}

impl Read for Frames {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if output.is_empty() {
            return Ok(0);
        }
        if self.current.position() == self.current.get_ref().len() as u64 {
            self.current = Cursor::new(self.incoming.recv().unwrap_or_default());
        }
        self.current.read(output)
    }
}

pub(crate) struct Responses {
    outgoing: mpsc::SyncSender<Vec<u8>>,
    current: Vec<u8>,
}

impl Write for Responses {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.current.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.outgoing
            .send(std::mem::take(&mut self.current))
            .map_err(|_| io::Error::other("fixture output closed"))
    }
}

impl Transport {
    pub(crate) fn start(server: Server) -> Self {
        Self::with_options(server, test_options())
    }

    pub(crate) fn with_options(server: Server, options: stdio::Options) -> Self {
        Self::with_runner(move |input, output| serve(server, input, output, &options))
    }

    pub(crate) fn with_runner(
        run: impl FnOnce(BufReader<Frames>, Responses) -> Result<(), ServeError> + Send + 'static,
    ) -> Self {
        let (input, incoming) = mpsc::sync_channel(8);
        let (outgoing, output) = mpsc::sync_channel(8);
        let serving = thread::spawn(move || {
            run(
                BufReader::new(Frames {
                    incoming,
                    current: Cursor::new(Vec::new()),
                }),
                Responses {
                    outgoing,
                    current: Vec::new(),
                },
            )
        });
        Self {
            input: Some(input),
            output,
            serving: Some(serving),
        }
    }

    pub(crate) fn send(&self, message: &Value) {
        self.input
            .as_ref()
            .unwrap()
            .send(frames(std::slice::from_ref(message)))
            .unwrap();
    }

    pub(crate) fn receive(&self) -> Value {
        // Only a hang should reach this; a busy machine can take many seconds.
        let bytes = self.output.recv_timeout(Duration::from_secs(60)).unwrap();
        serde_json::from_slice(bytes.strip_suffix(b"\n").unwrap_or(&bytes)).unwrap()
    }

    /// Sends a request and returns the next frame.
    pub(crate) fn request(&self, message: &Value) -> Value {
        self.send(message);
        self.receive()
    }

    pub(crate) fn call(&self, id: Value, name: &str, arguments: &Value) -> Value {
        self.request(&tool(id, name, arguments))
    }

    /// Closes the input and returns the remaining frames and the result.
    pub(crate) fn close(mut self) -> (Vec<Value>, Result<(), ServeError>) {
        self.input.take();
        let result = self.serving.take().unwrap().join().unwrap();
        let rest = self
            .output
            .try_iter()
            .map(|bytes| {
                serde_json::from_slice(bytes.strip_suffix(b"\n").unwrap_or(&bytes)).unwrap()
            })
            .collect();
        (rest, result)
    }
}

impl Drop for Transport {
    fn drop(&mut self) {
        self.input.take();
        if let Some(serving) = self.serving.take() {
            let _ = serving.join();
        }
    }
}

#[test]
fn catalog_publishes_every_tool_and_marks_all_state_changes_as_mutations() {
    let catalog = catalog(None).unwrap();
    assert_eq!(
        catalog.listing()["tools"],
        crate::review::mcp::tools()["tools"]
    );
    let mut mutations: Vec<_> = catalog
        .tools()
        .iter()
        .filter(|tool| !tool.read_only())
        .map(|tool| tool.name.as_str())
        .collect();
    mutations.sort_unstable();
    assert_eq!(
        mutations,
        [
            "disable",
            "enable",
            "history_configure",
            "mcp_setup",
            "pack_add",
            "pack_configure",
            "pack_remove",
            "pack_restore",
            "pack_update",
            "policy_apply",
            "policy_defer",
            "policy_draft_remove",
            "policy_propose",
            "policy_reject",
            "policy_review",
            "policy_withdraw",
            "registry_add",
            "registry_default",
            "registry_remove",
            "registry_trust",
            "request_approve",
            "request_deny",
            "review_defer",
            "rule_add",
            "rule_edit",
            "rule_remove",
            "session_grant_approve",
            "session_grant_propose",
            "session_grant_reconsider",
            "session_grant_revoke",
            "session_mode_set",
            "setup",
        ]
    );
}

#[test]
fn registered_host_tools_avoid_top_level_schema_unions() {
    for agent in ["claude", "codex"] {
        for tool in catalog(Some(agent)).unwrap().listing()["tools"]
            .as_array()
            .unwrap()
        {
            for keyword in ["oneOf", "anyOf", "allOf"] {
                assert!(
                    tool["inputSchema"].get(keyword).is_none(),
                    "{agent}: {tool}"
                );
            }
        }
    }
}

#[test]
fn legacy_skills_methods_are_refused_while_tools_keep_working() {
    for version in ["2025-06-18", "2025-11-25"] {
        for agent in [None, Some("claude"), Some("codex")] {
            let (server, project) = fixture(agent);
            let before = project.revision();
            let mut messages = initialize(&json!({}), "acme-client").to_vec();
            messages[0]["params"]["protocolVersion"] = json!(version);
            messages.extend([
                json!({"jsonrpc":"2.0","id":2,"method":"skills/list","params":{}}),
                json!({"jsonrpc":"2.0","id":3,"method":"skills/get","params":{"name":"acme-skill"}}),
                json!({"jsonrpc":"2.0","id":5,"method":"server/discover","params":{}}),
                tool(json!(6), "docs_list", &json!({"limit":1})),
                tool(json!(7), "policy_show", &json!({"status":"pending"})),
                tool(json!(8), "history_list", &json!({})),
            ]);
            let outputs = exchange(server, &messages);
            let initialized = reply(&outputs, &json!(1));
            assert_eq!(initialized["result"]["protocolVersion"], version);
            assert_eq!(
                initialized["result"]["capabilities"],
                json!({"tools":{"listChanged":false},"resources":{},"prompts":{"listChanged":false}})
            );
            for id in [2, 3, 5] {
                let refused = reply(&outputs, &json!(id));
                assert_eq!(refused["error"]["code"], rpc::METHOD_NOT_FOUND, "{refused}");
            }
            let docs = reply(&outputs, &json!(6));
            assert_eq!(docs["result"]["isError"], false, "{docs}");
            let pending = reply(&outputs, &json!(7));
            assert_eq!(
                pending["result"]["structuredContent"]["data"]["proposals"],
                json!([]),
                "{pending}"
            );
            let history = reply(&outputs, &json!(8));
            assert_eq!(history["result"]["isError"], false, "{history}");
            assert_eq!(project.revision(), before);
        }
    }
}

#[test]
fn documentation_tools_deliver_bundled_text_and_validate_page_arguments() {
    let (server, _project) = fixture(None);
    let mut messages = initialize(&json!({}), "Acme").to_vec();
    messages.extend([
        tool(json!(2), "docs_list", &json!({"limit":1})),
        tool(
            json!(3),
            "docs_search",
            &json!({"query":"operands","path":"policy-rules.md","limit":1}),
        ),
        tool(
            json!(4),
            "docs_read",
            &json!({"path":"policy-rules.md","limit":1}),
        ),
        tool(
            json!(5),
            "docs_read",
            &json!({"path":"policy-rules.md","start_line":0}),
        ),
        tool(
            json!(6),
            "docs_search",
            &json!({"query":"rule","limit":101}),
        ),
        tool(json!(7), "docs_read", &json!({"path":"missing.md"})),
        tool(
            json!(8),
            "docs_search",
            &json!({"query":"rule","path":"missing.md"}),
        ),
    ]);
    let outputs = exchange(server, &messages);
    for id in 2..=4 {
        let result = reply(&outputs, &json!(id));
        assert_eq!(result["result"]["isError"], false, "{result}");
        assert_eq!(
            result["result"]["structuredContent"]["data"]["version"],
            env!("CARGO_PKG_VERSION")
        );
    }
    let listed = reply(&outputs, &json!(2));
    assert!(listed["result"]["structuredContent"]["data"]["next_cursor"].is_string());
    let searched = reply(&outputs, &json!(3));
    assert_eq!(
        searched["result"]["structuredContent"]["data"]["matches"][0]["path"],
        "policy-rules.md"
    );
    let read = reply(&outputs, &json!(4));
    assert!(
        read["result"]["structuredContent"]["data"]["content"]
            .as_str()
            .unwrap()
            .starts_with("# ")
    );
    for id in [5, 6] {
        let result = reply(&outputs, &json!(id));
        assert_eq!(result["result"]["isError"], true, "{result}");
        assert_eq!(
            result["result"]["structuredContent"]["error"]["code"],
            "invalid_input"
        );
    }
    for id in [7, 8] {
        let result = reply(&outputs, &json!(id));
        assert_eq!(result["result"]["isError"], true, "{result}");
        assert_eq!(
            result["result"]["structuredContent"]["error"]["code"],
            "not_found"
        );
        assert_eq!(
            result["result"]["content"][0]["text"],
            "Unknown documentation page; call docs_list."
        );
        assert_eq!(
            result["result"]["content"][0]["text"],
            result["result"]["structuredContent"]["error"]["message"]
        );
    }
}

#[test]
fn enrolled_adapters_publish_their_own_apply_schema_and_claude_keeps_its_contract() {
    for agent in [
        Some("claude"),
        Some("gemini"),
        Some("agy"),
        Some("acme-agent"),
    ] {
        let listing = catalog(agent).unwrap().listing().clone();
        let apply = listing["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == "policy_apply")
            .unwrap();
        assert_eq!(
            apply["inputSchema"]["required"],
            json!(["proposal_id", "candidate_digest", "changes", "review"])
        );
        assert!(apply["inputSchema"].get("oneOf").is_none());
        assert_eq!(apply["inputSchema"]["additionalProperties"], false);
    }
    let listing = catalog(Some("codex")).unwrap().listing().clone();
    let apply = listing["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "policy_apply")
        .unwrap();
    assert_eq!(
        apply["inputSchema"]["required"],
        json!(["change", "reference"])
    );
    assert_eq!(apply["inputSchema"]["additionalProperties"], false);
}

#[test]
fn policy_evaluate_package_scripts_accept_empty_original_input_and_omitted_environment() {
    let (server, project) = fixture(Some("codex"));
    let revision = project.revision();
    let mut messages = initialize(&json!({}), "codex").to_vec();
    for (index, (package, arguments)) in [
        ("acme-generator", json!(["generate"])),
        (
            "acme-components",
            json!(["verify", "src/components/acme/acme.test.tsx"]),
        ),
        ("acme-device", json!(["launch"])),
        ("acme-web", json!(["check", "src/main.tsx"])),
        ("acme-preview", json!(["preview:device"])),
    ]
    .into_iter()
    .enumerate()
    {
        let cwd = project.root.path().join("packages").join(package);
        std::fs::create_dir_all(&cwd).unwrap();
        messages.push(tool(
            json!(index + 2),
            "policy_evaluate",
            &json!({"context":{"cwd":cwd},"input":{"kind":"argv","executable":"yarn","arguments":arguments,"original_input":{}}}),
        ));
    }
    let outputs = exchange(server, &messages);
    for index in 0..5 {
        let response = reply(&outputs, &json!(index + 2));
        assert!(response["error"].is_null(), "{response}");
        let result = &response["result"];
        assert_eq!(result["isError"], false, "{result}");
        let envelope = &result["structuredContent"];
        assert!(envelope["error"].is_null(), "{envelope}");
        assert_eq!(envelope["data"]["decision"], "ask", "{envelope}");
        assert!(envelope["data"]["candidate_id"].is_string());
    }
    assert_eq!(project.revision(), revision);
}

#[test]
fn evaluation_is_connection_local_and_never_executes_input() {
    for _ in 0..2 {
        let (server, project) = fixture(None);
        let mut shell = evaluation(
            &project,
            &json!({"kind":"shell","source":"acme read; sh -c 'acme write'","dialect":"posix","dialect_version":null,"original_input":{"command":"acme"}}),
        );
        shell["details"] = json!(true);
        let mut messages = initialize(&json!({}), "Acme").to_vec();
        messages.extend([
            json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
            tool(json!("λ"), "policy_evaluate", &argv(&project)),
            tool(json!(5), "policy_evaluate", &shell),
        ]);
        let outputs = exchange(server, &messages);
        assert_eq!(
            reply(&outputs, &json!(2))["result"]["tools"]
                .as_array()
                .unwrap()
                .len(),
            crate::review::mcp::tools()["tools"]
                .as_array()
                .unwrap()
                .len()
        );
        let report = reply(&outputs, &json!("λ"));
        let envelope = &report["result"]["structuredContent"];
        assert_eq!(envelope["project_id"], project.review.project_id);
        assert_eq!(envelope["data"]["decision"], "ask");
        assert_eq!(report["result"]["isError"], false);
        let message = report["result"]["content"][0]["text"].as_str().unwrap();
        assert!(message.contains("preview") && message.contains("does not authorize execution"));
        assert!(!message.contains("touch secret") && message.split_whitespace().count() <= 40);
        assert_eq!(
            serde_json::from_str::<Value>(report["result"]["content"][1]["text"].as_str().unwrap())
                .unwrap()["data"],
            envelope["data"]
        );
        let shell = &reply(&outputs, &json!(5))["result"]["structuredContent"]["data"];
        assert_eq!(shell["decision"], "ask");
        assert_eq!(
            shell["analysis_coverage"]["operations"][0]["request"]["cwd"],
            project.review.project_root
        );
    }
}

#[test]
fn guidance_uses_the_enrolled_agent_never_client_metadata() {
    for (agent, client, expected, absent) in [
        (
            Some("codex"),
            "claude-code",
            "The user's /permissions setting",
            "MCP form elicitation",
        ),
        (
            Some("claude"),
            "codex",
            "Policy changes require Shield's MCP confirmation form",
            "for Codex tool approval",
        ),
        (
            Some("acme-host"),
            "codex",
            "This host has no supported in-session approval adapter",
            "MCP confirmation form in default, auto and bypassPermissions modes",
        ),
        (
            None,
            "codex",
            "This host has no supported in-session approval adapter",
            "approval policy is never",
        ),
        (
            None,
            "claude-code",
            "This host has no supported in-session approval adapter",
            "MCP confirmation form in default, auto and bypassPermissions modes",
        ),
    ] {
        let (server, _project) = fixture(agent);
        let outputs = exchange(server, &initialize(&json!({}), client));
        let instructions = reply(&outputs, &json!(1))["result"]["instructions"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(instructions.contains(expected), "{instructions}");
        assert!(!instructions.contains(absent), "{instructions}");
        assert!(
            !instructions.contains("shield policy review"),
            "{instructions}"
        );
        let tools = crate::review::mcp::tools_for(agent);
        let names = tools["tools"].as_array().unwrap();
        for word in instructions.split(|c: char| !c.is_ascii_lowercase() && c != '_') {
            if word == "command_checks" {
                assert!(names.iter().any(|tool| {
                    tool["name"] == "policy_propose"
                        && tool["inputSchema"]["properties"][word].is_object()
                }));
            } else if word.contains('_') || matches!(word, "setup" | "status" | "doctor") {
                assert!(names.iter().any(|tool| tool["name"] == word), "{word}");
            }
        }
        assert!(instructions.contains("request_approve"), "{instructions}");
        assert!(
            instructions.contains("previews and chat cannot approve"),
            "{instructions}"
        );
    }
}

fn proposal_examples(transport: &Transport) -> Vec<Value> {
    let catalog = transport.request(&json!({"jsonrpc":"2.0","id":0,"method":"tools/list"}));
    catalog["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "policy_propose")
        .unwrap()["inputSchema"]["examples"]
        .as_array()
        .unwrap()
        .clone()
}

#[test]
fn rules_with_a_supported_cwd_exact_name_the_field_that_is_wrong() {
    let (server, project) = fixture(Some("codex"));
    let transport = Transport::start(server);
    let [start, ready] = initialize(&json!({}), "codex");
    transport.request(&start);
    transport.send(&ready);
    let revision = project.revision();
    let rule = |conditions: Value| {
        json!({"change":{"kind":"rule_add","rule":{
            "id":"verify-at-root","decision":"allow","conditions":conditions}}})
    };
    for (id, conditions, expected) in [
        (
            2,
            json!({"domain":"argv","executable":"acme-check","arguments":"verify",
                "cwd":{"exact":{"root":"project"}}}),
            "arguments.change.rule.conditions.arguments must be object",
        ),
        (
            3,
            json!({"domain":"argv","executabel":"acme-check",
                "arguments":{"kind":"exact","values":["verify"]},
                "cwd":{"exact":{"root":"project"}}}),
            "arguments.change.rule.conditions.executabel is not a supported field",
        ),
    ] {
        let rejected = transport.call(json!(id), "policy_propose", &rule(conditions));
        assert_eq!(rejected["result"]["isError"], true);
        let message = rejected["result"]["structuredContent"]["error"]["message"]
            .as_str()
            .unwrap();
        assert!(message.contains(expected), "{rejected}");
        assert!(!message.contains("cwd.exact"), "{rejected}");
    }
    assert_eq!(project.revision(), revision);
    transport.close().1.unwrap();
}

#[test]
fn published_rule_examples_keep_command_scope_and_report_invalid_paths() {
    let (server, project) = fixture(Some("codex"));
    let transport = Transport::start(server);
    let [start, ready] = initialize(&json!({}), "codex");
    transport.request(&start);
    transport.send(&ready);
    let revision = project.revision();
    let examples = proposal_examples(&transport);
    let mut fixed = json!({"change":{"kind":"rule_add","rule":{
        "id":"verify-at-root","decision":"allow","conditions":{"domain":"argv",
            "executable":"acme-check","arguments":{"kind":"exact","values":["verify"]},
            "cwd":{"exact":"/acme/project"}}}}});
    let rejected = transport.call(json!(2), "policy_propose", &fixed);
    assert_eq!(rejected["result"]["isError"], true);
    let message = rejected["result"]["structuredContent"]["error"]["message"]
        .as_str()
        .unwrap();
    assert!(
        message.contains("arguments.change.rule.conditions.cwd.exact must be object"),
        "{rejected}"
    );
    assert!(!message.contains("/acme/project"), "{rejected}");
    assert!(
        message.contains("\"cwd\":{\"exact\":{\"root\":\"project\"}}"),
        "{rejected}"
    );
    assert!(
        message.contains("within also matches subdirectories"),
        "{rejected}"
    );
    assert_eq!(project.revision(), revision);
    fixed["change"]["rule"]["conditions"]["cwd"] = json!({"exact":{"root":"project"}});
    let fixed = transport.call(json!(3), "policy_propose", &fixed);
    assert_eq!(fixed["result"]["isError"], false, "{fixed}");
    let fixed = &fixed["result"]["structuredContent"]["data"]["after_candidate_id"];

    let mut recurring = examples[0].clone();
    let root = &project.review.project_root;
    for check in recurring["command_checks"].as_array_mut().unwrap() {
        check["context"]["cwd"] = json!(root);
    }
    let proposed = transport.call(json!(4), "policy_propose", &recurring);
    assert_eq!(proposed["result"]["isError"], false, "{proposed}");
    let candidate = &proposed["result"]["structuredContent"]["data"]["after_candidate_id"];
    let nested = std::path::Path::new(root).join("nested");
    std::fs::create_dir(&nested).unwrap();
    let nested = nested.to_str().unwrap();
    for (index, candidate, cwd, arguments, expected) in [
        (5, fixed, root.as_str(), &["verify"][..], "allow"),
        (6, fixed, nested, &["verify"][..], "ask"),
        (
            7,
            candidate,
            root.as_str(),
            &["verify", "--verbose"][..],
            "allow",
        ),
        (
            8,
            candidate,
            nested,
            &["verify", "--format=json"][..],
            "allow",
        ),
        (
            9,
            candidate,
            root.as_str(),
            &["verify", "--write"][..],
            "ask",
        ),
        (
            10,
            candidate,
            nested,
            &["verify", "--", "--verbose"][..],
            "ask",
        ),
    ] {
        let result = transport.call(
            json!(index),
            "policy_evaluate",
            &json!({
                "candidate_id":candidate,"input":{"kind":"argv","executable":"acme-check","arguments":arguments,"original_input":{}},"context":{"cwd":cwd}}),
        );
        assert_eq!(
            result["result"]["structuredContent"]["data"]["decision"], expected,
            "{result}"
        );
    }
    assert_eq!(project.revision(), revision);
    transport.close().1.unwrap();
}

#[test]
fn published_rule_examples_keep_fetch_scope() {
    let (server, project) = fixture(Some("codex"));
    let transport = Transport::start(server);
    let [start, ready] = initialize(&json!({}), "codex");
    transport.request(&start);
    transport.send(&ready);
    let revision = project.revision();
    let examples = proposal_examples(&transport);
    let proposed = transport.call(json!(7), "policy_propose", &examples[1]);
    assert_eq!(proposed["result"]["isError"], false, "{proposed}");
    let candidate = &proposed["result"]["structuredContent"]["data"]["after_candidate_id"];
    for (index, source, expected) in [
        (8, "curl -q http://localhost:3000/health", "allow"),
        (9, "curl -q -I http://127.0.0.1:8080/health", "allow"),
        (10, "curl -q -L http://localhost:3000/health", "ask"),
        (11, "curl -q -X POST http://localhost:3000/health", "ask"),
        (12, "curl -q https://example.com/", "ask"),
    ] {
        let result = transport.call(
            json!(index),
            "policy_evaluate",
            &json!({"candidate_id":candidate,
                "input":{"kind":"shell","source":source,"dialect":"bash","original_input":{}},
                "context":{"cwd":project.review.project_root}}),
        );
        assert_eq!(
            result["result"]["structuredContent"]["data"]["decision"], expected,
            "{result}"
        );
    }
    assert_eq!(project.revision(), revision);
    transport.close().1.unwrap();
}

#[test]
fn authority_claims_and_schema_mismatches_return_shield_invalid_input() {
    let (server, project) = fixture(None);
    let mut messages = initialize(&json!({}), "Acme").to_vec();
    let keys = ["project", "cwd", "config", "approved", "profile"];
    for (id, key) in keys.iter().enumerate() {
        let mut arguments = argv(&project);
        arguments[key] = json!("SECRET");
        messages.push(tool(json!(10 + id), "policy_evaluate", &arguments));
    }
    messages.extend([
        tool(json!(20), "policy_evaluate", &json!({})),
        tool(json!(21), "status", &json!({"config":"secret"})),
        json!({"jsonrpc":"2.0","id":22,"method":"tools/call","params":{"name":"status"}}),
        tool(
            json!(23),
            "rule_list",
            &json!({"rule_ref":{"scope":"custom","rule_id":"acme"},"limit":1}),
        ),
        tool(json!(24), "policy_propose", &json!({})),
        tool(
            json!(25),
            "policy_propose",
            &json!({
                "change":{"kind":"rule_remove","rule_id":"acme"},
                "changes":[{"kind":"rule_remove","rule_id":"acme"}]
            }),
        ),
    ]);
    let outputs = exchange(server, &messages);
    for id in (10..10 + keys.len()).chain([20, 21, 23, 24, 25]) {
        let rejected = reply(&outputs, &json!(id));
        assert_eq!(rejected["result"]["isError"], true, "{rejected}");
        assert_eq!(
            rejected["result"]["structuredContent"]["error"]["code"],
            "invalid_input"
        );
        // The reply names what to correct, never the submitted values.
        let text = rejected["result"]["content"][0]["text"].as_str().unwrap();
        assert!(
            text.starts_with("Tool arguments do not match the input schema: ")
                && text.ends_with(" Correct the arguments and retry."),
            "{text}"
        );
        assert!(!rejected.to_string().to_lowercase().contains("secret"));
    }
    assert_eq!(reply(&outputs, &json!(22))["result"]["isError"], false);
}

#[test]
fn nul_characters_in_tool_arguments_return_invalid_input_before_dispatch() {
    let (server, _project) = fixture(Some("codex"));
    let transport = Transport::start(server);
    for message in initialize(&json!({}), "Acme") {
        transport.send(&message);
    }
    assert!(transport.receive()["result"].is_object());
    let rule = |reason: &str| {
        json!({"id":"acme-read","decision":"allow","reason":reason,
            "conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"any"}}})
    };
    for (id, arguments) in [
        (
            2,
            json!({"change":{"kind":"rule_add","rule":rule("Acme")},"agent_reason":"Acme\0read"}),
        ),
        (
            3,
            json!({"change":{"kind":"rule_add","rule":rule("Acme\0read")}}),
        ),
        (
            4,
            json!({"change":{"kind":"rule_add","rule":rule("Acme")},"idem\0potency_key":"acme"}),
        ),
    ] {
        let rejected = transport.call(json!(id), "policy_propose", &arguments);
        assert_eq!(rejected["id"], id, "{rejected}");
        assert_eq!(rejected["result"]["isError"], true, "{rejected}");
        assert_eq!(
            rejected["result"]["structuredContent"]["error"]["code"], "invalid_input",
            "{rejected}"
        );
    }
    let listed = transport.call(json!(5), "policy_show", &json!({"status":"pending"}));
    assert_eq!(listed["result"]["isError"], false, "{listed}");
    assert_eq!(
        listed["result"]["structuredContent"]["data"]["proposals"],
        json!([]),
        "{listed}"
    );
}

#[test]
fn rule_list_schema_distinguishes_exact_lookup_from_paged_listing_without_root_unions() {
    let catalog = crate::mcp::catalog(None).unwrap();
    let rule_list = catalog
        .tools()
        .iter()
        .find(|tool| tool.name == "rule_list")
        .expect("rule_list tool");
    for forbidden in ["oneOf", "anyOf", "allOf"] {
        assert!(
            rule_list.input_schema.get(forbidden).is_none(),
            "rule_list must not have top-level {forbidden}"
        );
    }
    let props = &rule_list.input_schema["properties"];
    let exact = props["rule_ref"]["description"]
        .as_str()
        .expect("rule_ref description");
    assert!(
        exact.contains("candidate_id") && exact.contains("limit") && exact.contains("cursor"),
        "{exact}"
    );
    for field in ["limit", "cursor"] {
        let description = props[field]["description"]
            .as_str()
            .unwrap_or_else(|| panic!("missing description for {field}"));
        assert!(description.contains("rule_ref"), "{field}: {description}");
    }
    assert!(
        props["cursor"]["description"]
            .as_str()
            .unwrap()
            .contains("invalid_cursor"),
        "kit cursor guidance preserved"
    );
    for field in ["section", "pack_selector", "scope", "query"] {
        let description = props[field]["description"]
            .as_str()
            .unwrap_or_else(|| panic!("missing description for {field}"));
        assert!(description.contains("List-only"), "{field}: {description}");
    }
    let candidate = props["candidate_id"]["description"]
        .as_str()
        .expect("candidate_id description");
    assert!(
        candidate.contains("policy_evaluate") && candidate.contains("policy_candidate_id"),
        "{candidate}"
    );
}

#[test]
fn rule_schema_accepts_a_candidate_handle_with_an_exact_reference() {
    let (server, _project) = fixture(None);
    let mut messages = initialize(&json!({}), "Acme").to_vec();
    messages.push(tool(
        json!(7),
        "rule_list",
        &json!({
            "candidate_id":"candidate-unavailable",
            "rule_ref":{"scope":"custom","rule_id":"acme"}
        }),
    ));
    messages.push(tool(
        json!(8),
        "rule_list",
        &json!({
            "candidate_id":"candidate-unavailable",
            "rule_ref":{"scope":"custom","rule_id":"acme"},"limit":1
        }),
    ));
    messages.push(tool(
        json!(9),
        "rule_list",
        &json!({
            "rule_ref":{"scope":"custom","rule_id":"acme"},"query":"acme"
        }),
    ));
    messages.push(tool(json!(10), "rule_list", &json!({"limit":"bad"})));
    let outputs = exchange(server, &messages);
    let result = reply(&outputs, &json!(7));
    assert_eq!(
        result["result"]["structuredContent"]["error"]["code"],
        "candidate_unavailable"
    );
    for id in [8, 9] {
        let rejected = reply(&outputs, &json!(id));
        let error = &rejected["result"]["structuredContent"]["error"];
        assert_eq!(error["code"], "invalid_input");
        let message = error["message"].as_str().unwrap();
        assert!(
            message.contains("Exact rule_ref lookups")
                && message.contains("candidate_id")
                && message.contains("omit paging"),
            "{id}: {message}"
        );
    }
    let bad_limit = reply(&outputs, &json!(10));
    let bad_message = bad_limit["result"]["structuredContent"]["error"]["message"]
        .as_str()
        .unwrap();
    assert!(
        !bad_message.contains("Exact rule_ref lookups"),
        "{bad_message}"
    );
}

#[test]
fn rule_list_reports_missing_pack_selector_only_for_sections_that_require_it() {
    let (server, _project) = fixture(None);
    let mut messages = initialize(&json!({}), "Acme").to_vec();
    for (id, section) in [(2, "invocations"), (3, "command_sets"), (4, "shared")] {
        messages.push(tool(json!(id), "rule_list", &json!({"section":section})));
    }
    let outputs = exchange(server, &messages);
    for id in [2, 3] {
        let response = reply(&outputs, &json!(id));
        let result = &response["result"];
        assert_eq!(result["isError"], true, "{response}");
        let error = &result["structuredContent"]["error"];
        assert_eq!(error["code"], "invalid_input", "{response}");
        for message in [&error["message"], &result["content"][0]["text"]] {
            let message = message.as_str().unwrap();
            assert!(
                message.contains("pack_selector") && message.contains("required"),
                "{message}"
            );
            assert!(!message.contains("shared"), "{message}");
        }
    }
    let shared = reply(&outputs, &json!(4));
    assert_eq!(shared["result"]["isError"], false, "{shared}");
}

#[test]
fn structured_errors_carry_the_same_recovery_as_the_text_summary() {
    let (server, _project) = fixture(None);
    let mut messages = initialize(&json!({}), "Acme").to_vec();
    let calls = [
        (
            "rule_list",
            json!({"candidate_id":"candidate-unavailable","rule_ref":{"scope":"custom","rule_id":"acme"}}),
            "candidate_unavailable",
            "status",
        ),
        (
            "pack_list",
            json!({"cursor":"acme-cursor"}),
            "invalid_cursor",
            "without a cursor",
        ),
        (
            "policy_show",
            json!({"proposal_id":"acme-missing"}),
            "not_found",
            "List current records",
        ),
    ];
    for (id, (name, arguments, _, _)) in calls.iter().enumerate() {
        messages.push(tool(json!(10 + id), name, arguments));
    }
    let outputs = exchange(server, &messages);
    for (id, (_, _, code, recovery)) in calls.iter().enumerate() {
        let result = &reply(&outputs, &json!(10 + id))["result"];
        assert_eq!(result["isError"], true, "{result}");
        let error = &result["structuredContent"]["error"];
        assert_eq!(error["code"], *code, "{result}");
        let message = error["message"].as_str().unwrap();
        assert!(message.contains(recovery), "{message}");
        assert_eq!(
            result["content"][0]["text"],
            format!("{}.", message.trim_end_matches('.'))
        );
    }
    let cancelled = json!({"error":crate::review::mcp::cancelled_error()});
    assert!(
        cancelled["error"]["message"]
            .as_str()
            .unwrap()
            .contains("Inspect current state")
    );
    assert!(messages::summary("status", None, &cancelled).contains("Inspect current state"));
}

#[test]
fn proposals_put_the_adapter_activation_route_in_structured_data() {
    for (agent, route) in [
        ("claude", "for MCP confirmation"),
        ("codex", "for Codex approval"),
        ("gemini", "for MCP form confirmation"),
        ("agy", "for MCP form confirmation"),
    ] {
        let (server, _project) = fixture(Some(agent));
        let transport = Transport::start(server);
        for message in initialize(&json!({}), "acme-client") {
            transport.send(&message);
        }
        assert!(transport.receive()["result"].is_object());
        let proposal = transport.call(
            json!(2),
            "policy_propose",
            &json!({"change":{"kind":"rule_add","rule":{"id":"acme-read","decision":"allow",
                "conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"any"}}}}}),
        );
        let next = proposal["result"]["structuredContent"]["data"]["next_action"]
            .as_str()
            .unwrap_or_else(|| panic!("missing activation route for {agent}: {proposal}"));
        assert!(next.contains(route), "{next}");
        assert!(
            next.contains("policy_apply accepts apply_arguments unchanged"),
            "{next}"
        );
        assert!(
            proposal["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .ends_with(next)
        );
    }
}

#[test]
fn frames_messages_and_output_failures_end_the_connection_within_shield_limits() {
    struct Counted {
        input: Cursor<Vec<u8>>,
        count: Arc<std::sync::atomic::AtomicUsize>,
    }
    impl Read for Counted {
        fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
            let count = self.input.read(bytes)?;
            self.count
                .fetch_add(count, std::sync::atomic::Ordering::Relaxed);
            Ok(count)
        }
    }
    impl io::BufRead for Counted {
        fn fill_buf(&mut self) -> io::Result<&[u8]> {
            self.input.fill_buf()
        }
        fn consume(&mut self, count: usize) {
            self.count
                .fetch_add(count, std::sync::atomic::Ordering::Relaxed);
            self.input.consume(count);
        }
    }
    struct Broken;
    impl Write for Broken {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::other("SECRET"))
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    for bytes in [vec![b' '; MAX_MESSAGE + 5], b"{}".to_vec()] {
        let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let input = Counted {
            input: Cursor::new(bytes),
            count: count.clone(),
        };
        let mut output = Vec::new();
        assert!(serve(fixture(None).0, input, &mut output, &test_options()).is_err());
        assert!(count.load(std::sync::atomic::Ordering::Relaxed) <= MAX_MESSAGE + 1);
        assert_eq!(lines(&output)[0]["error"]["code"], -32700);
    }

    let ping = frames(&[json!({"jsonrpc":"2.0","id":1,"method":"ping"})]);
    assert!(serve(fixture(None).0, Cursor::new(ping), Broken, &test_options()).is_err());

    let limit = usize::try_from(MAX_MESSAGES).unwrap();
    let notices = b"{\"jsonrpc\":\"2.0\",\"method\":\"acme/unknown\"}\n".repeat(limit + 1);
    let mut output = Vec::new();
    assert!(
        serve(
            fixture(None).0,
            Cursor::new(notices),
            &mut output,
            &test_options()
        )
        .is_err()
    );
    let refused = lines(&output);
    assert_eq!(refused.len(), 1);
    assert_eq!(
        refused[0]["error"]["message"],
        "Session message limit reached"
    );
}

#[test]
fn shield_calls_use_the_connection_lifetime_instead_of_an_execution_budget() {
    let (server, _project) = fixture(None);
    let transport = Transport::with_options(
        server,
        stdio::Options {
            timeout: Duration::ZERO,
            ..test_options()
        },
    );
    let [init, initialized] = initialize(&json!({}), "Acme");
    transport.request(&init);
    transport.send(&initialized);
    let response = transport.call(json!(2), "status", &json!({}));
    assert_eq!(response["result"]["isError"], false, "{response}");
}

/// Shield uses one FIFO lane holding up to 64 calls.
#[test]
fn tool_calls_queue_in_order_without_an_execution_deadline() {
    let options = test_options();
    let tools = &options.lanes[0];
    assert_eq!((tools.workers, tools.capacity), (1, MAX_QUEUED_CALLS));
    assert_eq!(options.budget_start, stdio::BudgetStart::Never);
}

/// A burst of calls waits its turn: none is refused as busy, and each runs.
#[test]
fn a_burst_of_calls_is_queued_and_answered_instead_of_refused() {
    let (server, _project) = fixture(None);
    let mut messages = initialize(&json!({}), "Acme").to_vec();
    let ids: Vec<u64> = (2..2 + 3 * 8).collect();
    for id in &ids {
        messages.push(tool(json!(id), "status", &json!({})));
    }
    let frames = exchange(server, &messages);
    for id in ids {
        let answer = reply(&frames, &json!(id));
        assert!(answer["error"].is_null(), "{id}: {answer}");
        assert!(answer["result"].is_object(), "{id}: {answer}");
    }
}

/// The catalog publishes review-preparing tools as mutations.
#[test]
fn review_preparing_tools_are_published_changes() {
    let catalog = crate::review::mcp::tools();
    for tool in catalog["tools"].as_array().unwrap() {
        let name = tool["name"].as_str().unwrap();
        if crate::review::mcp::prepares_review(name) {
            assert_eq!(tool["annotations"]["readOnlyHint"], false, "{name}");
        }
    }
    for name in [
        "policy_propose",
        "rule_add",
        "rule_edit",
        "rule_remove",
        "pack_add",
        "pack_update",
        "pack_remove",
        "pack_configure",
    ] {
        assert!(
            catalog["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|tool| tool["name"] == name),
            "{name} is not published"
        );
    }
}
