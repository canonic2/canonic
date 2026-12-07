//! Maintained manager/engine succession, with only fixture-owned native services.
use super::targets::{invoke, wait_execution};
use super::*;

mod failures;
mod releases;

pub(super) fn prepare(runtime: &Runtime, candidate: &Path, request: &str) -> Value {
    let identity = raw_control(&runtime.manager.root, "details", Value::Null, None)["data"].clone();
    exchange(
        &endpoint(&runtime.manager.root, true),
        &json!({"control_version":1,"request_id":request,
        "action":"handover_prepare","manager_id":identity["manager_id"],
        "requires":[identity["state_capability"],"hub-manager-handover-v1"],
        "arguments":{"version":1,"candidate":candidate}}),
    )
}

#[test]
fn automatic_upgrade_source_rejects_release_and_reader_claims_before_fencing() {
    let runtime = Runtime::new(
        json!({"version":2,"services":{"worker":{"kind":"process","command":["/bin/sleep","300"]}}}),
    );
    let before = stable(&runtime);
    let identity = raw_control(&runtime.manager.root, "details", Value::Null, None)["data"].clone();
    for selection in [
        json!({"build":env!("CARGO_PKG_VERSION"),"protocol":IPC,"state":identity["state_version"]}),
        json!({"build":"development","protocol":IPC,"state":identity["state_version"]}),
        json!({"build":"99.0.0","protocol":IPC,"state":999}),
        json!({"build":"99.0.0","protocol":IPC,"state":identity["state_version"],"unknown":true}),
    ] {
        let reply = exchange(
            &endpoint(&runtime.manager.root, true),
            &json!({"control_version":1,"request_id":fresh_id(),
            "action":"handover_prepare","manager_id":identity["manager_id"],
            "requires":[identity["state_capability"],"hub-manager-handover-v1","hub-manager-upgrade-v2"],
            "arguments":{"version":1,"candidate":env!("CARGO_BIN_EXE_hub"),"selection":selection}}),
        );
        assert!(reply["code"].is_string(), "{reply}");
        assert!(progress(&runtime).is_none_or(|state| state.is_null()));
    }
    let attempt = fresh_id();
    let reply = exchange(
        &endpoint(&runtime.manager.root, true),
        &json!({"control_version":1,"request_id":attempt,
        "action":"handover_prepare","manager_id":identity["manager_id"],
        "requires":[identity["state_capability"],"hub-manager-handover-v1","hub-manager-upgrade-v2"],
        "arguments":{"version":1,"candidate":env!("CARGO_BIN_EXE_hub"),
            "selection":{"build":"99.0.0","protocol":IPC,"state":identity["state_version"]}}}),
    );
    assert!(reply["code"].is_null(), "{reply}");
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        let status = progress(&runtime).unwrap();
        if status["phase"] == "deferred" {
            assert!(
                status["error"]["message"]
                    .as_str()
                    .unwrap()
                    .contains("incompatible"),
                "{status}"
            );
            break;
        }
        assert!(Instant::now() < deadline, "claim was not refused: {status}");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        runtime.status()["runtime"]["services"]["worker"]["report"]["application"],
        before["runtime"]["services"]["worker"]["report"]["application"]
    );
    assert_eq!(
        raw_control(&runtime.manager.root, "details", Value::Null, None)["data"]["manager_id"],
        identity["manager_id"]
    );
    let next = fresh_id();
    let reply = prepare(&runtime, Path::new("/bin/sh"), &next);
    assert!(reply["code"].is_null(), "{reply}");
    let deadline = Instant::now() + Duration::from_secs(10);
    while progress(&runtime).unwrap()["phase"] != "deferred" {
        assert!(Instant::now() < deadline, "second attempt did not defer");
        std::thread::sleep(Duration::from_millis(20));
    }
    let retained = raw_control(
        &runtime.manager.root,
        "handover_status",
        json!({"id":attempt}),
        None,
    );
    assert!(retained["code"].is_null(), "{retained}");
    assert_eq!(retained["data"]["id"], attempt);
    assert_eq!(retained["data"]["current"], false);
    let expired = raw_control(
        &runtime.manager.root,
        "handover_status",
        json!({"id":fresh_id()}),
        None,
    );
    assert_eq!(error_code(&expired), "handover_expired", "{expired}");
    assert_eq!(progress(&runtime).unwrap()["id"], next);
    assert_eq!(runtime.stop()["state"], "stopped");
}

#[test]
fn automatic_upgrade_client_waits_for_inflight_handover_before_sending_mutation() {
    let runtime = Runtime::new(
        json!({"version":2,"services":{"worker":{"kind":"process","command":["/bin/sleep","300"]}}}),
    );
    let before = stable(&runtime);
    let attempt = fresh_id();
    let reply = prepare(&runtime, Path::new(env!("CARGO_BIN_EXE_hub")), &attempt);
    assert!(reply["code"].is_null(), "{reply}");
    await_paused(&runtime);
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let result = runtime.call(&["process", "gateway", "enable", "--port", &port.to_string()]);
    assert_eq!(result["listening"], format!("127.0.0.1:{port}"));
    let status = progress(&runtime).unwrap();
    assert_eq!(status["id"], attempt);
    assert_eq!(status["phase"], "active");
    assert_eq!(
        runtime.status()["runtime"]["services"]["worker"]["report"]["application"],
        before["runtime"]["services"]["worker"]["report"]["application"]
    );
    assert_eq!(runtime.stop()["state"], "stopped");
}

fn stable(runtime: &Runtime) -> Value {
    let admitted = runtime.admit(
        "acme",
        &runtime.roots,
        true,
        &std::collections::BTreeMap::new(),
    );
    let started = runtime.settled(admitted);
    assert_eq!(started["operation"]["phase"], "succeeded", "{started}");
    runtime.wait(|s| s["state"] == "running")
}

pub(super) fn progress(runtime: &Runtime) -> Option<Value> {
    use canonic_process_kit::{client, endpoint::Root, protocol::Control};
    let root = Root::explicit(endpoints(&runtime.manager.root)).unwrap();
    let request = Control {
        control_version: 1,
        request_id: fresh_id(),
        requires: Vec::new(),
        manager_id: None,
        action: "handover_status".into(),
        arguments: Value::Null,
    };
    client::control(&root, &request, &client::Options::default())
        .ok()
        .filter(|r| r.code.is_none())
        .map(|r| r.data)
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "One disposable service proves two replacements, unchanged births/launches and final successor stop control"
)]
fn handover_maintained_manager_adopts_native_service_without_relaunch() {
    let mut runtime = Runtime::new(
        json!({"version":2,"services":{"worker":{"kind":"process","command":["/bin/sh","-c","printf 'launch\\n' >> launches; trap 'sleep 0.3; exit 0' TERM; while :; do sleep 0.05; done"]}}}),
    );
    let before = stable(&runtime);
    let old =
        raw_control(&runtime.manager.root, "details", Value::Null, None)["data"]["manager_id"]
            .clone();
    let request = fresh_id();
    let prepared = prepare(&runtime, Path::new(env!("CARGO_BIN_EXE_hub")), &request);
    assert!(prepared["code"].is_null(), "{prepared}");
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        if runtime
            .manager
            .child
            .as_mut()
            .unwrap()
            .try_wait()
            .unwrap()
            .is_some()
        {
            break;
        }
        if let Some(status) = progress(&runtime) {
            assert!(
                !matches!(status["phase"].as_str(), Some("deferred" | "failed")),
                "transfer failed: {status}; candidate: {}",
                fs::read_to_string(runtime.manager.root.join("manager-start.log"))
                    .unwrap_or_default()
            );
        }
        if Instant::now() >= deadline {
            let status = raw_control(&runtime.manager.root, "handover_status", Value::Null, None);
            panic!("old manager did not release ownership: {status}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    wait_ready(&runtime.manager.root, None);
    let next = raw_control(&runtime.manager.root, "details", Value::Null, None)["data"].clone();
    assert_ne!(next["manager_id"], old);
    let status = raw_control(&runtime.manager.root, "handover_status", Value::Null, None);
    assert_eq!(status["data"]["id"], request, "{status}");
    assert_eq!(status["data"]["phase"], "active", "{status}");
    let after = runtime.status();
    assert_eq!(after["state"], "running", "{after}");
    for field in ["guard", "application", "generation_id"] {
        assert_eq!(
            before["runtime"]["services"]["worker"]["report"][field],
            after["runtime"]["services"]["worker"]["report"][field]
        );
    }
    assert_eq!(
        fs::read(runtime.manager.checkout.join("launches")).unwrap(),
        b"launch\n"
    );
    let stale = raw_control(&runtime.manager.root, "drain", Value::Null, old.as_str());
    assert!(
        stale["code"].is_string(),
        "stale incarnation changed successor: {stale}"
    );
    assert_eq!(runtime.status()["state"], "running");
    // The adopted guard can transfer again without retaining an old-manager
    // chain or interpreting the previous owner's loss as an unexpected crash.
    let second = fresh_id();
    let prepared = prepare(&runtime, Path::new(env!("CARGO_BIN_EXE_hub")), &second);
    assert!(prepared["code"].is_null(), "{prepared}");
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        if let Some(status) = progress(&runtime) {
            assert!(
                !matches!(status["phase"].as_str(), Some("deferred" | "failed")),
                "second transfer failed: {status}"
            );
            if status["id"] == second && status["phase"] == "active" {
                break;
            }
        }
        assert!(
            Instant::now() < deadline,
            "second successor did not become ready"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let final_state = runtime.status();
    let retained = raw_control(
        &runtime.manager.root,
        "handover_status",
        json!({"id":request}),
        None,
    );
    assert!(retained["code"].is_null(), "{retained}");
    assert_eq!(retained["data"]["phase"], "active");
    assert_eq!(retained["data"]["current"], false);
    let replay = prepare(&runtime, Path::new(env!("CARGO_BIN_EXE_hub")), &second);
    assert!(
        replay["code"].is_string(),
        "a completed attempt was admitted again: {replay}"
    );
    assert_eq!(
        final_state["runtime"]["services"]["worker"]["report"]["application"],
        before["runtime"]["services"]["worker"]["report"]["application"]
    );
    assert_eq!(
        fs::read(runtime.manager.checkout.join("launches")).unwrap(),
        b"launch\n"
    );
    assert_eq!(runtime.stop()["state"], "stopped");
}

#[test]
fn handover_defers_foreign_candidate_without_stopping_foreground_or_detached_service() {
    for foreground in [false, true] {
        let runtime = Runtime::new(
            json!({"version":2,"services":{"worker":{"kind":"process","command":["/bin/sleep","300"]}}}),
        );
        if foreground {
            let started = runtime.start();
            assert_eq!(started["operation"]["phase"], "succeeded");
        } else {
            stable(&runtime);
        }
        let before =
            runtime.status()["runtime"]["services"]["worker"]["report"]["application"].clone();
        let request = fresh_id();
        let candidate = Path::new("/bin/sh");
        let reply = prepare(&runtime, candidate, &request);
        assert!(reply["code"].is_null(), "{reply}");
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let status = raw_control(&runtime.manager.root, "handover_status", Value::Null, None);
            if status["data"]["phase"] == "deferred" {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "handover did not defer: {status}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            runtime.status()["runtime"]["services"]["worker"]["report"]["application"],
            before
        );
        assert_eq!(runtime.status()["state"], "running");
        let retried = prepare(&runtime, candidate, &request);
        assert_eq!(retried["data"]["phase"], "deferred", "{retried}");
        let different = Path::new(env!("CARGO_BIN_EXE_hub"));
        let mismatch = prepare(&runtime, different, &request);
        assert!(
            mismatch["code"].is_string(),
            "attempt input was replaced: {mismatch}"
        );
        assert_eq!(runtime.stop()["state"], "stopped");
    }
}

pub(super) fn replace(runtime: &Runtime) -> String {
    let request = fresh_id();
    let reply = prepare(runtime, Path::new(env!("CARGO_BIN_EXE_hub")), &request);
    assert!(reply["code"].is_null(), "{reply}");
    await_replacement(runtime, &request);
    request
}

#[test]
fn handover_defers_legacy_owner_reader_without_cancelling_its_work() {
    let runtime = Runtime::new(
        json!({"version":2,"services":{"worker":{"kind":"process","command":["/bin/sleep","300"]}}}),
    );
    let execution = fresh_id();
    let (reply, owner) = raw_owner_compatible(
        &runtime.manager.root,
        &json!({"command":"run_targets","workspace":"acme","targets":["worker"],
            "request_id":execution,"detach":false,"environment":{},"overrides":{}}),
        false,
    );
    assert!(reply["code"].is_null(), "{reply}");
    let before = wait_execution(&runtime, &execution, |state| {
        state["execution"]["phase"] == "running"
    });
    let request = fresh_id();
    let reply = prepare(&runtime, Path::new(env!("CARGO_BIN_EXE_hub")), &request);
    assert!(reply["code"].is_null(), "{reply}");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let status = progress(&runtime).unwrap();
        if status["phase"] == "deferred" {
            assert!(
                status["error"].to_string().contains("pause-safe"),
                "{status}"
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "handover did not defer: {status}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let after = wait_execution(&runtime, &execution, |state| {
        state["execution"]["phase"] == "running"
    });
    assert_eq!(
        runtime.saved_node(&before, "worker"),
        runtime.saved_node(&after, "worker")
    );
    drop(owner);
    let ended = wait_execution(&runtime, &execution, |state| {
        state["execution"]["phase"] == "cancelled"
    });
    assert_eq!(ended["execution"]["reason"], "client_disconnected");
}

pub(super) fn await_paused(runtime: &Runtime) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let status = progress(runtime);
        if status
            .as_ref()
            .is_some_and(|status| status["phase"] == "candidate_validation")
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "predecessor did not pause: {status:?}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

pub(super) fn await_replacement(runtime: &Runtime, request: &str) {
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        if let Some(status) = progress(runtime) {
            assert!(
                !matches!(status["phase"].as_str(), Some("deferred" | "failed")),
                "{status}; {}",
                fs::read_to_string(runtime.manager.root.join("manager-start.log"))
                    .unwrap_or_default()
            );
            if status["id"] == request && status["phase"] == "active" {
                return;
            }
        }
        assert!(Instant::now() < deadline, "successor did not become ready");
        std::thread::sleep(Duration::from_millis(20));
    }
}

struct Client(Option<std::process::Child>);
impl Drop for Client {
    fn drop(&mut self) {
        if let Some(child) = self.0.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[test]
fn handover_preserves_the_relay_startup_failure_while_observation_is_paused() {
    let runtime = Runtime::new(json!({"version":2}));
    let path = super::agent_relay::fixture_path(&runtime);
    let mut parent = super::agent_relay::connect(&runtime, &path);
    let request = parent.request(
        "agent_run",
        json!({
            "kind":"codex","model":"fixture-startup-handover","prompt":"Never deliver this prompt"
        }),
    );
    let start = runtime.manager.checkout.join("relay-startup-execution");
    let deadline = Instant::now() + Duration::from_secs(10);
    let execution = loop {
        if let Ok(execution) = fs::read_to_string(&start)
            && execution.len() == 32
        {
            break execution;
        }
        assert!(Instant::now() < deadline, "fixture did not open its pipe");
        std::thread::sleep(Duration::from_millis(20));
    };
    let running = wait_execution(&runtime, &execution, |state| {
        state["execution"]["phase"] == "running"
    });
    let run = runtime.saved_node(&running, "command");
    let report = Path::new(run["plan_path"].as_str().unwrap())
        .parent()
        .unwrap()
        .join("command/report.json");
    // Model a running observation made without a native application identity.
    // Leave the guard identity intact so the real guard can report its exit.
    let mut running_report: Value = serde_json::from_slice(&fs::read(&report).unwrap()).unwrap();
    running_report["application"] = Value::Null;
    let pending = report.with_extension("fixture");
    fs::write(&pending, running_report.to_string()).unwrap();
    fs::set_permissions(&pending, fs::Permissions::from_mode(0o600)).unwrap();
    fs::rename(pending, &report).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !runtime.saved_node(&running, "command")["services"]["command"]["report"]["application"]
        .is_null()
    {
        assert!(
            Instant::now() < deadline,
            "manager did not observe the fixture receipt"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let pause = failures::Barrier::new(&runtime, "inventory_io");
    fs::write(
        runtime.manager.checkout.join("relay-fixture-codex"),
        "exit\n",
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let observed: Value = serde_json::from_slice(&fs::read(&report).unwrap()).unwrap();
        if observed["exit_code"] == 23 {
            assert_eq!(observed["guard"], running_report["guard"]);
            break;
        }
        assert!(
            Instant::now() < deadline,
            "fixture did not exit: {observed}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    // Keep observations paused beyond the ordinary disconnect window after this exit.
    std::thread::sleep(Duration::from_millis(1400));
    let paused = runtime.saved_node(&running, "command");
    let observation = &paused["services"]["command"];
    assert_eq!(observation["guard"], running_report["guard"]);
    assert!(observation["report"]["application"].is_null());
    assert!(observation["report"]["exit_code"].is_null());
    drop(pause);
    let result = parent.result(request);
    let error = &result["error"];
    assert_eq!(error["code"], "agent_execution_failed", "{result}");
    assert_eq!(error["context"]["execution"], execution, "{result}");
    assert_eq!(error["context"]["exit_code"], 23, "{result}");
    assert!(parent.close().success());
}

#[test]
fn handover_finite_deadline_keeps_running_while_manager_is_paused() {
    let runtime = Runtime::new(json!({"version":2}));
    let mut client = Client(Some(
        Command::new(env!("CARGO_BIN_EXE_hub"))
            .envs(scope_env(&runtime.manager.root))
            .args(project_args(&runtime.manager.root))
            .args([
                "--json",
                "process",
                "exec",
                "--workspace",
                "acme",
                "--timeout-ms",
                "2000",
                "--",
                "/bin/sh",
                "-c",
                "printf '%s' \"$HUB_EXECUTION_ID\" > deadline-execution.tmp && /bin/mv deadline-execution.tmp deadline-execution && exec /bin/sleep 300",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    ));
    let deadline = Instant::now() + Duration::from_secs(15);
    let path = runtime.manager.checkout.join("deadline-execution");
    while !path.exists() {
        assert!(Instant::now() < deadline, "command did not start");
        std::thread::sleep(Duration::from_millis(10));
    }
    let execution = fs::read_to_string(path).unwrap();
    let running = wait_execution(&runtime, &execution, |state| {
        state["execution"]["phase"] == "running"
    });
    let run = runtime.saved_node(&running, "command");
    let report = Path::new(run["plan_path"].as_str().unwrap())
        .parent()
        .unwrap()
        .join("command/report.json");
    // Hold the predecessor at inventory after it has paused its runtime
    // workers. The guard must reach its deadline without a coordinator pass.
    let pause = failures::Barrier::new(&runtime, "inventory_io");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let report: Value = serde_json::from_slice(&fs::read(&report).unwrap()).unwrap();
        if report["cleaned"] == true {
            assert!(
                report["issues"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("job_timeout")),
                "{report}"
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "guard did not enforce its own deadline: {report}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(pause);
    let output = client.0.take().unwrap().wait_with_output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(124),
        "{} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn handover_pipe_exec_keeps_binary_streams_input_and_real_exit_status() {
    let runtime = Runtime::new(json!({"version":2}));
    let mut client=Client(Some(Command::new(env!("CARGO_BIN_EXE_hub"))
        .envs(scope_env(&runtime.manager.root)).args(project_args(&runtime.manager.root))
        .args(["process","exec","--workspace","acme","--","/bin/sh","-c",
        "printf '\\000before\\377'; printf '\\376err\\000' >&2; printf '%s' \"$HUB_EXECUTION_ID\" > execution; IFS= read -r input; printf '%s' \"$input\"; printf '\\000after\\377'; exit 7"])
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap()));
    let deadline = Instant::now() + Duration::from_secs(20);
    let path = runtime.manager.checkout.join("execution");
    while !path.exists() {
        assert!(Instant::now() < deadline, "command did not start");
        std::thread::sleep(Duration::from_millis(20));
    }
    let execution = fs::read_to_string(path).unwrap();
    let before = wait_execution(&runtime, &execution, |state| {
        state["execution"]["phase"] == "running"
            && runtime.saved_node(state, "command")["services"]["command"]["report"]["application"]
                .is_object()
    });
    let birth = runtime.saved_node(&before, "command")["services"]["command"]["report"].clone();
    replace(&runtime);
    let after = invoke(
        &runtime,
        json!({"command":"execution","execution":execution}),
    );
    let report = runtime.saved_node(&after, "command")["services"]["command"]["report"].clone();
    assert_eq!(birth["application"], report["application"]);
    assert_eq!(birth["guard"], report["guard"]);
    client
        .0
        .as_mut()
        .unwrap()
        .stdin
        .take()
        .unwrap()
        .write_all(b"literal $input spaces\n")
        .unwrap();
    let output = client.0.take().unwrap().wait_with_output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(7),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        output.stdout,
        b"\0before\xffliteral $input spaces\0after\xff"
    );
    assert_eq!(output.stderr, b"\xfeerr\0");
}

#[test]
fn handover_foreground_owner_survives_repeated_replacement_and_disconnects_once() {
    let runtime = Runtime::new(
        json!({"version":2,"services":{"worker":{"kind":"process","command":["/bin/sleep","300"]}}}),
    );
    let started = runtime.start();
    let execution = started["execution"]["id"].as_str().unwrap();
    let before = runtime.status()["runtime"]["services"]["worker"]["report"].clone();
    for _ in 0..2 {
        replace(&runtime);
        let state = invoke(
            &runtime,
            json!({"command":"execution","execution":execution}),
        );
        assert_eq!(state["owner_attached"], true, "{state}");
        assert_eq!(state["execution"]["phase"], "running", "{state}");
        assert_eq!(
            runtime.status()["runtime"]["services"]["worker"]["report"]["application"],
            before["application"]
        );
    }
    runtime.owners.lock().unwrap().clear();
    let ended = wait_execution(&runtime, execution, |state| {
        state["execution"]["phase"] == "cancelled"
    });
    assert_eq!(
        ended["execution"]["reason"], "client_disconnected",
        "{ended}"
    );
    assert_eq!(runtime.status()["state"], "stopped");
}

#[test]
fn handover_disconnect_while_watchers_are_paused_is_applied_by_successor() {
    let runtime = Runtime::new(
        json!({"version":2,"services":{"worker":{"kind":"process","command":["/bin/sleep","300"]}}}),
    );
    let started = runtime.start();
    let execution = started["execution"]["id"].as_str().unwrap();
    let request = fresh_id();
    let reply = prepare(&runtime, Path::new(env!("CARGO_BIN_EXE_hub")), &request);
    assert!(reply["code"].is_null(), "{reply}");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if progress(&runtime).is_some_and(|status| status["phase"] == "candidate_validation") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "preparation did not pause owner watchers"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    runtime.owners.lock().unwrap().clear();
    await_replacement(&runtime, &request);
    let ended = wait_execution(&runtime, execution, |state| {
        state["execution"]["phase"] == "cancelled"
    });
    assert_eq!(
        ended["execution"]["reason"], "client_disconnected",
        "{ended}"
    );
}
