use super::*;
use crate::workspaces::mcp::Client;

pub(super) fn fixture_path(runtime: &Runtime) -> String {
    let tools = runtime.manager.temp().join("relay-bin");
    fs::create_dir(&tools).unwrap();
    for kind in ["claude", "codex"] {
        let executable = tools.join(kind);
        fs::write(
            &executable,
            include_str!("../../../fixtures/agent-relay-host.py"),
        )
        .unwrap();
        fs::set_permissions(
            executable,
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )
        .unwrap();
    }
    format!("{}:/usr/bin:/bin", tools.display())
}

pub(super) fn connect(runtime: &Runtime, path: &str) -> Client {
    Client::start_with_env(
        &runtime.manager.root,
        &runtime.manager.checkout,
        &[("PATH", path)],
    )
}

#[test]
fn agent_relay_keeps_a_codex_startup_child_in_another_group_owned() {
    assert_relay_keeps_startup_child_owned("codex");
}

#[test]
fn agent_relay_keeps_a_claude_startup_child_in_another_group_owned() {
    assert_relay_keeps_startup_child_owned("claude");
}

fn assert_relay_keeps_startup_child_owned(kind: &str) {
    use nix::{sys::signal::kill, unistd::Pid};

    let runtime = Runtime::new(json!({"version":2}));
    let path = fixture_path(&runtime);
    let mut parent = connect(&runtime, &path);
    let reply = parent.modern(
        "tools/call",
        json!({"name":"agent_run","arguments":{
            "kind":kind,"model":"fixture-process-group","prompt":"Ask for the fixture label"
        }}),
    );
    assert_eq!(
        reply["result"]["resultType"], "input_required",
        "{kind}: {reply}"
    );
    let child = Pid::from_raw(
        fs::read_to_string(runtime.manager.checkout.join("relay-child-pid"))
            .unwrap()
            .parse()
            .unwrap(),
    );
    assert_eq!(nix::unistd::getpgid(Some(child)).unwrap(), child);
    assert_eq!(kill(child, None), Ok(()), "{kind} startup child is alive");
    let deadline = Instant::now() + Duration::from_secs(3);
    assert!(parent.close().success());
    loop {
        // A slow disconnect must not let the fixture's own exit count as cleanup.
        assert!(
            Instant::now() < deadline,
            "the {kind} relay child did not exit within the disconnect deadline"
        );
        if kill(child, None) == Err(nix::errno::Errno::ESRCH) {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let stopped = runtime.wait(|status| status["state"] == "stopped");
    assert!(
        !stopped["executions"][0]["failure"]
            .as_str()
            .is_some_and(|failure| failure.contains("process_escaped")),
        "{kind}: {stopped}"
    );
}

#[test]
fn agent_relay_reports_its_managed_startup_failure_without_private_output() {
    let runtime = Runtime::new(json!({"version":2}));
    let path = fixture_path(&runtime);
    let mut parent = connect(&runtime, &path);
    let reply = parent.modern(
        "tools/call",
        json!({"name":"agent_run","arguments":{
            "kind":"codex","model":"fixture-startup-failure","prompt":"Do not deliver this prompt"
        }}),
    );
    let error = &reply["result"]["structuredContent"]["error"];
    assert_eq!(error["code"], "agent_execution_failed", "{reply}");
    let context = &error["context"];
    assert_eq!(context["reason"], "target_failed", "{reply}");
    assert_eq!(context["message"], "command: job_failed", "{reply}");
    assert_eq!(context["exit_code"], 23, "{reply}");
    assert!(!reply.to_string().contains("fixture private startup stderr"));
    let execution = context["execution"].as_str().unwrap();
    let state = runtime.wait(|status| status["state"] == "stopped");
    let retained = state["executions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|record| record["id"] == execution)
        .unwrap();
    assert_eq!(retained["phase"], "failed", "{state}");
    assert_eq!(retained["failure"], context["message"], "{state}");
    assert!(parent.close().success());
}

#[cfg(debug_assertions)]
#[test]
fn agent_relay_reports_a_guard_failure_before_the_native_pipe_opens() {
    let runtime = Runtime::new(json!({"version":2}));
    let path = fixture_path(&runtime);
    let fault = user_dir(&runtime.manager.root).join("guard-startup-command");
    fs::write(&fault, "fail").unwrap();
    let mut parent = connect(&runtime, &path);
    let result = parent.call(
        "agent_run",
        json!({"kind":"codex","prompt":"Never deliver this prompt"}),
    );
    assert_eq!(
        result["error"]["code"], "agent_execution_failed",
        "{result}"
    );
    let context = &result["error"]["context"];
    assert_eq!(context["message"], "process_handshake", "{result}");
    let state = runtime.wait(|status| status["state"] == "stopped");
    assert_eq!(
        context["execution"], state["executions"][0]["id"],
        "{state}"
    );
    assert_eq!(
        state["executions"][0]["failure"], context["message"],
        "{state}"
    );
    assert!(!fault.exists());
    assert!(parent.close().success());
}

#[test]
fn agent_relay_mcp_turns_are_bound_to_the_starting_connection_and_call() {
    let runtime = Runtime::new(json!({"version":2}));
    let path = fixture_path(&runtime);
    for kind in ["claude", "codex"] {
        let mut parent = connect(&runtime, &path);
        let mut other = connect(&runtime, &path);
        let args = json!({"kind":kind,"prompt":"Ask for the fixture label"});
        let mut call = json!({"name":"agent_run","arguments":args});
        let interim = parent.modern("tools/call", call.clone());
        let interim = &interim["result"];
        assert_eq!(interim["resultType"], "input_required", "{interim}");
        let requests = interim["inputRequests"].as_object().unwrap();
        let (key, question) = requests.iter().next().unwrap();
        assert!(
            question["params"]["message"]
                .as_str()
                .unwrap()
                .contains("fixture-server")
        );
        call["requestState"] = interim["requestState"].clone();
        call["inputResponses"][key] =
            json!({"action":"accept","content":{"label":"operator label"}});
        assert_eq!(
            other.modern("tools/call", call.clone())["error"]["code"],
            -32602
        );
        let mut wrong = call.clone();
        wrong["arguments"]["prompt"] = json!("different call");
        assert_eq!(parent.modern("tools/call", wrong)["error"]["code"], -32602);
        let mut wrong = call.clone();
        wrong["_meta"] = json!({
            canonic_mcp_kit::modern::VERSION_KEY:canonic_mcp_kit::modern::PROTOCOL_VERSION,
            canonic_mcp_kit::modern::CAPABILITIES_KEY:{"elicitation":{"form":{}}},
            canonic_mcp_kit::modern::CLIENT_KEY:{"name":"different client","version":"1.0"}
        });
        parent.send(
            &json!({"jsonrpc":"2.0","id":"different-client","method":"tools/call","params":wrong}),
        );
        let reply = parent.recv();
        assert_eq!(reply["id"], "different-client", "{reply}");
        assert_eq!(reply["error"]["code"], -32602, "{reply}");
        let mut wrong = call.clone();
        wrong["inputResponses"][key]["content"]["label"] = json!(42);
        assert_eq!(parent.modern("tools/call", wrong)["error"]["code"], -32602);
        let final_reply = parent.modern("tools/call", call.clone());
        let final_result = &final_reply["result"]["structuredContent"]["data"];
        assert_eq!(final_result["outcome"], "completed", "{final_reply}");
        assert_eq!(final_result["text"], "operator label", "{final_reply}");
        assert_eq!(parent.modern("tools/call", call)["error"]["code"], -32602);

        if kind == "claude" {
            assert!(final_result.get("resume").is_none(), "{final_reply}");
        } else {
            assert_codex_follow_up(&mut parent, &mut other, final_result);
        }

        let abandoned = parent.modern("tools/call", json!({"name":"agent_run","arguments":args}));
        let abandoned = &abandoned["result"];
        assert_eq!(abandoned["resultType"], "input_required", "{abandoned}");
        assert!(parent.close().success());
        assert!(other.close().success());
    }
    runtime.wait(|status| status["state"] == "stopped");
}

fn assert_codex_follow_up(parent: &mut Client, other: &mut Client, initial: &Value) {
    let mut follow_up = json!({"name":"agent_run","arguments":{
        "kind":"codex","prompt":"Ask again","resume":initial["resume"].as_str().unwrap()
    }});
    let rejected = |client: &mut Client, call: &Value| {
        let reply = client.modern("tools/call", call.clone());
        assert_eq!(reply["result"]["isError"], true, "{reply}");
    };
    rejected(other, &follow_up);
    let mut wrong_kind = follow_up.clone();
    wrong_kind["arguments"]["kind"] = json!("claude");
    rejected(parent, &wrong_kind);
    let interim = parent.modern("tools/call", follow_up.clone());
    assert_eq!(
        interim["result"]["resultType"], "input_required",
        "{interim}"
    );
    rejected(parent, &follow_up);
    let (key, _) = interim["result"]["inputRequests"]
        .as_object()
        .unwrap()
        .iter()
        .next()
        .unwrap();
    follow_up["requestState"] = interim["result"]["requestState"].clone();
    follow_up["inputResponses"][key] =
        json!({"action":"accept","content":{"label":"second label"}});
    let reply = parent.modern("tools/call", follow_up);
    let second = &reply["result"]["structuredContent"]["data"];
    assert_eq!(second["outcome"], "completed", "{reply}");
    assert_eq!(second["text"], "second label", "{reply}");
    assert_ne!(second["execution"], initial["execution"]);
    assert_ne!(second["resume"], initial["resume"]);

    let mismatch = parent.modern("tools/call", json!({"name":"agent_run","arguments":{
        "kind":"codex","prompt":"Never deliver this prompt","model":"fixture-mismatch","resume":second["resume"]
    }}));
    assert_eq!(
        mismatch["result"]["structuredContent"]["error"]["code"], "agent_protocol",
        "{mismatch}"
    );
}

#[test]
fn agent_relay_withdraws_legacy_input_and_publishes_the_next_live_question() {
    let runtime = Runtime::new(json!({"version":2}));
    let path = fixture_path(&runtime);
    for kind in ["codex", "claude"] {
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_hub"));
        command.env("PATH", &path);
        let mut parent =
            Client::launch_command(&runtime.manager.root, &runtime.manager.checkout, command);
        parent.initialize("2025-06-18", json!({"elicitation":{}}));
        let id = parent.request("agent_run", json!({"kind":kind,"prompt":"Withdraw first"}));
        let first = parent.recv();
        assert_eq!(first["method"], "elicitation/create", "{first}");
        fs::write(
            runtime
                .manager
                .checkout
                .join(format!("relay-fixture-{kind}")),
            "withdraw\n",
        )
        .unwrap();
        let cancelled = parent.recv();
        assert_eq!(
            cancelled["method"], "notifications/cancelled",
            "{cancelled}"
        );
        assert_eq!(cancelled["params"]["requestId"], first["id"], "{cancelled}");
        let second = parent.recv();
        assert_eq!(second["method"], "elicitation/create", "{second}");
        assert_ne!(second["id"], first["id"]);
        parent.send(&json!({"jsonrpc":"2.0","id":second["id"],"result":{
            "action":"accept","content":{"label":"live question"}
        }}));
        let result = parent.result(id);
        assert_eq!(result["data"]["text"], "live question", "{result}");
        assert!(parent.close().success());
    }
}

#[test]
fn agent_relay_retires_modern_input_when_its_child_exits() {
    let runtime = Runtime::new(json!({"version":2}));
    let path = fixture_path(&runtime);
    let mut parent = connect(&runtime, &path);
    let mut call =
        json!({"name":"agent_run","arguments":{"kind":"codex","prompt":"Exit while waiting"}});
    let interim = parent.modern("tools/call", call.clone());
    assert_eq!(
        interim["result"]["resultType"], "input_required",
        "{interim}"
    );
    let key = interim["result"]["inputRequests"]
        .as_object()
        .unwrap()
        .keys()
        .next()
        .unwrap();
    call["requestState"] = interim["result"]["requestState"].clone();
    call["inputResponses"][key] = json!({"action":"accept","content":{"label":"late answer"}});
    fs::write(
        runtime.manager.checkout.join("relay-fixture-codex"),
        "exit\n",
    )
    .unwrap();
    runtime.wait(|status| status["state"] == "stopped");
    let late = parent.modern("tools/call", call);
    assert_eq!(late["error"]["code"], -32602, "{late}");
    let next = parent.modern("tools/call", json!({"name":"agent_run","arguments":{"kind":"codex","prompt":"Ask for the fixture label"}}));
    assert_eq!(next["result"]["resultType"], "input_required", "{next}");
    assert!(parent.close().success());
}
