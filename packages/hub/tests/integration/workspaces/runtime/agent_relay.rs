use super::*;
use crate::workspaces::mcp::Client;

fn fixture_path(runtime: &Runtime) -> String {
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

fn connect(runtime: &Runtime, path: &str) -> Client {
    Client::start_with_env(
        &runtime.manager.root,
        &runtime.manager.checkout,
        &[("PATH", path)],
    )
}

#[test]
fn agent_relay_mcp_turns_are_bound_to_the_starting_connection_and_call() {
    let runtime = Runtime::new(json!({"version":2}));
    let path = fixture_path(&runtime);
    for kind in ["claude", "codex"] {
        let mut parent = connect(&runtime, &path);
        let mut other = connect(&runtime, &path);
        let args = json!({"kind":kind,"prompt":"Ask for the fixture label"});
        let mut call = json!({"name":"agent_run_relay","arguments":args});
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

        let abandoned = parent.modern(
            "tools/call",
            json!({"name":"agent_run_relay","arguments":args}),
        );
        let abandoned = &abandoned["result"];
        assert_eq!(abandoned["resultType"], "input_required", "{abandoned}");
        assert!(parent.close().success());
        assert!(other.close().success());
    }
    runtime.wait(|status| status["state"] == "stopped");
}

fn assert_codex_follow_up(parent: &mut Client, other: &mut Client, initial: &Value) {
    let mut follow_up = json!({"name":"agent_run_relay","arguments":{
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

    let mismatch = parent.modern("tools/call", json!({"name":"agent_run_relay","arguments":{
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
        let id = parent.request(
            "agent_run_relay",
            json!({"kind":kind,"prompt":"Withdraw first"}),
        );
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
    let mut call = json!({"name":"agent_run_relay","arguments":{"kind":"codex","prompt":"Exit while waiting"}});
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
    let next = parent.modern("tools/call", json!({"name":"agent_run_relay","arguments":{"kind":"codex","prompt":"Ask for the fixture label"}}));
    assert_eq!(next["result"]["resultType"], "input_required", "{next}");
    assert!(parent.close().success());
}
