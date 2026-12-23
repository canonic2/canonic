//! Execution ownership through `hub mcp` against a real manager.

use super::*;
use crate::workspaces::mcp::Client;
use std::collections::BTreeMap;

fn service() -> Value {
    json!({"version":2,"services":{"web":{"kind":"process","command":["/bin/sleep","300"],
        "ready":{"exec":{"command":["/usr/bin/true"]}}}}})
}

fn web_running(status: &Value) -> bool {
    status["state"] == "running"
}

#[test]
fn a_linked_checkout_given_as_project_selects_its_workspace() {
    let runtime = Runtime::new(json!({"version":2}));
    let manager = &runtime.manager;
    let other = manager.checkout.with_file_name("other");
    fs::create_dir(&other).unwrap();
    let attached = call(
        &manager.root,
        &["workspace", "attach", "other", other.to_str().unwrap()],
    );
    assert_eq!(attached["ok"], true, "{attached}");
    let other_id = attached["data"]["workspace"]["id"].as_str().unwrap();
    let mut client = Client::start(
        &manager.root,
        &manager.checkout,
        json!({"elicitation":{"form":{}}}),
    );

    // The server's folder selects another workspace, or none.
    let mut no_default = Client::start(
        &manager.root,
        manager.project.parent().unwrap(),
        json!({"elicitation":{"form":{}}}),
    );
    for connection in [&mut client, &mut no_default] {
        let shown = connection.call("task_show", json!({"project":other}));
        assert_eq!(shown["data"]["workspace_id"], other_id, "{shown}");
        let summary = connection.call("task_show", json!({"project":other,"section":"summary"}));
        assert_eq!(summary["data"]["workspace_id"], other_id, "{summary}");
        let noted = connection.call(
            "task_note_add",
            json!({"project":other,"if_revision":shown["data"]["revision"],"text":"linked note"}),
        );
        assert_eq!(noted["ok"], true, "{noted}");
        let status = connection.call("workspace_show", json!({"project":other}));
        assert_eq!(status["data"]["id"], other_id, "{status}");
        let removal = connection.call("workspace_remove_preview", json!({"project":other}));
        assert_eq!(removal["data"]["workspace"]["id"], other_id, "{removal}");
        // Every workspace's steps stay available through a checkout.
        let steps = connection.call("task_step_next", json!({"project":other,"all":true}));
        assert_eq!(steps["ok"], true, "{steps}");
    }
    assert!(no_default.close().success());
    let notes = |client: &mut Client, workspace: &str| {
        client.call(
            "task_show",
            json!({"workspace":workspace,"section":"notes"}),
        )["data"]
            .to_string()
            .matches("linked note")
            .count()
    };
    assert_eq!(notes(&mut client, "other"), 2);
    assert_eq!(notes(&mut client, "acme"), 0);
    // A stop still needs an explicit target.
    let stop = client.call("process_stop", json!({"project":other}));
    assert_eq!(stop["error"]["code"], "invocation", "{stop}");

    let copy = manager.checkout.with_file_name("copied-checkout");
    let link = ".hub/local/workspace.json";
    fs::create_dir_all(copy.join(".hub/local")).unwrap();
    fs::copy(manager.checkout.join(link), copy.join(link)).unwrap();
    let command = ["/usr/bin/touch", "exec-marker"];
    for (tool, arguments) in [
        ("process_exec", json!({"project":copy,"command":command})),
        ("task_show", json!({"project":copy})),
    ] {
        let result = client.call(tool, arguments);
        assert_eq!(result["error"]["code"], "workspace_link", "{result}");
    }
    assert!(!manager.checkout.join("exec-marker").exists());
    assert!(!copy.join("exec-marker").exists());

    // A folder inside a checkout selects as the checkout does.
    let package = other.join("packages/acme");
    fs::create_dir_all(&package).unwrap();
    for (selection, expected) in [
        (json!({"project":other}), &other),
        (json!({"project":other,"workspace":"other"}), &other),
        (json!({"project":package}), &other),
        (json!({"project":package,"workspace":other_id}), &other),
        (
            json!({"project":other,"workspace":"acme"}),
            &manager.checkout,
        ),
        (json!({"project":manager.project}), &manager.checkout),
        (json!({"project":manager.checkout}), &manager.checkout),
        (json!({}), &manager.checkout),
    ] {
        let mut arguments = selection;
        arguments["command"] = json!(["/bin/pwd", "-P"]);
        let result = client.call("process_exec", arguments);
        assert_eq!(result["data"]["exit_status"], 0, "{result}");
        assert_eq!(
            result["data"]["stdout"]["text"]
                .as_str()
                .unwrap()
                .trim_end(),
            expected.canonicalize().unwrap().to_str().unwrap(),
        );
    }
    assert!(!package.join(".hub").exists());
    assert!(client.close().success());
}

#[test]
fn manager_drain_reports_mcp_progress_before_owned_work_finishes() {
    let runtime = Runtime::new(json!({"version":2,"services":{"web":{
        "kind":"process",
        "command":["/bin/sh","-c","trap 'while [ ! -e release ]; do /bin/sleep 0.05; done; exit 0' TERM; touch ready; while :; do /bin/sleep 0.05; done"],
        "ready":{"exec":{"command":["/bin/test","-f","ready"]}}
    }}}));
    let checkout = &runtime.manager.checkout;
    let release = super::native::Release(checkout.join("release"));
    let mut client = Client::start(&runtime.manager.root, checkout, json!({}));
    let started = client.call(
        "process_run",
        json!({"targets":["web"],"detach":true,"wait_ms":8000}),
    );
    assert_eq!(started["data"]["ready"], true, "{started}");
    client.send(
        &json!({"jsonrpc":"2.0","id":90,"method":"tools/call","params":{
            "name":"manager_drain",
            "arguments":{},
            "_meta":{"progressToken":"drain-token"}
        }}),
    );
    let progress = client.recv();
    assert_eq!(progress["method"], "notifications/progress", "{progress}");
    assert_eq!(progress["params"]["progressToken"], "drain-token");
    assert!(
        progress["params"]["message"]
            .as_str()
            .unwrap()
            .contains("draining")
    );
    drop(release);
    let drained = client.result(90);
    assert_eq!(drained["data"]["drained"], true, "{drained}");
    assert!(client.close().success());
}

#[test]
fn manager_drain_can_stop_all_mcp_execution_workers_while_they_are_busy() {
    let runtime = Runtime::new(json!({"version":2}));
    let checkout = &runtime.manager.checkout;
    let mut client = Client::start(&runtime.manager.root, checkout, json!({}));
    let markers: Vec<_> = (0..4).map(|index| format!("exec-{index}-ready")).collect();
    for marker in &markers {
        client.request(
            "process_exec",
            json!({"command":["/bin/sh","-c","touch \"$1\"; exec /bin/sleep 120","sh",marker]}),
        );
    }
    runtime.wait(|_| markers.iter().all(|marker| checkout.join(marker).exists()));

    let drain = client.request("manager_drain", json!({}));
    loop {
        let reply = client.recv();
        if reply["id"] == drain {
            assert_eq!(
                reply["result"]["structuredContent"]["data"]["drained"], true,
                "{reply}"
            );
            break;
        }
    }
    assert!(client.close().success());
}

#[test]
fn service_phase_conflict_links_to_the_registered_blocking_generation() {
    let runtime = Runtime::new(json!({"version":2,"services":{"web":{
        "kind":"process","command":["/bin/sleep","300"],
        "ready":{"exec":{"command":["/bin/test","-f","ready"]},"timeout_ms":1000}
    }}}));
    let marker = runtime.manager.checkout.join("ready");
    fs::write(&marker, "").unwrap();
    let mut client = Client::start(&runtime.manager.root, &runtime.manager.checkout, json!({}));
    let started = client.call("process_run", json!({"targets":["web"],"wait_ms":8000}));
    assert_eq!(started["data"]["ready"], true, "{started}");
    let generation = &started["data"]["execution"]["roots"]["web"];
    fs::remove_file(&marker).unwrap();
    runtime.wait(|value| value["instances"][0]["phase"] == "degraded");

    let refused = client.call("process_run", json!({"targets":["web"],"wait_ms":1000}));
    assert_eq!(refused["error"]["code"], "service_conflict", "{refused}");
    let context = &refused["error"]["context"];
    assert_eq!(context["reason"], "service_phase");
    assert_eq!(context["blocking_generation_id"], *generation);
    let next = &context["next"];
    assert_eq!(next["tool"], "operation_show");
    let inspected = client.call(next["tool"].as_str().unwrap(), next["arguments"].clone());
    assert_eq!(inspected["ok"], true, "{inspected}");
    assert_eq!(inspected["data"]["operation"]["id"], *generation);
    assert_eq!(inspected["data"]["generation"]["state"], "degraded");
    assert!(client.close().success());
}

#[test]
fn reload_conflict_reports_pre_admission_rejection_and_redacts_changed_inputs() {
    let mut recipe = service();
    let targets = ["reload-auth", "reload-graphql", "reload-tasks"];
    for target in targets {
        recipe["commands"][target] = json!({"depends_on":["web"],
            "command":["/bin/sh","-c","echo reloaded >> reload-marker"]});
    }
    recipe["env"] = json!({"RELOAD_TOKEN":"original-private-value"});
    let runtime = Runtime::new(recipe.clone());
    let checkout = &runtime.manager.checkout;
    let mut client = Client::start(&runtime.manager.root, checkout, json!({}));
    let started = client.call("process_run", json!({"targets":["web"],"wait_ms":8000}));
    assert_eq!(started["data"]["ready"], true, "{started}");

    let mut changed = recipe.clone();
    changed["env"]["RELOAD_TOKEN"] = json!("changed-private-value");
    fs::write(checkout.join("hub.yml"), changed.to_string()).unwrap();
    let request = fresh_id();
    let reload = json!({"targets":targets,"request_id":request,"wait_ms":1000});
    let refused = client.call("process_run", reload.clone());
    let error = &refused["error"];
    assert_eq!(error["code"], "service_conflict", "{refused}");
    let message = error["context"]["message"].as_str().unwrap();
    assert!(message.contains("rejected before admission"), "{refused}");
    assert!(!message.contains("operation show"), "{refused}");
    assert_eq!(error["context"]["admission"], "rejected");
    assert_eq!(error["context"]["retry_safe"], true);
    assert_eq!(
        error["context"]["changed_inputs"],
        json!(["environment", "readiness probe inputs"])
    );
    assert!(!refused.to_string().contains("private-value"), "{refused}");
    assert!(!checkout.join("reload-marker").exists());
    let absent = client.call("operation_show", json!({"id":request}));
    assert_eq!(absent["error"]["code"], "operation_missing", "{absent}");

    fs::write(checkout.join("hub.yml"), recipe.to_string()).unwrap();
    let retried = client.call("process_run", reload);
    let operation = &retried["data"]["startup_operation_id"];
    assert!(operation.is_string(), "{retried}");
    let settled = client.call("operation_show", json!({"id":operation,"wait_ms":8000}));
    assert_eq!(
        settled["data"]["operation"]["phase"], "succeeded",
        "{settled}"
    );
    assert_eq!(
        fs::read_to_string(checkout.join("reload-marker"))
            .unwrap()
            .lines()
            .count(),
        3
    );
    assert!(client.close().success());
}

#[test]
fn process_restart_wait_leaves_one_manager_owned_replacement() {
    let runtime = Runtime::new(json!({"version":2,"services":{"web":{
        "kind":"process","command":["/bin/sleep","300"],
        "ready":{"exec":{"command":["/bin/test","-f","ready"]},"timeout_ms":12000}
    }}}));
    let marker = runtime.manager.checkout.join("ready");
    fs::write(&marker, "").unwrap();
    let started = runtime.settled(runtime.admit("acme", &runtime.roots, true, &BTreeMap::new()));
    assert_eq!(started["operation"]["phase"], "succeeded", "{started}");
    fs::remove_file(&marker).unwrap();
    let execution = &started["execution"]["id"];
    let mut client = Client::start(&runtime.manager.root, &runtime.manager.checkout, json!({}));
    let invalid = client.call(
        "process_restart",
        json!({"execution":execution,"target":"web","service":null}),
    );
    assert_eq!(invalid["error"]["code"], "invalid_arguments", "{invalid}");
    let restart = client.call(
        "process_restart",
        json!({"execution":execution,"target":"web","timeout_ms":1,"wait_ready":false}),
    );
    assert_eq!(restart["ok"], false, "{restart}");
    assert_eq!(
        restart["error"]["code"], "restart_wait_timeout",
        "{restart}"
    );
    let operation = &restart["error"]["context"];
    assert!(
        matches!(
            operation["operation_phase"].as_str(),
            Some("accepted" | "effect_pending")
        ),
        "{restart}"
    );
    let id = operation["operation_id"].as_str().unwrap();
    let duplicate = client.call(
        "process_restart",
        json!({"execution":execution,"target":"web","timeout_ms":1}),
    );
    assert_eq!(duplicate["error"]["code"], "restart_pending", "{duplicate}");
    assert!(client.close().success());
    fs::write(&marker, "").unwrap();
    let settled = runtime.settled(runtime.call(&["operation", "show", id]));
    assert_eq!(settled["operation"]["phase"], "succeeded", "{settled}");
    runtime.stop();
}

#[test]
fn process_stop_wins_while_a_replacement_waits_for_readiness() {
    let runtime = Runtime::new(json!({"version":2,"services":{"web":{
        "kind":"process","command":["/bin/sleep","300"],
        "ready":{"exec":{"command":["/bin/test","-f","ready"]},"timeout_ms":30000}
    }}}));
    let marker = runtime.manager.checkout.join("ready");
    fs::write(&marker, "").unwrap();
    let started = runtime.start();
    assert_eq!(started["operation"]["phase"], "succeeded", "{started}");
    let before = runtime.saved_node(&started, "web")["services"]["web"]["guard"].clone();
    fs::remove_file(&marker).unwrap();
    let execution = started["execution"]["id"].as_str().unwrap();
    let output = command(&runtime.manager.root)
        .args([
            "process",
            "restart",
            "-w",
            "acme",
            "--execution",
            execution,
            "--target",
            "web",
            "--timeout-ms",
            "1",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let pending: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        pending["data"]["wait_error"]["code"], "restart_wait_timeout",
        "{pending}"
    );
    let id = pending["data"]["operation"]["id"].as_str().unwrap();
    runtime.wait(|_| {
        let run = runtime.saved_node(&started, "web");
        let observation = &run["services"]["web"];
        observation["guard"] != before && observation["report"]["application"].is_object()
    });
    let replacement = runtime.saved_node(&started, "web");
    let pid = i32::try_from(
        replacement["services"]["web"]["report"]["application"]["pid"]
            .as_u64()
            .unwrap(),
    )
    .unwrap();
    let attempt = fresh_id();
    let identity = raw_control(&runtime.manager.root, "details", Value::Null, None);
    let handover =
        super::handover::prepare(&runtime, Path::new(env!("CARGO_BIN_EXE_hub")), &attempt);
    assert!(handover["code"].is_null(), "{handover}");
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let progress = super::handover::progress(&runtime).unwrap();
        if progress["phase"] == "deferred" {
            assert_eq!(progress["error"]["code"], "handover_deferred", "{progress}");
            assert_eq!(progress["error"]["phase"], "inventory", "{progress}");
            break;
        }
        assert!(Instant::now() < deadline, "{progress}");
        std::thread::sleep(Duration::from_millis(30));
    }
    assert_eq!(
        raw_control(&runtime.manager.root, "details", Value::Null, None)["data"]["manager_id"],
        identity["data"]["manager_id"]
    );
    assert_eq!(
        runtime.call(&["operation", "show", id])["operation"]["phase"],
        "effect_pending"
    );
    assert_eq!(runtime.stop()["state"], "stopped");
    let settled = runtime.settled(runtime.call(&["operation", "show", id]));
    assert_eq!(settled["operation"]["phase"], "cancelled", "{settled}");
    assert!(!super::native::alive(pid));
}

#[test]
fn task_summary_reports_live_runtime_and_labels_the_saved_fallback() {
    let mut runtime = Runtime::new(service());
    let mut client = Client::start(&runtime.manager.root, &runtime.manager.checkout, json!({}));
    let started = client.call("process_run", json!({"targets":["web"],"detach":true}));
    assert_eq!(started["ok"], true, "{started}");
    assert_eq!(started["data"]["owner"], "manager", "{started}");
    assert!(started["data"]["ready"].is_boolean(), "{started}");
    runtime.wait(web_running);
    let workspace = client.call("workspace_show", json!({"workspace":"acme"}));
    assert_eq!(workspace["data"]["state"], "running", "{workspace}");
    assert_eq!(workspace["data"]["saved_state"], "stopped", "{workspace}");

    let show = json!({"workspace":"acme","section":"summary"});
    let running = client.call("task_show", show.clone());
    assert_eq!(running["data"]["runtime_state"], "running", "{running}");
    assert_eq!(running["data"]["runtime_observation"], "live", "{running}");
    let cli = runtime.call(&["task", "show", "-w", "acme", "--section", "summary"]);
    assert_eq!(cli["runtime_state"], "running", "{cli}");
    assert_eq!(cli["runtime_observation"], "live", "{cli}");

    let stopped = runtime.stop();
    assert_eq!(stopped["state"], "stopped", "{stopped}");
    let live = client.call("task_show", show.clone());
    assert_eq!(live["data"]["runtime_state"], "stopped", "{live}");
    assert_eq!(live["data"]["runtime_observation"], "live", "{live}");
    assert_eq!(live["data"]["revision"], running["data"]["revision"]);

    runtime.manager.stop();
    let saved = client.call("task_show", show);
    assert_eq!(saved["data"]["runtime_state"], "stopped", "{saved}");
    assert_eq!(saved["data"]["runtime_observation"], "saved", "{saved}");
    assert!(
        !endpoints(&runtime.manager.root)
            .join("manager.sock")
            .exists()
    );
    assert!(client.close().success());
}

#[test]
fn handover_mcp_connection_keeps_its_owner_and_can_execute_after_replacement() {
    let runtime = Runtime::new(service());
    let mut client = Client::start(&runtime.manager.root, &runtime.manager.checkout, json!({}));
    let started = client.call("process_run", json!({"targets":["web"]}));
    assert_eq!(started["data"]["ready"], true, "{started}");
    let execution = started["data"]["execution"]["id"].clone();
    super::handover::replace(&runtime);
    let command = client.call(
        "process_exec",
        json!({"command":["/bin/echo","after-handover"],"execution":execution}),
    );
    assert_eq!(command["data"]["exit_status"], 0, "{command}");
    assert_eq!(
        command["data"]["stdout"]["text"], "after-handover\n",
        "{command}"
    );
    assert!(web_running(&runtime.status()));
    assert!(client.close().success());
    runtime.wait(|status| status["state"] == "stopped");
}

#[test]
fn handover_mcp_exec_finishing_during_pause_keeps_its_committed_exit_status() {
    let runtime = Runtime::new(json!({"version":2}));
    let mut client = Client::start(&runtime.manager.root, &runtime.manager.checkout, json!({}));
    std::thread::scope(|scope| {
        let finished=scope.spawn(move||{
            let result=client.call("process_exec",json!({"command":["/bin/sh","-c","printf '%s' \"$HUB_EXECUTION_ID\" > mcp-pending; mv mcp-pending mcp-running; while [ ! -f mcp-finish ]; do sleep 0.05; done; printf complete; exit 7"]}));
            assert!(client.close().success());result
        });
        let deadline = Instant::now() + Duration::from_secs(15);
        while !runtime.manager.checkout.join("mcp-running").exists() {
            assert!(Instant::now() < deadline, "MCP command did not start");
            std::thread::sleep(Duration::from_millis(10));
        }
        let execution = fs::read_to_string(runtime.manager.checkout.join("mcp-running")).unwrap();
        super::targets::wait_execution(&runtime, &execution, |state| {
            state["execution"]["phase"] == "running"
        });
        let reply =
            super::handover::prepare(&runtime, Path::new(env!("CARGO_BIN_EXE_hub")), &fresh_id());
        assert!(reply["code"].is_null(), "{reply}");
        super::handover::await_paused(&runtime);
        fs::write(runtime.manager.checkout.join("mcp-finish"), b"finish").unwrap();
        let result = finished.join().unwrap();
        assert_eq!(result["data"]["exit_status"], 7, "{result}");
        assert_eq!(result["data"]["stdout"]["text"], "complete", "{result}");
    });
}

#[test]
fn a_foreground_run_stops_with_the_connection_and_a_detached_run_does_not() {
    let runtime = Runtime::new(service());
    let mut client = Client::start(&runtime.manager.root, &runtime.manager.checkout, json!({}));
    let started = client.call("process_run", json!({"targets":["web"]}));
    assert_eq!(started["data"]["ready"], true, "{started}");
    assert_eq!(started["data"]["owner"], "connection");
    runtime.wait(web_running);
    assert!(client.close().success());
    runtime.wait(|status| status["state"] == "stopped");

    let mut client = Client::start(&runtime.manager.root, &runtime.manager.checkout, json!({}));
    let detached = client.call(
        "process_run",
        json!({"targets":["web"],"workspace":"acme","detach":true,"wait_ms":8000}),
    );
    assert_eq!(detached["data"]["ready"], true, "{detached}");
    assert_eq!(detached["data"]["owner"], "manager");
    assert!(client.close().success());
    let status = runtime.status();
    assert!(web_running(&status), "{status}");
    runtime.stop();
}

#[test]
fn detached_start_and_operation_wait_return_pending_then_the_exact_outcome() {
    let runtime = Runtime::new(json!({
        "version":2,
        "services":{"web":{"kind":"process","command":["/bin/sleep","300"],
            "depends_on":{"job":"completed"}}},
        "commands":{"job":{"command":["/bin/sh","-c",
            "while [ ! -f finish ]; do sleep 0.05; done; exit 7"],"timeout_ms":15000}}
    }));
    let mut client = Client::start(&runtime.manager.root, &runtime.manager.checkout, json!({}));
    let pending = client.call(
        "process_run",
        json!({"targets":["web"],"detach":true,"wait_ms":1}),
    );
    assert_eq!(pending["data"]["ready"], false, "{pending}");
    let operation = &pending["data"]["startup_operation_id"];
    assert!(operation.is_string(), "{pending}");
    let pending = client.call("operation_show", json!({"id":operation,"wait_ms":5}));
    assert_eq!(
        pending["data"]["operation"]["phase"], "effect_pending",
        "{pending}"
    );

    fs::write(runtime.manager.checkout.join("finish"), b"").unwrap();
    let failed = client.call("operation_show", json!({"id":operation,"wait_ms":8000}));
    assert_eq!(failed["data"]["operation"]["phase"], "failed", "{failed}");
    assert_eq!(failed["data"]["execution"]["phase"], "failed");
    assert!(client.close().success());
}

#[test]
fn operation_wait_returns_the_saved_pending_view_after_manager_loss() {
    let mut runtime = Runtime::new(json!({
        "version":2,
        "services":{"web":{"kind":"process","command":["/bin/sleep","300"],
            "depends_on":{"job":"completed"}}},
        "commands":{"job":{"command":["/bin/sleep","15"],"timeout_ms":20000}}
    }));
    let mut client = Client::start(&runtime.manager.root, &runtime.manager.checkout, json!({}));
    let pending = client.call(
        "process_run",
        json!({"targets":["web"],"detach":true,"wait_ms":1}),
    );
    let operation = pending["data"]["startup_operation_id"].as_str().unwrap();
    runtime.manager.kill();

    let start = Instant::now();
    let saved = client.call("operation_show", json!({"id":operation,"wait_ms":8000}));
    assert_eq!(saved["data"]["observation"], "offline", "{saved}");
    assert_eq!(
        saved["data"]["operation"]["phase"], "effect_pending",
        "{saved}"
    );
    assert!(start.elapsed() < Duration::from_secs(4), "{saved}");

    assert!(client.close().success());
    runtime.manager.start();
    runtime.wait(|status| status["state"] == "stopped");
}

#[test]
fn ownerless_service_cleanup_survives_manager_loss() {
    let mut recipe = service();
    recipe["services"]["web"]["command"] = super::native::held_escape();
    recipe["services"]["web"]["process_groups"] = json!("strict");
    let mut runtime = Runtime::new(recipe);
    let release = super::native::Release(runtime.manager.checkout.join("release"));
    let mut client = Client::start(&runtime.manager.root, &runtime.manager.checkout, json!({}));
    let started = client.call("process_run", json!({"targets":["web"],"detach":true}));
    let execution = &started["data"]["execution"]["id"];
    let generation = &started["data"]["execution"]["roots"]["web"];
    assert!(generation.is_string(), "{started}");
    runtime.wait(|status| {
        status["instances"][0]["phase"] == "recovery_required"
            && status["instances"][0]["owners"] == json!([])
    });
    runtime.manager.kill();
    let offline = client.call("process_stop", json!({"execution":execution}));
    no_manager(&runtime.manager.root);

    fs::write(
        runtime.manager.checkout.join("hub.yml"),
        service().to_string(),
    )
    .unwrap();
    runtime.manager.start();
    let retire = command(&runtime.manager.root)
        .args(["manager", "stop"])
        .output()
        .unwrap();
    assert!(
        !retire.status.success(),
        "unsettled cleanup must hold the manager"
    );
    let request = fresh_id();
    let arguments = json!({"targets":["web"],"request_id":request,"wait_ms":8000});
    let blocked = client.call("process_run", arguments.clone());
    assert_eq!(
        blocked["error"]["code"], "recovery_required",
        "launch: {blocked}; offline stop: {offline}"
    );
    assert_eq!(
        blocked["error"]["context"]["blocking_generation_id"],
        *generation
    );
    assert_eq!(blocked["error"]["context"]["owners"], json!([]));
    let next = &blocked["error"]["context"]["next"];
    let inspected = client.call("operation_show", next["arguments"].clone());
    assert_eq!(inspected["data"]["generation"]["id"], *generation);
    assert_eq!(
        offline["data"]["stop_outcome"], "recovery_required",
        "{offline}"
    );
    let live = client.call("process_stop", json!({"execution":execution}));
    assert_eq!(live["data"]["stop_outcome"], "recovery_required", "{live}");
    assert!(super::native::alive(super::native::read_escaped_pid(
        &runtime.manager.checkout
    )));

    drop(release);
    runtime.wait(|status| status["state"] == "stopped");
    let stopped = client.call("process_stop", json!({"execution":execution}));
    assert_eq!(stopped["data"]["stop_outcome"], "stopped", "{stopped}");
    let replacement = client.call("process_run", arguments);
    assert_eq!(replacement["data"]["ready"], true, "{replacement}");
    assert_ne!(
        replacement["data"]["execution"]["roots"]["web"],
        *generation
    );
    assert!(client.close().success());
}

#[test]
fn retrying_run_keeps_the_original_connection_owner() {
    let runtime = Runtime::new(service());
    let mut client = Client::start(&runtime.manager.root, &runtime.manager.checkout, json!({}));
    let request = "0123456789abcdef0123456789abcdef";
    let started = client.call(
        "process_run",
        json!({"targets":["web"],"request_id":request,"wait_ms":0}),
    );
    assert_eq!(started["ok"], true, "{started}");
    assert_eq!(started["data"]["execution"]["id"], request);
    runtime.wait(web_running);

    let retried = client.call(
        "process_run",
        json!({"targets":["web"],"request_id":request}),
    );
    assert_eq!(retried["ok"], true, "{retried}");
    assert_eq!(retried["data"]["execution"]["id"], request);
    assert_eq!(retried["data"]["ready"], true, "{retried}");
    let command = client.call(
        "process_exec",
        json!({"command":["/bin/echo","still-owned"],"execution":request}),
    );
    assert_eq!(command["ok"], true, "{command}");
    assert_eq!(command["data"]["exit_status"], 0, "{command}");
    assert_eq!(command["data"]["stdout"]["text"], "still-owned\n");
    let status = runtime.status();
    assert!(web_running(&status), "{status}");

    assert!(client.close().success());
    runtime.wait(|status| status["state"] == "stopped");
}

#[test]
fn stopping_an_owned_execution_releases_it_without_closing_the_connection() {
    let runtime = Runtime::new(service());
    let mut client = Client::start(&runtime.manager.root, &runtime.manager.checkout, json!({}));
    let started = client.call("process_run", json!({"targets":["web"]}));
    let execution = started["data"]["execution"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let stopped = client.call("process_stop", json!({"execution":execution}));
    assert_eq!(stopped["ok"], true, "{stopped}");
    runtime.wait(|status| status["state"] == "stopped");
    let listed = client.call("workspace_list", json!({}));
    assert_eq!(listed["ok"], true);
    assert!(client.close().success());
}

#[test]
fn checked_stop_with_a_renamed_target_leaves_the_execution_running() {
    let runtime = Runtime::new(service());
    let mut client = Client::start(&runtime.manager.root, &runtime.manager.checkout, json!({}));
    let started = client.call("process_run", json!({"targets":["web"]}));
    assert_eq!(started["ok"], true, "{started}");
    let execution = &started["data"]["execution"]["id"];
    runtime.wait(web_running);

    let checked = client.call(
        "process_stop",
        json!({"execution":execution,"check_replacement":true}),
    );
    let context = &checked["error"]["context"];
    assert_eq!(checked["error"]["code"], "compose_selection", "{checked}");
    assert_eq!(context["reason"], "no_compose_targets");
    assert_eq!(context["next"]["arguments"]["execution"], *execution);

    let mut incoming = service();
    let services = incoming["services"].as_object_mut().unwrap();
    let web = services.remove("web").unwrap();
    services.insert("new-web".into(), web);
    fs::write(
        runtime.manager.checkout.join("hub.yml"),
        serde_json::to_vec(&incoming).unwrap(),
    )
    .unwrap();

    let checked = client.call(
        "process_stop",
        json!({"execution":execution,"check_replacement":true}),
    );
    assert_eq!(checked["ok"], false, "{checked}");
    assert_eq!(checked["error"]["code"], "compose_selection", "{checked}");
    let context = &checked["error"]["context"];
    assert_eq!(context["reason"], "missing_root_targets");
    assert_eq!(context["missing_targets"], json!(["web"]));
    assert_eq!(context["execution"], *execution);
    let doctor = client.call("doctor", json!({"execution":execution}));
    assert_eq!(doctor["data"]["compose_replacement"]["error"], *context);

    let execution_id = execution.as_str().unwrap();
    let recovery = context["next"]["command"].as_str().unwrap();
    let checked_cli = super::inspection::run_hub(&runtime)
        .args([
            "process",
            "stop",
            "--execution",
            execution_id,
            "--check-replacement",
        ])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&checked_cli.stderr);
    assert_eq!(checked_cli.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains(recovery), "{stderr}");
    let doctor_cli = super::inspection::run_hub(&runtime)
        .args(["doctor", "--execution", execution_id])
        .output()
        .unwrap();
    assert!(doctor_cli.status.success(), "{doctor_cli:?}");
    let stdout = String::from_utf8_lossy(&doctor_cli.stdout);
    assert!(stdout.contains(recovery), "{stdout}");

    let status = runtime.status();
    assert!(web_running(&status), "{status}");

    let next = &context["next"];
    assert_eq!(next["tool"], "process_stop");
    assert_eq!(next["arguments"]["execution"], *execution);
    assert!(next["arguments"].get("check_replacement").is_none());
    let stopped = client.call("process_stop", next["arguments"].clone());
    assert_eq!(stopped["ok"], true, "{stopped}");
    runtime.wait(|status| status["state"] == "stopped");
    let restarted = client.call("process_run", json!({"targets":["new-web"]}));
    assert_eq!(restarted["ok"], true, "{restarted}");
    runtime.wait(web_running);
    assert!(client.close().success());
    runtime.wait(|status| status["state"] == "stopped");
}

#[test]
fn checked_stop_refuses_ad_hoc_execution_without_missing_targets() {
    let runtime = Runtime::new(service());
    let mut client = Client::start(&runtime.manager.root, &runtime.manager.checkout, json!({}));
    let finished = client.call("process_exec", json!({"command":["/usr/bin/true"]}));
    assert_eq!(finished["data"]["exit_status"], 0, "{finished}");
    let execution = &finished["data"]["execution"]["id"];
    assert!(execution.is_string(), "{finished}");

    let doctor = client.call("doctor", json!({"execution":execution}));
    let assessment = &doctor["data"]["compose_replacement"];
    assert_eq!(assessment["ok"], false, "{doctor}");
    let error = &assessment["error"];
    assert_eq!(error["code"], "compose_selection", "{doctor}");
    assert_eq!(error["reason"], "ad_hoc_execution");
    let message = error["message"].as_str().unwrap();
    assert!(message.contains("ad hoc command"), "{doctor}");
    assert!(error.get("missing_targets").is_none(), "{doctor}");

    let stopped = client.call(
        "process_stop",
        json!({"execution":execution,"check_replacement":true}),
    );
    assert_eq!(stopped["ok"], false, "{stopped}");
    assert_eq!(stopped["error"]["context"], *error);
    assert!(client.close().success());
}

#[test]
fn modern_self_stop_acceptance_releases_the_connections_execution_owner() {
    let runtime = Runtime::new(service());
    let mut client = Client::start(&runtime.manager.root, &runtime.manager.checkout, json!({}));
    let started = client.call("process_run", json!({"targets":["web"]}));
    let execution = started["data"]["execution"]["id"].clone();
    runtime.wait(web_running);
    let arguments = json!({"execution":execution,"allow_self_stop":true});
    let asked = client.modern(
        "tools/call",
        json!({"name":"process_stop","arguments":arguments}),
    );
    assert_eq!(asked["result"]["resultType"], "input_required");
    assert!(web_running(&runtime.status()));
    let stopped = client.modern("tools/call", json!({"name":"process_stop","arguments":arguments,"requestState":asked["result"]["requestState"],"inputResponses":{"confirmation":{"action":"accept"}}}));
    assert_eq!(
        stopped["result"]["structuredContent"]["ok"], true,
        "{stopped}"
    );
    runtime.wait(|status| status["state"] == "stopped");
    assert_eq!(client.call("workspace_list", json!({}))["ok"], true);
    assert!(client.close().success());
}

#[test]
fn a_shared_service_survives_the_connection_while_another_owner_holds_it() {
    let runtime = Runtime::new(service());
    // A terminal owner, as `hub process run web` holds it.
    runtime.admit(
        "acme",
        &["web".into()],
        false,
        &std::collections::BTreeMap::new(),
    );
    runtime.wait(web_running);
    let mut client = Client::start(&runtime.manager.root, &runtime.manager.checkout, json!({}));
    let shared = client.call("process_run", json!({"targets":["web"]}));
    assert_eq!(shared["data"]["ready"], true, "{shared}");
    assert!(client.close().success());
    let status = runtime.status();
    assert!(web_running(&status), "{status}");
    runtime.stop();
}

#[test]
fn exec_returns_the_exit_status_and_output_tails() {
    let runtime = Runtime::new(json!({"version":2}));
    let mut client = Client::start(&runtime.manager.root, &runtime.manager.checkout, json!({}));
    let finished = client.call(
        "process_exec",
        json!({"command":["/bin/sh","-c","printf out; printf err >&2; exit 3"],"output_bytes":2}),
    );
    assert_eq!(finished["ok"], true, "{finished}");
    assert_eq!(finished["data"]["exit_status"], 3);
    assert_eq!(
        finished["data"]["stdout"],
        json!({"text":"ut","truncated":true})
    );
    assert_eq!(
        finished["data"]["stderr"],
        json!({"text":"rr","truncated":true})
    );
    fs::create_dir(runtime.manager.checkout.join("sub")).unwrap();
    let inside = client.call(
        "process_exec",
        json!({"command":["/bin/sh","-c","basename \"$(pwd -P)\""],"cwd":"sub"}),
    );
    assert_eq!(inside["data"]["stdout"]["text"], "sub\n", "{inside}");
    let outside = client.call("process_exec", json!({"command":["true"],"cwd":"../sub"}));
    assert_eq!(outside["error"]["code"], "runtime_cwd", "{outside}");
    assert!(client.close().success());
}

#[test]
fn bounded_log_tails_keep_binary_bounds_and_refuse_redirected_files_offline() {
    use std::os::unix::fs::symlink;
    let mut runtime = Runtime::new(json!({"version":2}));
    let mut client = Client::start(&runtime.manager.root, &runtime.manager.checkout, json!({}));
    let finished = client.call("process_exec", json!({"workspace":"acme", "command":[node(),"-e","process.stdout.write(Buffer.from([0,1,2,255,128]))"],"output_bytes":0}));
    assert_eq!(finished["ok"], true, "{finished}");
    assert_eq!(
        finished["data"]["stdout"],
        json!({"text":"","truncated":true})
    );
    let operation = finished["data"]["execution"]["roots"]["command"]
        .as_str()
        .unwrap();
    for (limit, expected, truncated) in [
        (0, "", true),
        (3, "Av+A", true),
        (5, "AAEC/4A=", false),
        (6, "AAEC/4A=", false),
    ] {
        let result = raw(
            &runtime.manager.root,
            &json!({
                "command":"read_tail", "workspace":"acme", "operation":operation, "service":null, "stream":"stdout", "limit":limit
            }),
        );
        assert!(result["code"].is_null(), "{result}");
        let chunk = &result["data"];
        assert_eq!(chunk["bytes"], expected);
        assert_eq!(chunk["size"], 5);
        assert_eq!(chunk["offset"], 5);
        assert_eq!(chunk["truncated"], truncated);
    }
    let run = runtime.saved_node(&finished["data"], "command");
    let plan = Path::new(run["plan_path"].as_str().unwrap());
    let log = plan.parent().unwrap().join("command/stdout.log");
    fs::write(&log, vec![b'x'; 300_000]).unwrap();
    let result = raw(
        &runtime.manager.root,
        &json!({
            "command":"read_tail", "workspace":"acme", "operation":operation, "service":null, "stream":"stdout", "limit":u64::MAX
        }),
    );
    let chunk = &result["data"];
    assert_eq!(
        chunk["bytes"].as_str().unwrap().len(),
        (256 * 1024_usize).div_ceil(3) * 4
    );
    assert_eq!(chunk["truncated"], true);
    runtime.manager.stop();
    let journal = fs::read(runtime.manager.root.join("journal.jsonl")).unwrap();
    let result = client.call(
        "process_logs",
        json!({"workspace":"acme","operation":operation,"limit":3}),
    );
    assert_eq!(result["data"]["bytes"], "eHh4", "{result}");
    assert!(result["data"]["next_cursor"].is_string());
    fs::write(&log, "old line\nnew line\n").unwrap();
    let id = client.request(
        "process_logs",
        json!({"workspace":"acme","operation":operation,"limit":12,"tail":1}),
    );
    let tailed = client.recv();
    assert_eq!(tailed["id"], id, "{tailed}");
    assert_eq!(
        tailed["result"]["content"][0]["text"], "new line\n",
        "{tailed}"
    );
    assert_eq!(
        tailed["result"]["structuredContent"]["data"]["bytes"],
        "bmV3IGxpbmUK"
    );
    assert_large_utf8_tail_preview(&mut client, &log, operation);
    assert!(
        !endpoints(&runtime.manager.root)
            .join("manager.sock")
            .exists()
    );
    assert_eq!(
        fs::read(runtime.manager.root.join("journal.jsonl")).unwrap(),
        journal
    );
    fs::remove_file(&log).unwrap();
    symlink(runtime.manager.checkout.join("sentinel"), &log).unwrap();
    let refused = client.call(
        "process_logs",
        json!({"workspace":"acme","operation":operation}),
    );
    assert_eq!(refused["ok"], false, "{refused}");
    assert_eq!(
        fs::read_to_string(runtime.manager.checkout.join("sentinel")).unwrap(),
        "user changes"
    );
    assert!(client.close().success());
}

fn assert_large_utf8_tail_preview(client: &mut Client, log: &Path, operation: &str) {
    let complete_log = format!("old line\n{}\nnew line\n", "界".repeat(1500));
    fs::write(log, &complete_log).unwrap();
    let id = client.request(
        "process_logs",
        json!({"workspace":"acme","operation":operation,"limit":8192,"tail":3}),
    );
    let tailed = client.recv();
    assert_eq!(tailed["id"], id, "{tailed}");
    let preview = tailed["result"]["content"][0]["text"].as_str().unwrap();
    assert!(preview.starts_with("[Earlier lines omitted from preview."));
    assert!(preview.ends_with("\nnew line\n"));
    assert!(!preview.contains("old line"));
    assert_eq!(
        tailed["result"]["structuredContent"]["data"]["size"],
        complete_log.len()
    );
}

#[test]
#[ignore = "bounded MCP log-tail comparison on an owned native profile"]
fn bounded_log_tail_measurement() {
    let runtime = Runtime::new(json!({"version":2}));
    let mut client = Client::start(&runtime.manager.root, &runtime.manager.checkout, json!({}));
    let finished = client.call("process_exec", json!({
        "workspace":"acme", "command":[node(), "-e", "process.stdout.write('x'.repeat(300000))"], "output_bytes":32
    }));
    assert_eq!(finished["ok"], true, "{finished}");
    let operation = finished["data"]["execution"]["roots"]["command"]
        .as_str()
        .unwrap();
    for sample in 0..3 {
        let started = Instant::now();
        for _ in 0..16 {
            let result = client.call(
                "process_logs",
                json!({"workspace":"acme", "operation":operation, "limit":32}),
            );
            assert_eq!(result["data"]["bytes"].as_str().unwrap().len(), 44);
            assert!(result["data"]["next_cursor"].is_string());
        }
        println!(
            "bounded-log-tail sample={sample} iterations=16 log_bytes=300000 requested=32 total_ms={:.3}",
            started.elapsed().as_secs_f64() * 1000.0
        );
    }
    assert!(client.close().success());
}
