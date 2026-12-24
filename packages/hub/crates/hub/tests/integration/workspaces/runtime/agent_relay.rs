use super::*;
use crate::workspaces::mcp::Client;

pub(super) fn fixture_path(runtime: &Runtime) -> String {
    let tools = runtime.manager.temp().join("relay-bin");
    fs::create_dir(&tools).unwrap();
    for kind in ["claude", "codex", "gemini", "agy", "copilot", "opencode"] {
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
    assert!(unmeasured["trace_id"].is_string(), "{unmeasured}");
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
    assert_eq!(unmeasured["trace_id"], no_baseline["trace_id"]);
    let trace = inspection.call(
        "trace_show",
        json!({"id":no_baseline["span_id"],"span":true}),
    );
    assert_eq!(trace["data"]["tokens"]["input"], 20, "{trace}");
    assert_eq!(trace["data"]["observed_model"], "fixture-codex", "{trace}");

    let (call, interim) = park_fixture(
        &mut caller,
        json!({
            "kind":"codex","prompt":"Fixture secret in prompt","measure":true,
            "model":"fixture-usage-burst",
            "evidence":{"category":"implementation","skill":"deliver-change"}
        }),
    );
    wait_for_fixture(&runtime, "relay-usage-sent");
    let first = finish_fixture(&mut caller, &call, &interim);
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

    let (pending, _) = park_fixture(
        &mut caller,
        json!({
            "kind":"claude","prompt":"Await approval","measure":true,"evidence":{"category":"pending"}
        }),
    );
    let lookup = || json!({"category":"pending"});
    let entries = inspection.call("report_list", lookup());
    let report = entries["data"]["items"][0]["id"].clone();
    assert_eq!(entries["data"]["items"][0]["outcome"], "incomplete");
    assert!(caller.close().success());
    let recovered = inspection.wait_agent_task(&pending, |snapshot| snapshot["status"] == "failed");
    assert!(recovered.get("inputRequests").is_none(), "{recovered}");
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
    add_hub_to_fixtures(runtime);
    path
}

/// Lets the fixture agents run this Hub in the test's project.
fn add_hub_to_fixtures(runtime: &Runtime) -> std::path::PathBuf {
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
    tools
}

fn relay_diagnostic(runtime: &Runtime, result: &Value) -> Value {
    let error = fs::read_to_string(runtime.manager.temp().join("relay-bin/fixture-error.log")).ok();
    json!({"result":result,"fixture_error":error})
}

#[test]
fn agent_relay_reports_only_verified_children_and_keeps_reports_after_removal() {
    let runtime = Runtime::new(json!({"version":2}));
    let path = nested_fixture_path(&runtime);
    let mut caller = connect(&runtime, &path);
    let task_id = caller.agent_task(json!({"kind":"claude","prompt":"Nest one","measure":false}));
    let off = caller.agent_result(&task_id);
    assert_eq!(
        off["data"]["outcome"],
        "completed",
        "{}",
        relay_diagnostic(&runtime, &off)
    );
    let child: Value = serde_json::from_str(off["data"]["text"].as_str().unwrap()).unwrap();
    assert_eq!(child["data"]["outcome"], "completed", "{child}");
    assert!(child["data"]["report_id"].is_null(), "{child}");
    assert!(!runtime.manager.root.join("run-reports").exists());

    let neighbor = runtime.manager.temp().join("neighbor");
    fs::create_dir(&neighbor).unwrap();
    fs::write(neighbor.join("hub.yml"), r#"{"version":2}"#).unwrap();
    runtime.call(&[
        "workspace",
        "attach",
        "neighbor",
        neighbor.to_str().unwrap(),
    ]);
    let bin = runtime.manager.temp().join("relay-bin");
    fs::write(bin.join("trace-child"), "neighbor").unwrap();
    fs::write(bin.join("trace-grandchild"), "acme").unwrap();
    let task_id = caller.agent_task(json!({"kind":"claude","prompt":"Nest one",
        "evidence":{"category":"implementation","role":"author"},
        "tags":{"workflow":"review"}}));
    let parent = caller.agent_result(&task_id);
    assert_eq!(
        parent["data"]["outcome"],
        "completed",
        "{}",
        relay_diagnostic(&runtime, &parent)
    );
    let child: Value = serde_json::from_str(parent["data"]["text"].as_str().unwrap()).unwrap();
    assert_eq!(
        child["data"]["report_id"],
        parent["data"]["report_id"],
        "{}",
        relay_diagnostic(&runtime, &child)
    );
    assert_eq!(child["data"]["trace_id"], parent["data"]["trace_id"]);
    assert_ne!(child["data"]["span_id"], parent["data"]["span_id"]);
    assert_ne!(
        child["data"]["workspace_id"],
        parent["data"]["workspace_id"]
    );
    let grandchild: Value = serde_json::from_str(child["data"]["text"].as_str().unwrap()).unwrap();
    assert_eq!(grandchild["data"]["trace_id"], parent["data"]["trace_id"]);
    assert_eq!(
        grandchild["data"]["workspace_id"],
        parent["data"]["workspace_id"]
    );
    let id = parent["data"]["report_id"].as_str().unwrap();
    let report = runtime.call(&["report", "show", id]);
    assert_verified_relay_report(&mut caller, &report, &parent);
    fs::remove_file(bin.join("trace-grandchild")).unwrap();
    let task_id = caller.agent_task(json!({
        "kind":"codex","workspace":"neighbor","prompt":"Nested child",
        "tags":{"workflow":"review"}
    }));
    let independent = caller.agent_result(&task_id);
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
    assert_retained_relay_traces(
        &runtime,
        &neighbor,
        &path,
        &parent,
        &child,
        &independent,
        task,
    );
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

fn assert_verified_relay_report(caller: &mut Client, report: &Value, parent: &Value) {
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
}

fn assert_retained_relay_traces(
    runtime: &Runtime,
    neighbor: &Path,
    path: &str,
    parent: &Value,
    child: &Value,
    independent: &Value,
    task: &str,
) {
    let id = parent["data"]["report_id"].as_str().unwrap();
    let mut other = Client::start_with_env(&runtime.manager.root, neighbor, &[("PATH", path)]);
    let traces = other.call("trace_list", json!({"tags":{"workflow":"review"}}));
    let items = traces["data"]["items"].as_array().unwrap();
    assert!(
        items.iter().any(|span| span["workspace_id"] == task),
        "{traces}"
    );
    assert!(
        items
            .iter()
            .any(|span| span["workspace_id"] == independent["data"]["workspace_id"]),
        "{traces}"
    );
    assert!(
        items
            .iter()
            .any(|span| span["parent_span_id"] == child["data"]["span_id"]),
        "{traces}"
    );
    assert!(
        items
            .iter()
            .any(|span| span["parent_span_id"] == parent["data"]["span_id"]),
        "{traces}"
    );
    assert_eq!(
        other.call(
            "trace_show",
            json!({"id":child["data"]["span_id"],"span":true})
        )["data"]["trace_id"],
        parent["data"]["trace_id"]
    );
    let reports = other.call("report_list", json!({"limit":1}));
    let next = &reports["data"]["next_cursor"];
    assert!(next.is_string(), "{reports}");
    let rest = other.call("report_list", json!({"cursor":next}));
    assert_eq!(rest["data"]["items"].as_array().unwrap().len(), 1, "{rest}");
    assert!(reports["data"]["items"][0]["id"] == id || rest["data"]["items"][0]["id"] == id);
    assert!(other.close().success());
}

fn answer_fixture(caller: &mut Client, arguments: Value) -> Value {
    let (call, interim) = park_fixture(caller, arguments);
    finish_fixture(caller, &call, &interim)
}

fn park_fixture(caller: &mut Client, arguments: Value) -> (String, Value) {
    let id = caller.agent_task(arguments);
    let interim = caller.wait_agent_task(&id, |snapshot| snapshot["status"] == "input_required");
    (id, interim)
}

fn input_key(snapshot: &Value) -> &str {
    snapshot["inputRequests"]
        .as_object()
        .unwrap()
        .keys()
        .next()
        .unwrap()
}

fn answer(id: &str, key: &str, label: &str) -> Value {
    json!({"taskId":id,"inputResponses":{key:{"action":"accept","content":{"label":label}}}})
}

#[test]
fn agent_relay_task_admission_recovers_the_same_handle() {
    let runtime = Runtime::new(json!({"version":2}));
    let path = fixture_path(&runtime);
    let mut parent = connect(&runtime, &path);
    let request_id = fresh_id();
    let expected = format!("agent-{request_id}");
    let arguments = json!({"kind":"codex","prompt":"Work until released","request_id":request_id});
    let unknown = parent.tasks("tasks/get", json!({"taskId":expected}));
    assert_eq!(unknown["error"]["code"], -32602, "{unknown}");
    assert!(!runtime.manager.checkout.join("relay-turn-started").exists());

    let id = parent.agent_task(arguments.clone());
    assert_eq!(id, expected);
    wait_for_fixture(&runtime, "relay-turn-started");
    let mut reconnect = connect(&runtime, &path);
    reconnect.wait_agent_task(&id, |snapshot| {
        snapshot["statusMessage"] == "Agent turn is running"
    });
    assert_eq!(reconnect.agent_task(arguments.clone()), id);
    let mut mismatched = arguments;
    mismatched["prompt"] = json!("Different turn");
    let mismatch = reconnect.tasks(
        "tools/call",
        json!({"name":"agent_run","arguments":mismatched}),
    );
    assert_eq!(mismatch["error"]["code"], -32602, "{mismatch}");
    fs::write(
        runtime.manager.checkout.join("relay-fixture-codex"),
        "release\n",
    )
    .unwrap();
    let done = parent.agent_result(&id);
    assert_eq!(done["data"]["outcome"], "completed", "{done}");
    assert!(parent.close().success());
    assert_eq!(reconnect.agent_result(&id), done);
    assert!(reconnect.close().success());
}

#[test]
fn agent_relay_ordinary_modern_runs_both_adapters_with_bound_single_use_input() {
    let runtime = Runtime::new(json!({"version":2}));
    let path = fixture_path(&runtime);
    for kind in ["codex", "claude"] {
        let mut parent = connect(&runtime, &path);
        let mut other = connect(&runtime, &path);
        let arguments = json!({"kind":kind,"prompt":"Ask for the fixture label"});
        let asked = parent.modern(
            "tools/call",
            json!({"name":"agent_run","arguments":arguments}),
        );
        assert_eq!(asked["result"]["resultType"], "input_required", "{asked}");
        let key = asked["result"]["inputRequests"]
            .as_object()
            .unwrap()
            .keys()
            .next()
            .unwrap();
        let retry = json!({"name":"agent_run","arguments":arguments,
            "requestState":asked["result"]["requestState"],
            "inputResponses":{key:{"action":"accept","content":{"label":"ordinary answer"}}}});
        assert_eq!(
            other.modern("tools/call", retry.clone())["error"]["code"],
            -32602
        );
        let mut wrong = retry.clone();
        wrong["arguments"]["prompt"] = json!("Different turn");
        assert_eq!(parent.modern("tools/call", wrong)["error"]["code"], -32602);
        let done = parent.modern("tools/call", retry.clone());
        assert_eq!(
            done["result"]["structuredContent"]["data"]["text"], "ordinary answer",
            "{done}"
        );
        assert_eq!(parent.modern("tools/call", retry)["error"]["code"], -32602);
        if kind == "codex" {
            let resume = done["result"]["structuredContent"]["data"]["resume"].clone();
            let resumed = parent.modern(
                "tools/call",
                json!({"name":"agent_run","arguments":{
                "kind":"codex","prompt":"Ask again","resume":resume}}),
            );
            assert_eq!(
                resumed["result"]["resultType"], "input_required",
                "{resumed}"
            );
        }
        assert!(other.close().success());
        assert!(parent.close().success());
    }
}

#[test]
fn agent_relay_legacy_has_no_question_limit() {
    let runtime = Runtime::new(json!({"version":2}));
    let path = fixture_path(&runtime);
    let mut parent = Client::start_with_env_and_capabilities(
        &runtime.manager.root,
        &runtime.manager.checkout,
        &[("PATH", &path)],
        json!({"elicitation":{"form":{}}}),
    );
    let id = parent.request(
        "agent_run",
        json!({"kind":"codex","prompt":"Ask 130 questions"}),
    );
    for index in 1..=130 {
        let question = parent.recv();
        assert_eq!(question["method"], "elicitation/create", "{question}");
        parent.send(&json!({"jsonrpc":"2.0","id":question["id"],"result":{
            "action":"accept","content":{"label":index.to_string()}}}));
    }
    let done = parent.result(id);
    assert_eq!(done["data"]["text"], "130", "{done}");
    assert!(parent.close().success());
}

#[test]
fn agent_relay_and_its_execution_agree_on_how_the_run_ended() {
    let runtime = Runtime::new(json!({"version":2}));
    let path = fixture_path(&runtime);
    let mut parent = connect(&runtime, &path);
    let settled = |execution: &Value| {
        let record = |status: &Value| {
            status["executions"]
                .as_array()?
                .iter()
                .find(|record| record["id"] == *execution)
                .cloned()
        };
        // The workspace can stop while its last execution is still stopping.
        let state = runtime.wait(|status| {
            status["state"] == "stopped"
                && record(status).is_some_and(|record| {
                    matches!(
                        record["phase"].as_str(),
                        Some("succeeded" | "failed" | "cancelled" | "recovery_required")
                    )
                })
        });
        record(&state).unwrap()
    };

    // The agent keeps running after its turn, so Hub ends it.
    let id = parent.agent_task(json!({"kind":"codex","prompt":"Stay open after finishing"}));
    let finished = parent.agent_result(&id)["data"].clone();
    assert_eq!(finished["outcome"], "completed", "{finished}");
    assert!(finished["resume"].is_string(), "{finished}");
    let record = settled(&finished["execution"]);
    assert_eq!(record["phase"], "succeeded", "{record}");
    assert_eq!(record["reason"], "completed", "{record}");
    assert!(record["failure"].is_null(), "{record}");

    // A stopped agent can still report that its turn finished, or say nothing.
    let mut earlier = vec![finished["execution"].clone()];
    for prompt in ["Finish when stopped", "Exit when stopped"] {
        let id = parent.agent_task(json!({"kind":"codex","prompt":prompt,"measure":true}));
        wait_for_fixture(&runtime, "relay-turn-started");
        fs::remove_file(runtime.manager.checkout.join("relay-turn-started")).unwrap();
        let status = runtime.status();
        let execution = &status["executions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|record| !earlier.contains(&record["id"]))
            .unwrap()["id"];
        let stop = parent.call("process_stop", json!({"execution":execution}));
        assert_eq!(stop["ok"], true, "{stop}");
        let stopped = parent.agent_result(&id)["data"].clone();
        assert_eq!(&stopped["execution"], execution, "{prompt}: {stopped}");
        assert_eq!(stopped["outcome"], "cancelled", "{prompt}: {stopped}");
        assert_eq!(stopped["reason"], "user_stop", "{prompt}: {stopped}");
        assert!(stopped["reason_detail"].is_string(), "{prompt}: {stopped}");
        assert!(
            stopped.get("resume").is_none_or(Value::is_null),
            "{prompt}: {stopped}"
        );
        let report = parent.call("report_show", json!({"id":stopped["report_id"]}));
        assert_eq!(report["data"]["outcome"], "cancelled", "{prompt}: {report}");
        let record = settled(&stopped["execution"]);
        assert_eq!(record["phase"], "cancelled", "{prompt}: {record}");
        assert_eq!(record["reason"], "user_stop", "{prompt}: {record}");
        earlier.push(stopped["execution"].clone());
    }
    assert!(parent.close().success());
}

#[test]
fn agent_relay_keeps_handoff_files_after_the_turn() {
    let runtime = Runtime::new(json!({"version":2}));
    let path = fixture_path(&runtime);
    let mut parent = Client::start_with_env(
        &runtime.manager.root,
        &runtime.manager.checkout,
        // A caller's own value never reaches the agent.
        &[("PATH", &path), ("HUB_ARTIFACTS_DIR", "/acme/other")],
    );
    let done = parent.call(
        "agent_run",
        json!({"kind":"codex","prompt":"Leave a report"}),
    );
    let review = std::path::PathBuf::from(done["data"]["text"].as_str().unwrap());
    let artifacts = runtime.manager.checkout.join(".hub/local/artifacts");
    assert_eq!(
        review.canonicalize().unwrap(),
        artifacts.canonicalize().unwrap().join("review.md"),
        "{done}"
    );
    assert!(parent.close().success());
    runtime.wait(|status| status["state"] == "stopped");
    assert_eq!(fs::read_to_string(&review).unwrap(), "No findings");
}

#[test]
fn agent_relay_ordinary_legacy_relays_accept_and_decline_and_releases_on_disconnect() {
    let runtime = Runtime::new(json!({"version":2}));
    let path = fixture_path(&runtime);
    for kind in ["codex", "claude"] {
        for action in ["accept", "decline"] {
            let mut parent = Client::start_with_env_and_capabilities(
                &runtime.manager.root,
                &runtime.manager.checkout,
                &[("PATH", &path)],
                json!({"elicitation":{"form":{}}}),
            );
            let id = parent.request(
                "agent_run",
                json!({"kind":kind,"prompt":"Ask for the fixture label"}),
            );
            let question = parent.recv();
            assert_eq!(question["method"], "elicitation/create", "{question}");
            parent.send(&json!({"jsonrpc":"2.0","id":question["id"],"result":{
                "action":action,"content":{"label":"legacy answer"}}}));
            let done = parent.result(id);
            assert_eq!(
                done["data"]["text"],
                if action == "accept" {
                    "legacy answer"
                } else {
                    "decline"
                },
                "{done}"
            );
            parent.request("agent_run", json!({"kind":kind,"prompt":"Await approval"}));
            assert_eq!(parent.recv()["method"], "elicitation/create");
            assert!(parent.close().success());
            runtime.wait(|status| status["state"] == "stopped");
        }
    }
}

#[test]
fn agent_relay_ordinary_legacy_withdraws_questions_without_a_user_answer() {
    let runtime = Runtime::new(json!({"version":2}));
    let path = fixture_path(&runtime);
    let mut parent = Client::start_with_env_and_capabilities(
        &runtime.manager.root,
        &runtime.manager.checkout,
        &[("PATH", &path)],
        json!({"elicitation":{"form":{}}}),
    );
    let id = parent.request(
        "agent_run",
        json!({"kind":"codex","prompt":"Withdraw first"}),
    );
    let first = parent.recv();
    assert_eq!(first["method"], "elicitation/create", "{first}");
    fs::write(
        runtime.manager.checkout.join("relay-fixture-codex"),
        "release\n",
    )
    .unwrap();
    let second = loop {
        let frame = parent.recv();
        if frame["method"] == "elicitation/create" {
            break frame;
        }
        assert!(frame["method"].is_string(), "{frame}");
    };
    assert_ne!(first["id"], second["id"]);
    parent.send(&json!({"jsonrpc":"2.0","id":first["id"],"result":{"action":"accept","content":{"label":"stale"}}}));
    parent.send(&json!({"jsonrpc":"2.0","id":second["id"],"result":{"action":"accept","content":{"label":"current"}}}));
    let done = parent.result(id);
    assert_eq!(done["data"]["text"], "current", "{done}");
    assert!(parent.close().success());
}

#[test]
fn agent_relay_keeps_async_questions_separate_from_the_finished_answer() {
    let runtime = Runtime::new(json!({"version":2}));
    let path = fixture_path(&runtime);
    let mut parent = connect(&runtime, &path);
    let done = parent.call(
        "agent_run",
        json!({"kind":"codex","prompt":"Ask without waiting"}),
    );
    assert_eq!(done["data"]["outcome"], "completed", "{done}");
    assert_eq!(done["data"]["text"], "Review complete");
    assert_eq!(
        done["data"]["mcp_startup_failures"],
        json!([{"server":"calendar","environment":"dev","needs_sign_in":true}])
    );
    assert!(!done.to_string().contains("private-diagnostic"));
    assert_eq!(
        done["data"]["async_questions"],
        json!([{"questions":[{"title":"Which branch?","options":["work","test"]}]}])
    );
    assert!(parent.close().success());
}

#[test]
fn agent_relay_ordinary_declines_an_unsupported_request_and_finishes_the_turn() {
    let runtime = Runtime::new(json!({"version":2}));
    let path = fixture_path(&runtime);
    let mut parent = Client::start_with_env_and_capabilities(
        &runtime.manager.root,
        &runtime.manager.checkout,
        &[("PATH", &path)],
        json!({"elicitation":{"form":{}}}),
    );
    let id = parent.request(
        "agent_run",
        json!({"kind":"codex","prompt":"Request a file change first"}),
    );
    let question = parent.recv();
    assert_eq!(question["method"], "elicitation/create", "{question}");
    parent.send(&json!({"jsonrpc":"2.0","id":question["id"],"result":{
        "action":"accept","content":{"label":"carried on"}}}));
    let done = parent.result(id);
    assert_eq!(done["data"]["outcome"], "completed", "{done}");
    assert_eq!(done["data"]["text"], "carried on", "{done}");
    assert_eq!(done["data"]["declined_requests_total"], 1, "{done}");
    assert_eq!(
        done["data"]["declined_requests"][0]["request"], "item/fileChange/requestApproval",
        "{done}"
    );
    assert!(parent.close().success());
}

fn wait_for_execution_reason(runtime: &Runtime, reason: &str) {
    runtime.wait(|status| {
        status["executions"]
            .as_array()
            .is_some_and(|records| records.iter().any(|record| record["reason"] == reason))
    });
}

#[test]
fn agent_relay_records_that_hub_ended_a_turn_it_could_not_continue() {
    let runtime = Runtime::new(json!({"version":2}));
    let path = fixture_path(&runtime);
    let mut parent = connect(&runtime, &path);
    let id = parent.agent_task(json!({"kind":"codex","prompt":"Repeat a request ID"}));
    let failed = parent.agent_result(&id);
    assert_eq!(failed["error"]["code"], "agent_protocol", "{failed}");
    wait_for_execution_reason(&runtime, "relay_failed");
    assert!(parent.close().success());
}

#[test]
fn agent_relay_records_that_hub_ended_a_turn_whose_task_it_could_not_save() {
    let runtime = Runtime::new(json!({"version":2}));
    let path = fixture_path(&runtime);
    let mut parent = connect(&runtime, &path);
    let (id, _) = park_fixture(
        &mut parent,
        json!({"kind":"codex","prompt":"Withdraw first"}),
    );
    let ledger = project_of(&runtime.manager.root).join(".hub/local/mcp-agent-tasks-v1.json");
    let saved = fs::read(&ledger).unwrap();
    fs::write(&ledger, "not a ledger").unwrap();
    fs::write(
        runtime.manager.checkout.join("relay-fixture-codex"),
        "release\n",
    )
    .unwrap();
    // The caller is still connected, so its session is not the reason.
    wait_for_execution_reason(&runtime, "relay_failed");
    // The worker settles the Task if the ledger is back in time. Otherwise the
    // next read finds that nothing did.
    fs::write(&ledger, saved).unwrap();
    let failed = parent.wait_agent_task(&id, |task| task["status"] == "failed");
    let data = &failed["error"]["data"];
    assert!(
        ["task_unsaved", "owner_lost"].contains(&data["reason"].as_str().unwrap()),
        "{failed}"
    );
    assert_eq!(data["next"]["tool"], "process_list", "{failed}");
    assert!(parent.close().success());
}

#[test]
fn agent_relay_ordinary_turn_outlasts_a_task_lock_another_process_holds() {
    let runtime = Runtime::new(json!({"version":2}));
    let path = fixture_path(&runtime);
    let mut parent = connect(&runtime, &path);
    let call = parent.request(
        "agent_run",
        json!({"kind":"codex","prompt":"Work until released"}),
    );
    wait_for_fixture(&runtime, "relay-turn-started");
    let lock = fs::File::options()
        .write(true)
        .open(project_of(&runtime.manager.root).join(".hub/local/mcp-agent-tasks.lock"))
        .unwrap();
    lock.lock().unwrap();
    // Longer than one call waits, so the running turn meets a busy ledger.
    std::thread::sleep(Duration::from_millis(2500));
    drop(lock);
    fs::write(
        runtime.manager.checkout.join("relay-fixture-codex"),
        "release\n",
    )
    .unwrap();
    let done = parent.result(call);
    assert_eq!(done["data"]["outcome"], "completed", "{done}");
    assert!(parent.close().success());
}

#[test]
fn agent_relay_names_the_running_turns_when_every_slot_is_taken() {
    let runtime = Runtime::new(json!({"version":2}));
    let path = fixture_path(&runtime);
    let mut first = connect(&runtime, &path);
    let mut second = connect(&runtime, &path);
    for _ in 0..2 {
        for caller in [&mut first, &mut second] {
            park_fixture(caller, json!({"kind":"codex","prompt":"Hold a slot"}));
        }
    }
    let refused = second.tasks(
        "tools/call",
        json!({"name":"agent_run","arguments":{"kind":"codex","prompt":"One too many"}}),
    );
    let data = &refused["error"]["data"];
    assert_eq!(data["code"], "agent_turns_full", "{refused}");
    assert_eq!(data["count"], 4, "{refused}");
    // Turns another session started are listed too, and each can be stopped.
    let holders = data["holders"].as_array().unwrap();
    assert_eq!(holders.len(), 4, "{refused}");
    let message = refused["error"]["message"].as_str().unwrap();
    for holder in holders {
        assert!(
            message.contains(holder["execution"].as_str().unwrap()),
            "{refused}"
        );
        assert!(holder["workspace"].is_string(), "{refused}");
    }
    let stop = second.call("process_stop", json!({"execution":holders[0]["execution"]}));
    assert_eq!(stop["ok"], true, "{stop}");
    assert!(first.close().success());
    assert!(second.close().success());
}

#[test]
fn agent_relay_ordinary_needs_input_capability_only_when_the_child_asks() {
    let runtime = Runtime::new(json!({"version":2}));
    let path = fixture_path(&runtime);
    let mut parent = connect(&runtime, &path);
    let done = parent.call("agent_run", json!({"kind":"codex","prompt":"Nested child"}));
    assert_eq!(done["data"]["outcome"], "completed", "{done}");
    let failed = parent.call(
        "agent_run",
        json!({"kind":"codex","prompt":"Ask for the fixture label"}),
    );
    assert_eq!(
        failed["error"]["code"], "agent_relay_unavailable",
        "{failed}"
    );
    // The caller learns which launch lets a person answer instead.
    let message = failed["error"]["context"]["message"].as_str().unwrap();
    for step in ["agent_start", "agent_wait", "attach_command"] {
        assert!(message.contains(step), "{failed}");
    }
    assert!(parent.close().success());
}

#[test]
fn manager_stops_right_after_a_finished_agent_turn() {
    let runtime = Runtime::new(json!({"version":2}));
    let path = fixture_path(&runtime);
    let mut parent = connect(&runtime, &path);
    let done = parent.call("agent_run", json!({"kind":"codex","prompt":"Nested child"}));
    assert_eq!(done["data"]["outcome"], "completed", "{done}");
    assert_eq!(runtime.call(&["manager", "stop"])["shutdown"], true);
    assert!(parent.close().success());
}

#[test]
fn agent_relay_task_routes_an_explicit_project_from_an_unbound_server() {
    let runtime = Runtime::new(json!({"version":2}));
    let path = fixture_path(&runtime);
    let unbound = tempfile::tempdir().unwrap();
    let mut caller =
        Client::start_with_env(&runtime.manager.root, unbound.path(), &[("PATH", &path)]);
    let id = caller.agent_task(
        json!({"project":runtime.manager.project, "workspace":"acme",
        "kind":"codex","prompt":"Nested child"}),
    );
    let result = caller.agent_result(&id);
    assert_eq!(result["data"]["outcome"], "completed", "{result}");
    assert!(caller.close().success());
    let mut reconnect = connect(&runtime, &path);
    assert_eq!(reconnect.agent_result(&id), result);
    assert!(reconnect.close().success());
}

#[test]
fn agent_relay_task_cancel_stops_only_the_owned_turn_and_decline_reaches_the_other_turn() {
    let runtime = Runtime::new(json!({"version":2}));
    let path = fixture_path(&runtime);
    let mut parent = connect(&runtime, &path);
    let (cancelled, first) = park_fixture(
        &mut parent,
        json!({"kind":"codex","prompt":"Cancel this turn"}),
    );
    let (declined, second) = park_fixture(
        &mut parent,
        json!({"kind":"codex","prompt":"Review a native command"}),
    );
    let reply = parent.tasks("tasks/cancel", json!({"taskId":cancelled}));
    assert_eq!(reply["result"]["resultType"], "complete", "{reply}");
    let terminal = parent.wait_agent_task(&cancelled, |task| task["status"] == "cancelled");
    assert!(terminal.get("inputRequests").is_none(), "{terminal}");
    wait_for_execution_reason(&runtime, "interrupt");
    let stale = parent.tasks(
        "tasks/update",
        answer(&cancelled, input_key(&first), "late approval"),
    );
    assert_eq!(stale["result"]["resultType"], "complete", "{stale}");
    let key = input_key(&second);
    assert_ne!(key, input_key(&first));
    let crossed = parent.tasks(
        "tasks/update",
        answer(&declined, input_key(&first), "wrong turn"),
    );
    assert_eq!(crossed["result"]["resultType"], "complete", "{crossed}");
    let reply = parent.tasks(
        "tasks/update",
        json!({"taskId":declined,"inputResponses":{key:{"action":"decline"}}}),
    );
    assert_eq!(reply["result"]["resultType"], "complete", "{reply}");
    let done = parent.agent_result(&declined);
    assert_eq!(done["data"]["text"], "decline", "{done}");
    let (accepted, input) = park_fixture(
        &mut parent,
        json!({"kind":"codex","prompt":"Review a native command"}),
    );
    let key = input_key(&input);
    assert!(
        input["inputRequests"][key]["params"]["message"]
            .as_str()
            .unwrap()
            .contains("printf Acme")
    );
    let reply = parent.tasks(
        "tasks/update",
        json!({"taskId":accepted,"inputResponses":{key:{"action":"accept"}}}),
    );
    assert_eq!(reply["result"]["resultType"], "complete", "{reply}");
    let done = parent.agent_result(&accepted);
    assert_eq!(done["data"]["text"], "accept", "{done}");
    assert!(parent.close().success());
}

fn finish_fixture(caller: &mut Client, id: &str, interim: &Value) -> Value {
    let update = caller.tasks(
        "tasks/update",
        answer(id, input_key(interim), "private operator label"),
    );
    assert_eq!(update["result"]["resultType"], "complete", "{update}");
    let completed = caller.agent_result(id);
    let data = &completed["data"];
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
    let result = finish_fixture(&mut caller, &call, &interim);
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
    park_fixture(
        &mut parent,
        json!({
                "kind":kind,"model":"fixture-process-group","prompt":"Ask for the fixture label"
        }),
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
fn agent_relay_explains_only_pre_protocol_claude_refusals() {
    let runtime = Runtime::new(json!({"version":2}));
    let path = fixture_path(&runtime);
    let mut parent = connect(&runtime, &path);
    for model in ["fixture-limit", "fixture-late-limit", "fixture-root"] {
        let id = parent.agent_task(json!({
            "kind":"claude","model":model,"prompt":"Check the fixture"
        }));
        let reply = parent.agent_result(&id);
        let error = &reply["error"];
        assert_eq!(error["code"], "agent_execution_failed", "{reply}");
        let context = &error["context"];
        assert_eq!(context["reason"], "target_failed", "{reply}");
        assert_eq!(context["message"], "command: job_failed", "{reply}");
        assert_eq!(context["exit_code"], 37, "{reply}");
        assert!(context["execution"].is_string(), "{reply}");
        assert!(!reply.to_string().contains("fixture private startup stderr"));
        if model == "fixture-limit" {
            assert_eq!(context["usage_reset_ms"], 4_070_908_800_125_i64, "{reply}");
            assert!(context["detail"].as_str().unwrap().contains("usage limit"));
        } else {
            assert!(context.get("usage_reset_ms").is_none(), "{reply}");
            assert!(!reply.to_string().contains("usage limit"));
            if model == "fixture-root" {
                assert!(context["detail"].as_str().unwrap().contains("root or sudo"));
            }
        }
    }
    assert!(parent.close().success());
}

#[test]
fn agent_relay_reports_its_managed_startup_failure_without_private_output() {
    let runtime = Runtime::new(json!({"version":2}));
    let path = fixture_path(&runtime);
    let mut parent = connect(&runtime, &path);
    let id = parent.agent_task(json!({
            "kind":"codex","model":"fixture-startup-failure","prompt":"Do not deliver this prompt"
    }));
    let reply = parent.agent_result(&id);
    let error = &reply["error"];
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
    let task_id = parent.agent_task(json!({"kind":"codex","prompt":"Never deliver this prompt"}));
    let result = parent.agent_result(&task_id);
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
fn agent_launch_failures_name_what_is_missing() {
    let runtime = Runtime::new(json!({"version":2}));
    let path = fixture_path(&runtime);
    let codex = runtime.manager.temp().join("relay-bin/codex");
    fs::write(&codex, "#!/no-such-acme-interpreter\n").unwrap();
    let mut parent = connect(&runtime, &path);
    let id = parent.agent_task(json!({"kind":"codex","prompt":"Never deliver this prompt"}));
    let unspawned = parent.agent_result(&id);
    assert_eq!(
        unspawned["error"]["code"], "agent_execution_failed",
        "{unspawned}"
    );
    let detail = unspawned["error"]["context"]["detail"].as_str();
    assert!(
        detail.is_some_and(|detail| detail.contains("relay-bin/codex")),
        "{unspawned}"
    );

    let checkout = &runtime.manager.checkout;
    fs::rename(checkout, runtime.manager.temp().join("moved-checkout")).unwrap();
    let missing = parent.call(
        "agent_start",
        json!({"project":runtime.manager.project,"workspace":"acme","kind":"codex"}),
    );
    fs::rename(runtime.manager.temp().join("moved-checkout"), checkout).unwrap();
    assert_eq!(missing["ok"], false, "{missing}");
    let message = missing["error"]["context"]["message"].as_str();
    assert!(
        message.is_some_and(|message| message.contains(checkout.to_str().unwrap())),
        "{missing}"
    );
    assert!(parent.close().success());
}

#[cfg(debug_assertions)]
#[test]
fn agent_start_reports_a_guard_failure_before_its_terminal_opens() {
    let runtime = Runtime::new(json!({"version":2}));
    let path = fixture_path(&runtime);
    let fault = user_dir(&runtime.manager.root).join("guard-startup-command");
    fs::write(&fault, "fail").unwrap();
    let mut parent = connect(&runtime, &path);
    let result = parent.call("agent_start", json!({"kind":"codex"}));
    let error = &result["error"];
    assert_eq!(error["code"], "agent_execution_failed", "{result}");
    let state = runtime.wait(|status| status["state"] == "stopped");
    let execution = &state["executions"][0];
    assert_eq!(error["context"]["execution"], execution["id"], "{state}");
    assert_eq!(error["context"]["message"], execution["failure"], "{state}");
    assert_eq!(error["context"]["next"]["tool"], "process_list", "{result}");
    assert!(!fault.exists());
    assert!(parent.close().success());
}

#[test]
fn agent_relay_keeps_claude_user_text_separate_from_launch_options() {
    let runtime = Runtime::new(json!({"version":2}));
    let path = fixture_path(&runtime);
    let mut caller = connect(&runtime, &path);
    let prompt = "  Review the change.\n--model is part of this message.  ";
    let result = caller.call(
        "agent_run",
        json!({"kind":"claude", "model":"fixture-echo", "prompt":prompt}),
    );
    assert_eq!(result["data"]["outcome"], "completed", "{result}");
    assert_eq!(result["data"]["text"], prompt, "{result}");
    assert!(caller.close().success());
}

#[test]
fn agent_relay_task_input_is_bound_to_the_starting_connection_and_consumed_once() {
    let runtime = Runtime::new(json!({"version":2}));
    let path = fixture_path(&runtime);
    for kind in ["claude", "codex"] {
        let mut parent = connect(&runtime, &path);
        let mut other = connect(&runtime, &path);
        let (id, interim) = park_fixture(
            &mut parent,
            json!({"kind":kind,"prompt":"Ask for the fixture label"}),
        );
        let key = input_key(&interim);
        let question = &interim["inputRequests"][key];
        assert!(
            question["params"]["message"]
                .as_str()
                .unwrap()
                .contains("fixture-server")
        );
        let call = answer(&id, key, "operator label");
        assert_eq!(
            other.tasks("tasks/update", call.clone())["error"]["code"],
            -32602
        );
        assert_eq!(
            other.tasks("tasks/cancel", json!({"taskId":id}))["error"]["code"],
            -32602
        );
        let mut wrong = call.clone();
        wrong["_meta"] = json!({
            canonic_mcp_kit::modern::VERSION_KEY:canonic_mcp_kit::modern::PROTOCOL_VERSION,
            canonic_mcp_kit::modern::CAPABILITIES_KEY:{"elicitation":{"form":{}},"extensions":{"io.modelcontextprotocol/tasks":{}}},
            canonic_mcp_kit::modern::CLIENT_KEY:{"name":"different client","version":"1.0"}
        });
        parent.send(
            &json!({"jsonrpc":"2.0","id":"different-client","method":"tasks/update","params":wrong}),
        );
        let reply = parent.recv();
        assert_eq!(reply["id"], "different-client", "{reply}");
        assert_eq!(reply["error"]["code"], -32602, "{reply}");
        let mut wrong = call.clone();
        wrong["inputResponses"][key]["content"]["label"] = json!(42);
        assert_eq!(parent.tasks("tasks/update", wrong)["error"]["code"], -32602);
        let accepted = parent.tasks("tasks/update", call.clone());
        assert_eq!(accepted["result"]["resultType"], "complete", "{accepted}");
        let duplicate = parent.tasks("tasks/update", answer(&id, key, "duplicate label"));
        assert_eq!(duplicate["result"]["resultType"], "complete", "{duplicate}");
        let final_reply = other.agent_result(&id);
        let final_result = &final_reply["data"];
        assert_eq!(final_result["outcome"], "completed", "{final_reply}");
        assert_eq!(final_result["text"], "operator label", "{final_reply}");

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

        let (abandoned, input) = park_fixture(
            &mut parent,
            json!({"kind":kind,"prompt":"Abandon this turn"}),
        );
        if kind == "codex" {
            drop(parent); // Lose the server owner without the orderly disconnect callback.
        } else {
            assert!(parent.close().success());
        }
        let recovered =
            other.wait_agent_task(&abandoned, |snapshot| snapshot["status"] == "failed");
        assert!(recovered.get("inputRequests").is_none(), "{recovered}");
        let late = other.tasks(
            "tasks/update",
            answer(&abandoned, input_key(&input), "late"),
        );
        assert_eq!(late["error"]["code"], -32602, "{late}");
        assert!(other.close().success());
    }
    runtime.wait(|status| status["state"] == "stopped");
}

fn assert_codex_follow_up(parent: &mut Client, other: &mut Client, initial: &Value) {
    let follow_up = json!({
        "kind":"codex","prompt":"Ask again","resume":initial["resume"].as_str().unwrap()
    });
    let rejected = |client: &mut Client| {
        let id = client.agent_task(follow_up.clone());
        let reply = client.agent_result(&id);
        assert_eq!(reply["error"]["code"], "agent_relay_resume", "{reply}");
    };
    rejected(other);
    // An invalid ordinary input retry must not consume the native resume token.
    let unsupported = parent.modern(
        "tools/call",
        json!({"name":"agent_run","arguments":follow_up,"requestState":"unknown-round"}),
    );
    assert_eq!(unsupported["error"]["code"], -32602, "{unsupported}");
    let (id, interim) = park_fixture(parent, follow_up.clone());
    rejected(parent);
    let second = finish_fixture(parent, &id, &interim);
    assert_eq!(second["text"], "private operator label", "{second}");
    assert_ne!(second["execution"], initial["execution"]);
    assert_ne!(second["resume"], initial["resume"]);

    let id = parent.agent_task(json!({
        "kind":"codex","prompt":"Never deliver this prompt","model":"fixture-mismatch","resume":second["resume"]
    }));
    let mismatch = parent.agent_result(&id);
    assert_eq!(mismatch["error"]["code"], "agent_protocol", "{mismatch}");
}

#[test]
fn agent_relay_withdraws_stale_input_and_publishes_the_next_live_question() {
    let runtime = Runtime::new(json!({"version":2}));
    let path = fixture_path(&runtime);
    for kind in ["codex", "claude"] {
        let mut parent = connect(&runtime, &path);
        let (id, first) = park_fixture(&mut parent, json!({"kind":kind,"prompt":"Withdraw first"}));
        let key = input_key(&first);
        fs::write(
            runtime
                .manager
                .checkout
                .join(format!("relay-fixture-{kind}")),
            "withdraw\n",
        )
        .unwrap();
        let second = parent.wait_agent_task(&id, |snapshot| {
            snapshot["status"] == "input_required" && input_key(snapshot) != key
        });
        let ignored = parent.tasks("tasks/update", answer(&id, key, "stale question"));
        assert_eq!(ignored["result"]["resultType"], "complete", "{ignored}");
        let result = finish_fixture(&mut parent, &id, &second);
        assert_eq!(result["text"], "private operator label", "{result}");
        assert!(parent.close().success());
    }
}

#[test]
fn agent_relay_retires_task_input_when_its_child_exits() {
    let runtime = Runtime::new(json!({"version":2}));
    let path = fixture_path(&runtime);
    let mut parent = connect(&runtime, &path);
    let (id, interim) = park_fixture(
        &mut parent,
        json!({"kind":"codex","prompt":"Exit while waiting"}),
    );
    fs::write(
        runtime.manager.checkout.join("relay-fixture-codex"),
        "exit\n",
    )
    .unwrap();
    runtime.wait(|status| status["state"] == "stopped");
    let finished = parent.agent_result(&id);
    assert_eq!(finished["ok"], false, "{finished}");
    let late = parent.tasks(
        "tasks/update",
        answer(&id, input_key(&interim), "late answer"),
    );
    assert_eq!(late["result"]["resultType"], "complete", "{late}");
    park_fixture(
        &mut parent,
        json!({"kind":"codex","prompt":"Ask for the fixture label"}),
    );
    assert!(parent.close().success());
}

#[test]
fn agent_relay_runs_acp_hosts_with_permissions_resume_and_reports() {
    let runtime = Runtime::new(json!({"version":2}));
    let path = fixture_path(&runtime);
    let mut parent = connect(&runtime, &path);
    let mut inspection = connect(&runtime, &path);

    let mut saved_resume: Option<String> = None;
    for (kind, binary, model, expected_coverage) in [
        ("gemini", "gemini", "gemini-2.5-pro", "complete"),
        ("agy", "agy", "gemini-4-neon-high", "complete"),
        ("copilot-cli", "copilot", "claude-sonnet-5.5", "complete"),
        (
            "opencode",
            "opencode",
            "github-copilot/claude-haiku-4.5",
            "partial",
        ),
    ] {
        let (task_id, interim) = park_fixture(
            &mut parent,
            json!({
                "kind": kind,
                "prompt": "Run check",
                "model": model,
                "measure": true,
                "evidence": {"category": "verification"},
            }),
        );
        let key = input_key(&interim);
        let updated = parent.tasks(
            "tasks/update",
            json!({"taskId": task_id, "inputResponses": {key: {"action": "accept"}}}),
        );
        assert_eq!(updated["result"]["resultType"], "complete", "{updated}");
        let result = parent.agent_result(&task_id);
        assert_eq!(result["ok"], true, "{kind}: {result}");
        let data = &result["data"];
        assert_eq!(
            data["text"],
            format!("ACP {binary}:allow_once_id"),
            "{kind}: {data}"
        );
        let resume_token = data["resume"]
            .as_str()
            .expect("ACP resume token")
            .to_owned();

        let report = inspection.call("report_show", json!({"id": data["report_id"]}));
        let row = &report["data"]["executions"][0];
        assert_eq!(row["facets"]["agent"], kind, "{report}");
        assert_eq!(row["facets"]["model"], model, "{report}");
        assert_eq!(row["facets"]["coverage"], expected_coverage, "{report}");
        assert_eq!(row["tokens"]["input"], 15, "{report}");
        assert_eq!(row["tokens"]["output"], 6, "{report}");
        let listed = inspection.call("report_list", json!({"agent": kind, "model": model}));
        assert_eq!(
            listed["data"]["items"][0]["id"], data["report_id"],
            "{kind}: {listed}"
        );

        // Cross-kind resume refusal: another kind cannot spend this token.
        if let Some(other_token) = &saved_resume {
            let wrong_kind = parent.agent_task(json!({
                "kind": kind,
                "prompt": "Wrong kind",
                "resume": other_token,
            }));
            let refused = parent.agent_result(&wrong_kind);
            assert_eq!(
                refused["error"]["code"], "agent_relay_resume",
                "{kind}: {refused}"
            );
        }

        // Same-kind follow-up resumes cleanly and ignores session/load history replay.
        let (follow_id, follow_interim) = park_fixture(
            &mut parent,
            json!({"kind": kind, "prompt": "Follow up", "resume": resume_token}),
        );
        let follow_key = input_key(&follow_interim);
        let _ = parent.tasks(
            "tasks/update",
            json!({"taskId": follow_id, "inputResponses": {follow_key: {"action": "accept"}}}),
        );
        let follow = parent.agent_result(&follow_id);
        assert_eq!(follow["ok"], true, "{kind}: {follow}");
        assert_eq!(
            follow["data"]["text"],
            format!("ACP {binary}:allow_once_id"),
            "session/load replay must not leak into follow-up text: {follow}"
        );
        saved_resume = Some(follow["data"]["resume"].as_str().unwrap().to_owned());
    }

    // Rejected model fails cleanly before running a turn.
    let bad_model = parent.agent_task(json!({
        "kind": "agy",
        "prompt": "Check",
        "model": "fixture-bad-model",
    }));
    let failed = parent.agent_result(&bad_model);
    assert_eq!(failed["error"]["code"], "agent_capability", "{failed}");

    assert!(parent.close().success());
    assert!(inspection.close().success());
}

/// Adds more to the task than one journal page or the connection's progress
/// buffer holds, waits until `execution`'s feed has it all and returns it.
fn record_backlog(runtime: &Runtime, execution: &str, mut cursor: Value) -> Vec<String> {
    let texts: Vec<_> = (0..18)
        .map(|n| format!("{n}{}", "🦀".repeat(990)))
        .collect();
    let mut client = Client::start_with_env(&runtime.manager.root, &runtime.manager.checkout, &[]);
    let shown = client.call("task_show", json!({}));
    let mut revision = shown["data"]["revision"].clone();
    for text in &texts {
        let added = client.call("task_note_add", json!({"if_revision":revision,"text":text}));
        assert_eq!(added["ok"], true, "{added}");
        revision = added["data"]["revision"].clone();
    }
    for _ in &texts {
        let next = client.call(
            "agent_wait",
            json!({"execution":execution,"events":["task.note_added"],"since":cursor}),
        );
        assert_eq!(
            next["data"]["milestone"]["type"], "task.note_added",
            "{next}"
        );
        cursor = next["data"]["cursor"].clone();
    }
    assert!(client.close().success());
    texts
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one turn's whole milestone sequence, as its caller, a subscriber and a watch see it"
)]
fn agent_relay_streams_milestones_to_its_caller_subscribers_and_a_watch() {
    let runtime = Runtime::new(json!({"version":2}));
    let path = fixture_path(&runtime);
    let tools = add_hub_to_fixtures(&runtime);
    let mut parent = Client::start_with_env_and_capabilities(
        &runtime.manager.root,
        &runtime.manager.checkout,
        &[("PATH", &path)],
        json!({"elicitation":{"form":{}}}),
    );
    parent.send(
        &json!({"jsonrpc":"2.0","id":"listen","method":"subscriptions/listen","params":{
        "notifications":{"resourceSubscriptions":["hub://agents/reports"]},
        "_meta":{
            canonic_mcp_kit::modern::VERSION_KEY:canonic_mcp_kit::modern::PROTOCOL_VERSION,
            canonic_mcp_kit::modern::CAPABILITIES_KEY:{},
            canonic_mcp_kit::modern::CLIENT_KEY:{"name":"acme-host","version":"1.0"}
        }}}),
    );
    parent.recv();
    parent.send(
        &json!({"jsonrpc":"2.0","id":"run","method":"tools/call","params":{
        "name":"agent_run","arguments":{"kind":"codex","prompt":"Report, then ask"},
        "_meta":{"progressToken":"run-token"}}}),
    );
    wait_for_fixture(&runtime, "relay-turn-started");
    // The report observer looks once a second; let it see the task as it was.
    std::thread::sleep(Duration::from_millis(1500));
    let release = |name: &str| fs::write(runtime.manager.checkout.join(name), "release\n").unwrap();
    release("relay-fixture-report");

    let mut progress = Vec::new();
    let mut observe = |frame: &Value| -> Option<Value> {
        if frame["method"] != "notifications/progress" {
            return None;
        }
        assert_eq!(frame["params"]["progressToken"], "run-token", "{frame}");
        progress.push(frame["params"]["progress"].as_f64().unwrap());
        serde_json::from_str(frame["params"]["message"].as_str().unwrap()).ok()
    };
    // The agent works on until released, so both arrive during its turn.
    let (mut reported, mut updated) = (None, false);
    while reported.is_none() || !updated {
        let frame = parent.recv();
        assert!(frame["id"].is_null(), "{frame}");
        updated |= frame["method"] == "notifications/resources/updated"
            && frame["params"]["uri"] == "hub://agents/reports";
        reported = observe(&frame).or(reported);
    }
    let reported = reported.unwrap();
    assert_eq!(
        (&reported["type"], &reported["kind"], &reported["text"]),
        (
            &json!("agent.report"),
            &json!("progress"),
            &json!("tests pass")
        ),
        "{reported}"
    );
    let execution = reported["execution"].as_str().unwrap();
    let epoch = reported["cursor"]
        .as_str()
        .unwrap()
        .split_once('.')
        .unwrap();
    let start = format!("{}.0", epoch.0);
    let watch = shells::spawn_agent_follow(&runtime, "watch", execution, &["--since", &start]);
    let (status, idle) = shells::agent_wait_result(shells::spawn_agent_follow(
        &runtime,
        "wait",
        execution,
        &["--timeout-ms", "300"],
    ));
    assert_eq!((status, &idle["state"]), (124, &json!("working")), "{idle}");

    release("relay-fixture-codex");
    let mut asked = None;
    let question = loop {
        let frame = parent.recv();
        if frame["method"] == "elicitation/create" {
            break frame;
        }
        asked = observe(&frame).or(asked);
    };
    let asked = asked.expect("the milestone precedes the question");
    assert_eq!(
        (&asked["type"], &asked["kind"], &asked["source"]),
        (
            &json!("agent.needs_input"),
            &json!("question"),
            &json!("relay")
        ),
        "{asked}"
    );
    let (status, waiting) =
        shells::agent_wait_result(shells::spawn_agent_follow(&runtime, "wait", execution, &[]));
    assert_eq!(status, 2, "{waiting}");
    assert_eq!(waiting["milestone"]["id"], asked["id"], "{waiting}");
    // Only the caller can answer: there is no terminal to attach to.
    assert!(waiting["attach_command"].is_null(), "{waiting}");

    let notes = record_backlog(&runtime, execution, waiting["cursor"].clone());
    parent.send(&json!({"jsonrpc":"2.0","id":question["id"],"result":{
        "action":"accept","content":{"label":"answered"}}}));
    let mut after = Vec::new();
    let done = loop {
        let frame = parent.recv();
        if frame["id"] == "run" {
            break frame;
        }
        after.extend(observe(&frame));
    };
    // All of it still arrives, in order and before the result.
    let (settled, backlog) = after.split_last().expect("the turn's outcome");
    assert_eq!(settled["type"], "agent.turn_settled", "{settled}");
    let delivered: Vec<_> = backlog
        .iter()
        .filter(|event| event["type"] == "task.note_added")
        .map(|event| event["text"].as_str().unwrap())
        .collect();
    assert_eq!(delivered, notes);
    assert_eq!(
        done["result"]["structuredContent"]["data"]["text"], "answered",
        "{done}"
    );
    assert!(progress.is_sorted_by(|a, b| a < b), "{progress:?}");

    let output = watch.wait_with_output().unwrap();
    let lines: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        // A watch may fold a burst of notes into one line.
        .filter(|line: &Value| line["type"] != "task.note_added" && line["type"] != "watch.dropped")
        .collect();
    let types: Vec<_> = lines
        .iter()
        .map(|line| line["type"].as_str().unwrap())
        .collect();
    assert_eq!(
        types,
        [
            "watch.started",
            "agent.report",
            "agent.needs_input",
            "agent.input_resolved",
            "agent.turn_settled",
            "agent.exited",
            "watch.ended",
        ],
        "{lines:?}"
    );
    assert_eq!(lines[4]["outcome"], "completed", "{lines:?}");
    // Hub ended the finished agent itself, which is not a failure.
    assert_eq!(lines[5]["exit_status"], 0, "{lines:?}");
    assert_eq!(output.status.code(), Some(0), "{lines:?}");
    assert!(!tools.join("fixture-error.log").exists());
    assert!(parent.close().success());
}
