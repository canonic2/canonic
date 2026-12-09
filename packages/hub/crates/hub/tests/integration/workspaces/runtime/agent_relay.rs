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
fn agent_relay_reports_scoped_provider_usage_across_resume_and_disconnect() {
    let runtime = Runtime::new(json!({"version":2}));
    let path = fixture_path(&runtime);
    let mut caller = connect(&runtime, &path);
    let mut inspection = connect(&runtime, &path);

    let unmeasured = answer_fixture(&mut caller, json!({"kind":"codex","prompt":"First turn"}));
    assert!(unmeasured["report_id"].is_null());
    assert!(!runtime.manager.root.join("run-reports").exists());
    let no_baseline = answer_fixture(
        &mut caller,
        json!({
            "kind":"codex","prompt":"Ask again","measure":true,"resume":unmeasured["resume"]
        }),
    );
    let unknown = inspection.call("report_show", json!({"id":no_baseline["report_id"]}));
    assert_eq!(
        unknown["data"]["executions"][0]["facets"]["coverage"], "unknown",
        "{unknown}"
    );
    assert!(unknown["data"]["executions"][0]["tokens"]["input"].is_null());

    let (call, interim) = park_fixture(
        &mut caller,
        json!({
            "kind":"codex","prompt":"Fixture secret in prompt","measure":true,
            "model":"fixture-usage-burst",
            "evidence":{"category":"implementation","skill":"deliver-change"}
        }),
    );
    wait_for_fixture(&runtime, "relay-usage-sent");
    let first = finish_fixture(&mut caller, call, &interim);
    let second = answer_fixture(
        &mut caller,
        json!({
            "kind":"codex","prompt":"Ask again","measure":true,"resume":first["resume"]
        }),
    );
    for (result, input, output) in [(&first, 100, 4), (&second, 20, 5)] {
        let report = inspection.call("report_show", json!({"id":result["report_id"]}));
        let row = &report["data"]["executions"][0];
        assert_eq!(row["id"], result["execution"], "{report}");
        assert_eq!(row["tokens"]["input"], input, "{report}");
        assert_eq!(row["tokens"]["output"], output, "{report}");
        assert_eq!(row["facets"]["coverage"], "complete", "{report}");
        assert_eq!(row["facets"]["model"], "fixture-codex", "{report}");
        assert!(row["input_wait_ms"].is_u64());
        assert!(report["data"]["wall_elapsed_ms"].is_u64());
        let serialized = report.to_string();
        for text in [
            "Fixture secret in prompt",
            "private operator label",
            "fixture-thread",
        ] {
            assert!(!serialized.contains(text), "{report}");
        }
    }

    let pending = caller.modern("tools/call", json!({"name":"agent_run","arguments":{
        "kind":"claude","prompt":"Await approval","measure":true,"evidence":{"category":"pending"}
    }}));
    assert_eq!(
        pending["result"]["resultType"], "input_required",
        "{pending}"
    );
    let lookup = || json!({"category":"pending"});
    let entries = inspection.call("report_list", lookup());
    let report = entries["data"]["items"][0]["id"].clone();
    assert_eq!(entries["data"]["items"][0]["outcome"], "incomplete");
    assert!(caller.close().success());
    let interrupted = inspection.call("report_show", json!({"id":report}));
    assert_eq!(
        interrupted["data"]["outcome"], "interrupted",
        "{interrupted}"
    );
    assert_eq!(
        interrupted["data"]["executions"][0]["facets"]["coverage"],
        "unknown"
    );
    assert_eq!(
        inspection.call("report_show", json!({"id":fresh_id()}))["error"]["code"],
        "report_missing"
    );
    assert!(inspection.close().success());
}

#[test]
fn agent_relay_measurement_refuses_unverified_resume_deltas_and_rerouted_model_attribution() {
    let runtime = Runtime::new(json!({"version":2}));
    let path = fixture_path(&runtime);
    let mut caller = connect(&runtime, &path);

    for changed_history in ["fixture-history-advanced", "fixture-history-race"] {
        let prior = answer_fixture(
            &mut caller,
            json!({"kind":"codex","prompt":"First turn","measure":true}),
        );
        let resumed = answer_fixture(
            &mut caller,
            json!({
                "kind":"codex","prompt":"Ask again","measure":true,"resume":prior["resume"],
                "model":changed_history
            }),
        );
        let report = caller.call("report_show", json!({"id":resumed["report_id"]}));
        let row = &report["data"]["executions"][0];
        assert_eq!(row["facets"]["coverage"], "unknown", "{report}");
        assert!(row["tokens"]["input"].is_null(), "{report}");
    }

    let rerouted = answer_fixture(
        &mut caller,
        json!({"kind":"codex","prompt":"Reroute","measure":true,"model":"fixture-model-reroute"}),
    );
    let report = caller.call("report_show", json!({"id":rerouted["report_id"]}));
    let row = &report["data"]["executions"][0];
    assert!(row["facets"]["model"].is_null(), "{report}");
    assert_eq!(row["tokens"]["input"], 100, "{report}");
    assert!(caller.close().success());
}

fn nested_fixture_path(runtime: &Runtime) -> String {
    fs::write(
        runtime.manager.project.join("hub.yml"),
        r#"{"version":2,"reporting":{"measure_by_default":true}}"#,
    )
    .unwrap();
    let path = fixture_path(runtime);
    let tools = runtime.manager.temp().join("relay-bin");
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_hub"), tools.join("hub")).unwrap();
    fs::write(
        tools.join("project"),
        runtime.manager.project.to_str().unwrap(),
    )
    .unwrap();
    fs::write(
        tools.join("user-dir"),
        user_dir(&runtime.manager.root).to_str().unwrap(),
    )
    .unwrap();
    path
}

#[test]
fn agent_relay_reports_only_verified_children_and_keeps_reports_after_removal() {
    let runtime = Runtime::new(json!({"version":2}));
    let path = nested_fixture_path(&runtime);
    let mut caller = connect(&runtime, &path);
    let off = caller.call(
        "agent_run",
        json!({"kind":"claude","prompt":"Nest one","measure":false}),
    );
    assert_eq!(off["data"]["outcome"], "completed", "{off}");
    let child: Value = serde_json::from_str(off["data"]["text"].as_str().unwrap()).unwrap();
    assert_eq!(child["data"]["outcome"], "completed", "{child}");
    assert!(child["data"]["report_id"].is_null(), "{child}");
    assert!(!runtime.manager.root.join("run-reports").exists());

    let parent = caller.call(
        "agent_run",
        json!({"kind":"claude","prompt":"Nest one",
        "evidence":{"category":"implementation","role":"author"}}),
    );
    assert_eq!(parent["data"]["outcome"], "completed", "{parent}");
    let child: Value = serde_json::from_str(parent["data"]["text"].as_str().unwrap()).unwrap();
    assert_eq!(
        child["data"]["report_id"], parent["data"]["report_id"],
        "{child}"
    );
    let id = parent["data"]["report_id"].as_str().unwrap();
    let report = runtime.call(&["report", "show", id]);
    assert_eq!(
        report["executions"][0]["tokens"]["cache_read_input"], 11,
        "{report}"
    );
    assert_eq!(
        report["executions"][0]["facets"]["model"], "fixture-claude",
        "{report}"
    );
    assert_eq!(report["executions"][1]["tokens"]["input"], 12, "{report}");
    assert_eq!(
        report["executions"][1]["parent_execution_id"], parent["data"]["execution"],
        "{report}"
    );
    assert_eq!(
        caller.call("report_list", json!({"agent":"codex","role":"author"}))["data"]["items"],
        json!([])
    );
    let neighbor = runtime.manager.temp().join("neighbor");
    fs::create_dir(&neighbor).unwrap();
    fs::write(neighbor.join("hub.yml"), r#"{"version":2}"#).unwrap();
    runtime.call(&[
        "workspace",
        "attach",
        "neighbor",
        neighbor.to_str().unwrap(),
    ]);
    let independent = caller.call(
        "agent_run",
        json!({
            "kind":"codex","workspace":"neighbor","prompt":"Nested child"
        }),
    );
    assert_eq!(independent["data"]["outcome"], "completed", "{independent}");
    assert_ne!(independent["data"]["report_id"], id, "{independent}");
    let task = report["task_id"].as_str().unwrap();
    let task_result = caller.call("task_show", json!({"workspace":task,"section":"summary"}));
    assert_eq!(task_result["data"]["reports"]["total"], 1, "{task_result}");
    runtime.wait(|status| status["state"] == "stopped");
    runtime.call(&keep_all("acme"));
    let removed = runtime.call(&["task", "show", "--workspace", task, "--section", "summary"]);
    assert_eq!(removed["runtime_state"], "removed", "{removed}");
    assert_eq!(removed["reports"]["total"], 1, "{removed}");
    let mut other = Client::start_with_env(&runtime.manager.root, &neighbor, &[("PATH", &path)]);
    let reports = other.call("report_list", json!({"limit":1}));
    let next = &reports["data"]["next_cursor"];
    assert!(next.is_string(), "{reports}");
    let rest = other.call("report_list", json!({"cursor":next}));
    assert_eq!(rest["data"]["items"].as_array().unwrap().len(), 1, "{rest}");
    assert!(reports["data"]["items"][0]["id"] == id || rest["data"]["items"][0]["id"] == id);
    assert!(other.close().success());
    assert_eq!(
        runtime.call(&["report", "delete", id, "--yes"])["outcome"],
        "deleted"
    );
    assert_eq!(
        runtime.call(&["report", "list", "--task", task])["items"],
        json!([])
    );
    assert!(caller.close().success());
}

fn answer_fixture(caller: &mut Client, arguments: Value) -> Value {
    let (call, interim) = park_fixture(caller, arguments);
    finish_fixture(caller, call, &interim)
}

fn park_fixture(caller: &mut Client, arguments: Value) -> (Value, Value) {
    let mut call = json!({"name":"agent_run"});
    call["arguments"] = arguments;
    let interim = caller.modern("tools/call", call.clone());
    assert_eq!(
        interim["result"]["resultType"], "input_required",
        "{interim}"
    );
    (call, interim)
}

fn finish_fixture(caller: &mut Client, mut call: Value, interim: &Value) -> Value {
    let state = &interim["result"];
    let (key, _) = state["inputRequests"]
        .as_object()
        .unwrap()
        .iter()
        .next()
        .unwrap();
    call["requestState"] = state["requestState"].clone();
    call["inputResponses"][key] =
        json!({"action":"accept","content":{"label":"private operator label"}});
    let completed = caller.modern("tools/call", call);
    let data = &completed["result"]["structuredContent"]["data"];
    assert_eq!(data["outcome"], "completed", "{completed}");
    data.clone()
}

fn wait_for_fixture(runtime: &Runtime, name: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !runtime.manager.checkout.join(name).exists() {
        assert!(Instant::now() < deadline, "fixture did not publish {name}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn agent_relay_measurement_uses_native_withdrawal_time_while_the_caller_is_parked() {
    let runtime = Runtime::new(json!({"version":2}));
    let path = fixture_path(&runtime);
    let mut caller = connect(&runtime, &path);
    let started = Instant::now();
    let (call, interim) = park_fixture(
        &mut caller,
        json!({"kind":"codex","prompt":"Withdraw while parked","measure":true}),
    );
    fs::write(
        runtime
            .manager
            .checkout
            .join("relay-fixture-withdraw-ready"),
        b"",
    )
    .unwrap();
    wait_for_fixture(&runtime, "relay-withdrawn");
    let observed_withdrawal = started.elapsed();
    std::thread::sleep(Duration::from_millis(650));
    fs::write(
        runtime
            .manager
            .checkout
            .join("relay-fixture-withdraw-complete"),
        b"",
    )
    .unwrap();
    let result = finish_fixture(&mut caller, call, &interim);
    let saved = caller.call("report_show", json!({"id":result["report_id"]}));
    let duration = saved["data"]["executions"][0]["input_wait_ms"]
        .as_u64()
        .unwrap();
    assert!(
        u128::from(duration) < (observed_withdrawal + Duration::from_millis(250)).as_millis(),
        "{saved}"
    );
    assert!(caller.close().success());
}

#[test]
fn agent_relay_measurement_disconnect_releases_the_owner_with_a_contended_report_store() {
    let runtime = Runtime::new(json!({"version":2}));
    let path = fixture_path(&runtime);
    let mut caller = connect(&runtime, &path);
    park_fixture(
        &mut caller,
        json!({"kind":"codex","prompt":"Await approval","measure":true}),
    );
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(runtime.manager.root.join("run-reports/lock"))
        .unwrap();
    fs2::FileExt::lock_exclusive(&lock).unwrap();
    let closed = std::thread::spawn(move || caller.close().success());
    runtime.wait(|status| status["state"] == "stopped");
    assert!(closed.join().unwrap());
    drop(lock);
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
            // Without Shield as the permission authority, the relay keeps
            // Claude Code's own default mode and says why.
            assert_eq!(
                final_result["permission_mode"], "host_default",
                "{final_reply}"
            );
            assert_eq!(
                final_result["permission_mode_reason"], "shield_not_authority",
                "{final_reply}"
            );
        } else {
            assert!(
                final_result.get("permission_mode").is_none(),
                "{final_reply}"
            );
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
