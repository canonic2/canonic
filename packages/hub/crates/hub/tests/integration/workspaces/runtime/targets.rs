//! Explicit target ownership through real manager/guard boundaries.

use super::*;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, fmt::Write as _};

#[expect(
    clippy::needless_pass_by_value,
    reason = "fixture callers pass json! literals"
)]
pub(super) fn invoke(runtime: &Runtime, action: Value) -> Value {
    let response = raw(&runtime.manager.root, &action);
    assert!(response["code"].is_null(), "{response}");
    response["data"].clone()
}

pub(super) fn wait_execution(
    runtime: &Runtime,
    execution: &str,
    predicate: impl Fn(&Value) -> bool,
) -> Value {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let value = invoke(
            runtime,
            json!({"command":"execution","execution":execution}),
        );
        if predicate(&value) {
            return value;
        }
        assert!(
            Instant::now() < deadline,
            "execution did not settle: {value}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Whether the exact recorded native birth still runs.
fn birth_alive(saved: &Value) -> bool {
    saved["pid"]
        .as_u64()
        .and_then(|pid| i32::try_from(pid).ok())
        .and_then(|pid| libproc::proc_pid::pidinfo::<libproc::bsd_info::BSDInfo>(pid, 0).ok())
        .is_some_and(|info| {
            Some(info.pbi_start_tvsec) == saved["birth_seconds"].as_u64()
                && Some(info.pbi_start_tvusec) == saved["birth_micros"].as_u64()
        })
}

/// The native birth of the service that wrote its pid to `service.pid`.
fn service_birth(runtime: &Runtime) -> Value {
    let pid: i32 = fs::read_to_string(runtime.manager.checkout.join("service.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let info = libproc::proc_pid::pidinfo::<libproc::bsd_info::BSDInfo>(pid, 0).unwrap();
    json!({"pid":pid,"birth_seconds":info.pbi_start_tvsec,"birth_micros":info.pbi_start_tvusec})
}

fn ready(value: &Value) -> bool {
    value["execution"]["phase"] == "running"
        && value["operation"]["phase"] == "succeeded"
        && value["startup_operation_id"] != value["execution"]["id"]
        && value["instances"]
            .as_array()
            .unwrap()
            .iter()
            .all(|instance| {
                matches!(
                    instance["phase"].as_str(),
                    Some("ready" | "running" | "stopped")
                )
            })
}

#[test]
fn borrowed_service_checks_and_exports_an_endpoint_without_owning_it() {
    use std::io::{BufRead, BufReader};
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = listener.local_addr().unwrap();
    let database_url = format!("postgresql://{address}/app");
    let web = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let web_address = web.local_addr().unwrap();
    let supabase_url = format!("http://{web_address}");
    let responder = web.try_clone().unwrap();
    let http = std::thread::spawn(move || {
        let (mut stream, _) = responder.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut request = String::new();
        BufReader::new(&stream).read_line(&mut request).unwrap();
        assert!(request.starts_with("GET /auth/v1/health "), "{request}");
        std::io::Write::write_all(
            &mut stream,
            b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n",
        )
        .unwrap();
    });
    let runtime = Runtime::new(json!({
        "version": 2,
        "services": {
            "db": {
                "kind": "borrowed", "env": {"DATABASE_URL": database_url},
                "ready": {"exec": {"command": [node(), "-e", concat!(
                    "const u = new URL(process.env.DATABASE_URL); ",
                    "const socket = require('node:net').connect(+u.port, u.hostname); ",
                    "socket.on('connect', () => socket.destroy()); ",
                    "socket.on('error', () => process.exit(3));"
                )]}}
            },
            "supabase": {
                "kind": "borrowed", "env": {"SUPABASE_URL": supabase_url},
                "depends_on": ["db"],
                "env_file": ".env.supabase.local",
                "ready": {"exec": {"command": ["/bin/sh", "-c",
                    "test \"$DATABASE_URL\" = fixture-override && curl -fsS -o /dev/null \"$SUPABASE_URL/auth/v1/health\""
                ]}}
            }
        },
        "commands": {"check": {
            "depends_on": ["db", "supabase"],
            "command": ["/bin/sh", "-c", "printf '%s\\n' \"$DATABASE_URL\" \"$SUPABASE_URL\" > borrowed-endpoints"]
        }}
    }));
    let checkout = &runtime.manager.checkout;
    super::super::git::git(checkout, &["init", "-b", "main"]);
    fs::write(checkout.join(".gitignore"), ".env.supabase.local\n").unwrap();
    fs::write(
        checkout.join(".env.supabase.local"),
        "DATABASE_URL=fixture-override\n",
    )
    .unwrap();
    let result = runtime.call(&["process", "run", "check", "-w", "acme"]);
    assert_eq!(result["exit_status"], 0, "{result}");
    http.join().unwrap();
    let instances = result["instances"].as_array().unwrap();
    assert_eq!(
        instances
            .iter()
            .filter(|node| node["borrowed"] == true)
            .count(),
        2,
        "{result}"
    );
    assert_eq!(
        fs::read_to_string(runtime.manager.checkout.join("borrowed-endpoints")).unwrap(),
        format!("{database_url}\n{supabase_url}\n")
    );
    assert!(std::net::TcpStream::connect(address).is_ok());
    assert!(std::net::TcpStream::connect(web_address).is_ok());
}

#[test]
fn failed_borrowed_checker_keeps_its_final_stderr_after_settlement() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let runtime = Runtime::new(json!({
        "version": 2,
        "services": {"database": {
            "kind": "borrowed",
            "ready": {"timeout_ms": 1000, "exec": {"command": ["/bin/sh", "-c",
                "printf '%65536s\\n' '' >&2; printf 'fixture-checker-end\\n' >&2; exit 7"
            ]}}
        }}
    }));
    let output = command(&runtime.manager.root)
        .args(["process", "run", "database", "-w", "acme"])
        .output()
        .unwrap();
    assert!(!output.status.success(), "{output:?}");
    let response: Value = serde_json::from_slice(&output.stdout).unwrap();
    let failure = &response["data"]["failure_diagnostic"];
    assert_eq!(failure["target"], "database", "{response}");
    assert_eq!(failure["next"]["tool"], "process_logs", "{response}");
    let operation = failure["next"]["arguments"]["operation"].as_str().unwrap();
    runtime.wait(|status| status["state"] == "stopped");
    let logs = runtime.call(&[
        "process",
        "logs",
        "--operation",
        operation,
        "--stream",
        "stderr",
        "--tail",
        "1",
        "-w",
        "acme",
    ]);
    let stderr = STANDARD.decode(logs["bytes"].as_str().unwrap()).unwrap();
    assert!(stderr.ends_with(b"fixture-checker-end\n"), "{logs}");
}

#[test]
fn failed_target_result_points_to_the_saved_stderr() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let runtime = Runtime::new(json!({
        "version": 2,
        "commands": {"check": {"command": ["/bin/sh", "-c", "echo fixture-failure >&2; exit 7"]}}
    }));
    let output = command(&runtime.manager.root)
        .args(["process", "run", "check", "-w", "acme"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(7), "{output:?}");
    let response: Value = serde_json::from_slice(&output.stdout).unwrap();
    let failure = &response["data"]["failure_diagnostic"];
    assert_eq!(failure["target"], "check", "{response}");
    assert!(failure["observed"].is_string(), "{response}");
    assert_eq!(failure["next"]["tool"], "process_logs", "{response}");
    let next = &failure["next"]["arguments"];
    let logs = runtime.call(&[
        "--project",
        next["project"].as_str().unwrap(),
        "process",
        "logs",
        "--operation",
        next["operation"].as_str().unwrap(),
        "--stream",
        next["stream"].as_str().unwrap(),
        "-w",
        next["workspace"].as_str().unwrap(),
    ]);
    let stderr = STANDARD.decode(logs["bytes"].as_str().unwrap()).unwrap();
    assert_eq!(stderr, b"fixture-failure\n", "{logs}");

    let output = command(&runtime.manager.root)
        .args(["process", "run", "missing", "-w", "acme"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let refused: Value = serde_json::from_slice(&output.stdout).unwrap();
    let error = &refused["error"]["context"];
    assert_eq!(error["target"], "missing", "{refused}");
    assert_eq!(error["next"]["tool"], "config_plan", "{refused}");
    let project = error["next"]["arguments"]["project"].as_str().unwrap();
    let plan = runtime.call(&["--project", project, "config", "plan"]);
    assert!(plan.to_string().contains("check"), "{plan}");
}

pub(super) fn approve_command_hooks(runtime: &Runtime) {
    let checkout = &runtime.manager.checkout;
    super::super::git::git(checkout, &["init", "-b", "main"]);
    fs::write(checkout.join(".gitignore"), "hub.local.yml\n").unwrap();
    fs::write(
        checkout.join("hub.local.yml"),
        "version: 2\nhooks: {allow_commands: true}\n",
    )
    .unwrap();
}

#[test]
fn process_hooks_follow_one_shared_generation_through_readiness_and_final_stop() {
    let runtime = Runtime::new(json!({
        "version": 2,
        "services": {"worker": {
            "kind": "process", "command": ["/bin/sh", "-c", "test -e launch-input && exec /bin/sleep 300"],
            "ready": {"exec": {"command": ["/bin/test", "-f", "launch-input"]}}
        }},
        "hooks": {
            "before_launch": [{"id":"prepare","action":"command","target":"worker","timeout_ms":900_000,
                "command":["/bin/sh","-c","touch launch-input; echo launch >> hook-events"]}],
            "after_ready": [{"id":"ready","action":"command","target":"worker",
                "command":["/bin/sh","-c","echo ready >> hook-events"]}],
            "after_stop": [{"id":"stop","action":"command","target":"worker","timeout_ms":900_000,
                "command":["/bin/sh","-c","echo stop >> hook-events"]}]
        }
    }));
    approve_command_hooks(&runtime);
    let first = runtime.settled(runtime.admit("acme", &runtime.roots, true, &BTreeMap::new()));
    assert!(ready(&first), "{first}");
    let second = runtime.settled(runtime.admit("acme", &runtime.roots, true, &BTreeMap::new()));
    assert!(ready(&second), "{second}");
    assert_eq!(node_id(&first, "worker"), node_id(&second, "worker"));
    let events = runtime.manager.checkout.join("hook-events");
    assert_eq!(fs::read_to_string(&events).unwrap(), "launch\nready\n");
    runtime.call(&[
        "process",
        "stop",
        "--execution",
        first["execution"]["id"].as_str().unwrap(),
    ]);
    assert_eq!(fs::read_to_string(&events).unwrap(), "launch\nready\n");
    let last = second["execution"]["id"].as_str().unwrap();
    runtime.call(&["process", "stop", "--execution", last]);
    let stopped = wait_execution(&runtime, last, |result| {
        result["instances"][0]["phase"] == "stopped"
    });
    assert_eq!(
        stopped["instances"][0]["hooks"]["after_stop"][0]["status"], "completed",
        "{stopped}"
    );
    assert_eq!(fs::read_to_string(events).unwrap(), "launch\nready\nstop\n");
}

#[test]
fn process_restart_reports_hook_and_replacement_failures() {
    for (marker, detail, launches) in [
        ("fail-stop", "after_stop hook failed", 1),
        ("fail-launch", "before_launch hook failed", 1),
        ("fail-exit", "service_exited", 2),
        ("fail-ready", "replacement did not become ready", 2),
    ] {
        let runtime = Runtime::new(json!({"version":2,"services":{"web":{
            "kind":"process",
            "command":["/bin/sh","-c","echo launched >> launches; test ! -e fail-exit || exit 7; exec /bin/sleep 300"],
            "ready":{"exec":{"command":["/bin/test","!","-e","fail-ready"]},"timeout_ms":1800}
        }},"hooks":{
            "before_launch":[{"id":"launch","target":"web","action":"command","command":["/bin/test","!","-e","fail-launch"]}],
            "after_stop":[{"id":"stop","target":"web","action":"command","command":["/bin/test","!","-e","fail-stop"]}]
        }}));
        approve_command_hooks(&runtime);
        let started = runtime.start();
        assert_eq!(started["operation"]["phase"], "succeeded", "{started}");
        fs::write(runtime.manager.checkout.join(marker), "").unwrap();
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
                "12000",
            ])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{marker}: {output:?}");
        let result: Value = serde_json::from_slice(&output.stdout).unwrap();
        let operation = &result["data"]["operation"];
        assert_eq!(operation["phase"], "failed", "{result}");
        assert!(
            operation["detail"].as_str().unwrap().contains(detail),
            "{result}"
        );
        assert_eq!(
            fs::read_to_string(runtime.manager.checkout.join("launches"))
                .unwrap()
                .lines()
                .count(),
            launches,
            "{marker}"
        );
        assert_eq!(runtime.stop()["state"], "stopped");
    }
}

#[test]
fn process_hooks_record_failure_separately_and_block_only_before_launch() {
    let runtime = Runtime::new(json!({
        "version": 2,
        "commands": {
            "refuse": {"command": ["/usr/bin/touch", "unexpected-launch"]},
            "job": {"command": ["/bin/sh", "-c", "exit 7"]}
        },
        "hooks": {
            "before_launch": [{"id":"precheck","action":"command","target":"refuse","command":["/usr/bin/false"]}],
            "after_completion": [{"id":"collect","action":"command","target":"job",
                "command":["/bin/sh","-c","printf '%s' \"$HUB_HOOK_EXIT_CODE\" > job-code; exit 3"]}]
        }
    }));
    approve_command_hooks(&runtime);
    let refused =
        runtime.settled(runtime.admit("acme", &["refuse".into()], false, &BTreeMap::new()));
    assert_eq!(
        refused["instances"][0]["hooks"]["before_launch"][0]["code"], "hook_exit",
        "{refused}"
    );
    assert!(!runtime.manager.checkout.join("unexpected-launch").exists());
    let job = runtime.settled(runtime.admit("acme", &["job".into()], false, &BTreeMap::new()));
    assert_eq!(job["instances"][0]["exit_code"], 7, "{job}");
    assert_eq!(
        job["instances"][0]["hooks"]["after_completion"][0]["code"], "hook_exit",
        "{job}"
    );
    assert_eq!(
        fs::read_to_string(runtime.manager.checkout.join("job-code")).unwrap(),
        "7"
    );
}

#[test]
fn process_hooks_timeout_reaps_the_command_group_before_failing_launch() {
    let mut runtime = Runtime::new(json!({
        "version": 2,
        "commands": {"job": {"command": ["/usr/bin/touch", "job-started"]}},
        "hooks": {"before_launch": [{
            "id": "slow", "action": "command", "target": "job", "timeout_ms": 250,
            "command": ["/bin/sh", "-c", "touch hook-started; (sleep 1; touch hook-survived) & wait"]
        }]}
    }));
    approve_command_hooks(&runtime);
    let result = runtime.settled(runtime.admit("acme", &["job".into()], false, &BTreeMap::new()));
    assert_eq!(
        result["instances"][0]["hooks"]["before_launch"][0]["code"], "hook_timeout",
        "{result}"
    );
    assert!(runtime.manager.checkout.join("hook-started").exists());
    std::thread::sleep(Duration::from_secs(1));
    assert!(!runtime.manager.checkout.join("hook-survived").exists());
    assert!(!runtime.manager.checkout.join("job-started").exists());
    runtime.manager.stop();
    let offline = runtime.call(&[
        "operation",
        "show",
        result["execution"]["id"].as_str().unwrap(),
    ]);
    assert_eq!(offline["observation"], "offline");
    assert_eq!(
        offline["instances"][0]["hooks"]["before_launch"][0]["code"], "hook_timeout",
        "{offline}"
    );
}

fn guard_startup_failure(runtime: &Runtime, target: &str, code: &str) -> String {
    let admitted = runtime.begin();
    let generation = node_id(&admitted, target).to_owned();
    let result = runtime.settled(admitted);
    assert_eq!(result["operation"]["phase"], "failed", "{result}");
    let operation = runtime.call(&["operation", "show", &generation]);
    let failure = &operation["workspace"]["failure"];
    assert_eq!(failure["code"], code, "{operation}");
    failure["message"]
        .as_str()
        .expect("launch failure message")
        .to_owned()
}

#[cfg(debug_assertions)]
#[test]
fn guard_startup_retries_before_running_dependency_once() {
    let runtime = Runtime::new(json!({"version":2,
        "commands":{
            "prepare":{"command":["/bin/sh","-c","echo prepared >> attempts"]},
            "next":{"command":["/bin/sh","-c","test -f attempts && touch next-ran"],
                "depends_on":{"prepare":"completed"}}},
        "services":{"worker":{"kind":"process","command":["/bin/sleep","300"],
            "depends_on":{"next":"completed"}}}
    }));
    let fault = user_dir(&runtime.manager.root).join("guard-startup-prepare");
    fs::write(&fault, "delay").unwrap();
    let admitted = runtime.begin();
    let deadline = Instant::now() + Duration::from_secs(3);
    while fault.exists() {
        assert!(
            Instant::now() < deadline,
            "fixture guard did not reach its bound socket"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let run = runtime.saved_node(&admitted, "prepare");
    let controller = Path::new(run["plan_path"].as_str().unwrap())
        .with_file_name("prepare")
        .join("controller.json");
    let first: Value = serde_json::from_slice(&fs::read(&controller).unwrap()).unwrap();
    let first_socket = Path::new(first["socket"].as_str().unwrap());
    assert!(first_socket.exists(), "{first}");
    let result = runtime.settled(admitted);
    assert_eq!(result["operation"]["phase"], "succeeded", "{result}");
    assert!(!first_socket.exists(), "first guard left its socket behind");
    assert!(!first_socket.parent().unwrap().exists());
    let checkout = &runtime.manager.checkout;
    assert_eq!(
        fs::read_to_string(checkout.join("attempts")).unwrap(),
        "prepared\n"
    );
    assert!(checkout.join("next-ran").is_file());
}

#[cfg(debug_assertions)]
#[test]
fn guard_startup_reports_permanent_error_without_retry() {
    let runtime = Runtime::new(json!({"version":2,
        "commands":{"prepare":{"command":["/bin/sh","-c","touch prepare-ran"]}},
        "services":{"worker":{"kind":"process","command":["/bin/sleep","300"],
            "depends_on":{"prepare":"completed"}}}
    }));
    let fault = user_dir(&runtime.manager.root).join("guard-startup-prepare");
    fs::write(&fault, "fail").unwrap();
    let message = guard_startup_failure(&runtime, "prepare", "process_handshake");
    assert!(!fault.exists(), "fixture guard did not encounter the fault");
    assert!(!runtime.manager.checkout.join("prepare-ran").exists());
    assert!(message.contains("Guard exited"), "{message}");
    assert!(
        message.contains("process_guard_busy: fixture guard folder is busy"),
        "{message}"
    );
}

#[cfg(debug_assertions)]
#[test]
fn guard_startup_reports_both_timeouts_after_one_retry() {
    let runtime = Runtime::new(json!({"version":2,
        "services":{"worker":{"kind":"process","command":["/bin/sh","-c","touch worker-ran"]}}
    }));
    let fault = user_dir(&runtime.manager.root).join("guard-startup-worker");
    fs::write(&fault, "delay\ndelay").unwrap();
    let message = guard_startup_failure(&runtime, "worker", "process_handshake");
    assert!(!fault.exists(), "the guard did not make both attempts");
    assert!(!runtime.manager.checkout.join("worker-ran").exists());
    assert_eq!(message.matches("Manager timed out").count(), 2, "{message}");
    assert!(message.contains("Retry failed"), "{message}");
}

#[test]
fn guard_startup_reports_application_spawn_error() {
    use std::os::unix::fs::PermissionsExt;

    let runtime = Runtime::new(json!({"version":2,
        "services":{"worker":{"kind":"process","command":["./broken-executable"]}}
    }));
    let executable = runtime.manager.checkout.join("broken-executable");
    fs::write(&executable, "#!/no-such-test-interpreter\n").unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
    let message = guard_startup_failure(&runtime, "worker", "worker: io_error");
    assert!(
        message.contains("Guard could not spawn the application"),
        "{message}"
    );
    assert!(message.contains("os error 2"), "{message}");
    assert!(message.contains(executable.to_str().unwrap()), "{message}");
}

#[test]
fn guard_startup_reports_executable_replacement_after_dependency_is_ready() {
    use std::os::unix::fs::PermissionsExt;

    let runtime = Runtime::new(json!({
        "version": 2,
        "services": {
            "dependency": {
                "kind": "process", "command": ["/bin/sleep", "300"],
                "ready": {"exec": {"command": ["/usr/bin/true"]}}
            },
            "worker": {
                "kind": "process", "command": ["./worker"],
                "depends_on": {"dependency": "ready"}
            }
        },
        "hooks": {"before_launch": [{
            "id": "replace-worker", "action": "command", "target": "worker",
            "command": ["/bin/sh", "-c", "if test -f replacement; then mv replacement worker; fi"]
        }]}
    }));
    for name in ["worker", "replacement"] {
        let executable = runtime.manager.checkout.join(name);
        fs::write(&executable, "#!/bin/sh\nexec /bin/sleep 300\n").unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
    }
    approve_command_hooks(&runtime);
    let result = runtime.start();
    assert_eq!(result["operation"]["phase"], "failed", "{result}");
    let diagnostic = &result["failure_diagnostic"];
    assert_eq!(diagnostic["target"], "worker", "{result}");
    assert_eq!(diagnostic["observed"], "worker: runtime_executable");
    assert!(
        diagnostic["message"]
            .as_str()
            .is_some_and(|message| message.contains("executable identity changed after planning")),
        "{diagnostic}"
    );
    runtime.wait(|status| status["state"] == "stopped");
    assert_eq!(runtime.start()["operation"]["phase"], "succeeded");
}

#[cfg(debug_assertions)]
#[test]
fn guard_startup_reports_guard_side_timeout_after_exit() {
    let runtime = Runtime::new(json!({"version":2,
        "services":{"worker":{"kind":"process","command":["/bin/sh","-c","touch worker-ran"]}}
    }));
    let pause = user_dir(&runtime.manager.root).join("guard-observe-worker");
    fs::write(&pause, "").unwrap();
    let message = guard_startup_failure(&runtime, "worker", "process_handshake");
    assert!(
        !pause.exists(),
        "manager did not pause its receipt observation"
    );
    assert!(
        message.contains("Guard timed out after 5 seconds"),
        "{message}"
    );
    assert!(message.starts_with("worker: "), "{message}");
    assert!(!runtime.manager.checkout.join("worker-ran").exists());
}

#[cfg(debug_assertions)]
#[test]
fn guard_startup_stop_during_timeout_skips_second_attempt() {
    let runtime = Runtime::new(json!({"version":2,
        "services":{"worker":{"kind":"process","command":["/bin/sh","-c","touch worker-ran"]}}
    }));
    let fault = user_dir(&runtime.manager.root).join("guard-startup-worker");
    fs::write(&fault, "delay\ndelay").unwrap();
    let admitted = runtime.begin();
    let execution = admitted["execution"]["id"].as_str().unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    while fs::read_to_string(&fault).unwrap() != "delay" {
        assert!(
            Instant::now() < deadline,
            "first guard did not reach the pause"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    invoke(
        &runtime,
        json!({"command":"stop_execution","execution":execution}),
    );
    let stopped = wait_execution(&runtime, execution, |view| {
        view["execution"]["phase"] == "cancelled"
            && view["execution"]["references_released"] == true
    });
    assert_eq!(stopped["instances"][0]["phase"], "stopped", "{stopped}");
    assert_eq!(
        fs::read_to_string(fault).unwrap(),
        "delay",
        "a replacement guard started"
    );
    assert!(!runtime.manager.checkout.join("worker-ran").exists());
}

#[test]
fn manager_drain_stops_live_shared_service_and_all_execution_owners_before_exit() {
    let mut runtime = Runtime::new(json!({"version":2,"services":{
        "worker":{"kind":"process",
            "command":["/bin/sh","-c","trap 'touch drained; exit 0' TERM; touch ready; while :; do sleep 0.05; done"],
            "ready":{"exec":{"command":["/bin/test","-f","ready"]}}}
    }}));
    let mut executions = Vec::new();
    let mut generation = Value::Null;
    for detach in [false, true] {
        let admitted = runtime.admit(
            "acme",
            &["worker".into()],
            detach,
            &std::collections::BTreeMap::new(),
        );
        let execution = admitted["execution"]["id"].as_str().unwrap().to_owned();
        let running = wait_execution(&runtime, &execution, ready);
        if generation.is_null() {
            generation = running["execution"]["roots"]["worker"].clone();
        } else {
            assert_eq!(running["execution"]["roots"]["worker"], generation);
        }
        executions.push(execution);
    }
    let drained = runtime.call(&["manager", "drain"]);
    assert_eq!(drained["drained"], true, "{drained}");
    let mut manager = runtime.manager.child.take().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while manager.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "drained manager did not exit");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(runtime.manager.checkout.join("drained").is_file());
    assert!(
        !endpoints(&runtime.manager.root)
            .join("manager.sock")
            .exists()
    );
    assert!(
        !endpoints(&runtime.manager.root)
            .join("control.sock")
            .exists()
    );
    let saved = runtime.status();
    assert_eq!(saved["live"], false);
    for id in executions {
        let execution = saved["executions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|execution| execution["id"] == id)
            .unwrap();
        assert_eq!(execution["phase"], "cancelled", "{saved}");
        assert_eq!(execution["references_released"], true, "{saved}");
    }
    let instance = saved["instances"]
        .as_array()
        .unwrap()
        .iter()
        .find(|instance| instance["id"] == generation)
        .unwrap();
    assert_eq!(instance["phase"], "stopped", "{saved}");
    assert_eq!(instance["owners"], json!([]));
}

#[test]
fn escaped_command_settles_on_the_next_command_and_releases_its_live_service() {
    let runtime = Runtime::new(json!({"version":2,
        "services":{"web":{"kind":"process","command":["/bin/sleep","300"],
            "ready":{"exec":{"command":["/usr/bin/true"]}}}},
        "commands":{"test":{"command":super::native::held_escape(),"process_groups":"strict",
            "depends_on":{"web":"ready"}}}
    }));
    let release = super::native::Release(runtime.manager.checkout.join("release"));
    let admitted = runtime.admit(
        "acme",
        &["test".into()],
        false,
        &std::collections::BTreeMap::default(),
    );
    let execution = admitted["execution"]["id"].as_str().unwrap();
    let failed = wait_execution(&runtime, execution, |value| {
        value["execution"]["phase"] == "recovery_required"
    });
    let web = failed["instances"]
        .as_array()
        .unwrap()
        .iter()
        .find(|instance| instance["target"] == "web")
        .unwrap();
    assert_eq!(web["phase"], "ready", "{failed}");
    assert!(
        web["owners"]
            .as_array()
            .unwrap()
            .contains(&json!(execution)),
        "{failed}"
    );
    let generation = admitted["execution"]["roots"]["test"].as_str().unwrap();
    let escaped =
        runtime.saved_node(&admitted, "test")["services"]["test"]["report"]["escaped_members"]
            .as_array()
            .cloned()
            .unwrap_or_default();
    assert!(escaped.iter().any(birth_alive), "{failed}");
    // The fixture releases the escaped process. Cleanup can now settle once
    // Hub verifies the recorded birth is gone.
    drop(release);
    let deadline = Instant::now() + Duration::from_secs(10);
    while escaped.iter().any(birth_alive) {
        assert!(Instant::now() < deadline, "escaped child did not exit");
        std::thread::sleep(Duration::from_millis(50));
    }
    let next = command(&runtime.manager.root)
        .args(["process", "stop", "-w", "acme"])
        .output()
        .unwrap();
    let next: Value = serde_json::from_slice(&next.stdout).unwrap();
    assert_ne!(next["error"]["code"], "recovery_required", "{next}");
    let completed = wait_execution(&runtime, execution, |value| {
        value["execution"]["phase"] == "failed" && value["operation"]["phase"] == "failed"
    });
    let operation = runtime.call(&["operation", "show", generation]);
    assert_eq!(operation["generation"]["state"], "stopped", "{operation}");
    assert_eq!(
        completed["execution"]["references_released"], true,
        "{completed}"
    );
    assert_eq!(
        completed["execution"]["failure"],
        failed["execution"]["failure"]
    );
    assert!(
        completed["instances"]
            .as_array()
            .unwrap()
            .iter()
            .all(|instance| instance["phase"] == "stopped"),
        "{completed}"
    );
    runtime.call(&["workspace", "data-reset", "-w", "acme"]);
    runtime.call(&keep_all("acme"));
}

#[test]
fn a_hundred_registered_workspaces_launch_only_two_explicit_selected_closures() {
    let recipe = json!({"version":2,"services":{
        "api":{"kind":"process","command":[node(),"-e","require('net').createServer(()=>{}).listen(Number(process.argv[1]),'127.0.0.1')","${hub.ports.API_PORT}"],"ports":{"API_PORT":{"protocol":"tcp"}},"ready":{"tcp":{"port":"API_PORT"}}},
        "unused":{"kind":"process","command":["/bin/sh","-c","touch forbidden"]}
    }});
    let runtime = Runtime::new(recipe.clone());
    for number in 1..100 {
        let checkout = runtime.manager.project.join(format!("workspace-{number}"));
        fs::create_dir(&checkout).unwrap();
        fs::write(checkout.join("hub.yml"), recipe.to_string()).unwrap();
        let operation = invoke(
            &runtime,
            json!({"command":"attach","name":format!("workspace-{number}"),"project":runtime.manager.project,"checkout":checkout,"request_id":format!("{:032x}", number+1000),"gate":false}),
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let observed = invoke(
                &runtime,
                json!({"command":"operation","operation":operation["operation"]["id"]}),
            );
            if observed["operation"]["phase"] == "succeeded" {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "registration did not settle: {observed}"
            );
            std::thread::yield_now();
        }
    }
    let list = invoke(&runtime, json!({"command":"list"}));
    // The hundred requested checkouts also register the borrowed project root.
    assert_eq!(list["workspaces"].as_array().unwrap().len(), 101);
    assert!(
        list["workspaces"]
            .as_array()
            .unwrap()
            .iter()
            .all(|workspace| workspace["state"] == "stopped")
    );
    let mut endpoints = std::collections::BTreeSet::new();
    for (workspace, execution) in [("acme", 1201), ("workspace-1", 1202)] {
        let execution = format!("{execution:032x}");
        invoke(
            &runtime,
            json!({"command":"run_targets","workspace":workspace,"targets":["api"],"request_id":execution,"detach":true,"environment":{}}),
        );
        wait_execution(&runtime, &execution, ready);
        let status = invoke(&runtime, json!({"command":"status","workspace":workspace}));
        endpoints.insert(
            status["runtime"]["ports"]["API_PORT"]["port"]
                .as_u64()
                .expect("selected service port"),
        );
    }
    assert_eq!(endpoints.len(), 2);
    let list = invoke(&runtime, json!({"command":"list"}));
    assert_eq!(
        list["workspaces"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|workspace| workspace["state"] == "running")
            .count(),
        2
    );
    for workspace in list["workspaces"].as_array().unwrap() {
        let checkout = Path::new(workspace["checkout"]["path"].as_str().unwrap());
        assert!(!checkout.join("forbidden").exists());
    }
    for execution in [1201, 1202] {
        let execution = format!("{execution:032x}");
        invoke(
            &runtime,
            json!({"command":"stop_execution","execution":execution}),
        );
        wait_execution(&runtime, &execution, |value| {
            value["execution"]["phase"] == "cancelled"
        });
    }
}

#[test]
fn retried_workspace_stop_does_not_cancel_an_execution_created_after_its_frozen_set() {
    let runtime = Runtime::new(
        json!({"version":2,"services":{"worker":{"kind":"process","command":["/bin/sleep","300"]}}}),
    );
    let first = format!("{:032x}", 901);
    let second = format!("{:032x}", 902);
    let stop = format!("{:032x}", 903);
    let run = |id: &str| {
        invoke(
            &runtime,
            json!({"command":"run_targets","workspace":"acme","targets":["worker"],"request_id":id,"detach":true,"environment":{}}),
        )
    };
    run(&first);
    wait_execution(&runtime, &first, ready);
    let action = json!({"command":"stop_workspace","workspace":"acme","request_id":stop});
    let accepted = invoke(&runtime, action.clone());
    assert_eq!(accepted["executions"], json!([first]));
    wait_execution(&runtime, &first, |value| {
        value["execution"]["phase"] == "cancelled"
    });
    run(&second);
    wait_execution(&runtime, &second, ready);
    let retried = invoke(&runtime, action);
    assert_eq!(retried["executions"], accepted["executions"]);
    assert_eq!(retried["operation"]["phase"], "succeeded");
    assert_execution_ready(&runtime, &second);
    invoke(
        &runtime,
        json!({"command":"stop_execution","execution":second}),
    );
    wait_execution(&runtime, &second, |value| {
        value["execution"]["phase"] == "cancelled"
    });
}

#[test]
fn removal_only_stops_running_work_for_a_fresh_review() {
    let runtime = Runtime::new(json!({"version":2,"services":{"worker":{"kind":"process",
            "command":["/bin/sh","-c","echo $$ > service.pid; exec /bin/sleep 300"],
            "ready":{"exec":{"command":["/bin/sh","-c","test -s service.pid"]}}}}}));
    let execution = format!("{:032x}", 911);
    invoke(
        &runtime,
        json!({"command":"run_targets","workspace":"acme","targets":["worker"],"request_id":execution,"detach":true,"environment":{}}),
    );
    wait_execution(&runtime, &execution, ready);
    let birth = service_birth(&runtime);
    let preview = runtime.call(&["workspace", "remove", "-w", "acme", "--dry-run"]);
    let plan = &preview["removal"]["plan"];
    assert_eq!(plan["stops"], json!([execution]), "{preview}");
    assert_eq!(plan["stops_running_work"], true, "{preview}");
    let stale = plan["digest"].as_str().unwrap();
    let data = Path::new(preview["workspace"]["data_path"].as_str().unwrap());
    let added = data.join("added-after-review");
    fs::write(&added, "keep until reviewed").unwrap();
    let output = command(&runtime.manager.root)
        .args(["workspace", "remove", "-w", "acme", "--confirm", stale])
        .output()
        .unwrap();
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(!output.status.success(), "{result}");
    // The refused confirmation leaves the service as it was.
    assert_execution_ready(&runtime, &execution);
    assert!(birth_alive(&birth));
    assert!(added.exists());

    let mut client = crate::workspaces::mcp::Client::start(
        &runtime.manager.root,
        &runtime.manager.project,
        json!({"elicitation":{"form":{}}}),
    );
    // Keeping data leaves the deletion inventory unchanged when another
    // execution starts, but the approval must not expand to that execution.
    let id = client.request(
        "workspace_remove",
        json!({"workspace":"acme","keep":["data"]}),
    );
    let form = client.recv();
    assert_eq!(form["method"], "elicitation/create", "{form}");
    let second = format!("{:032x}", 912);
    invoke(
        &runtime,
        json!({"command":"run_targets","workspace":"acme","targets":["worker"],"request_id":second,"detach":true,"environment":{}}),
    );
    wait_execution(&runtime, &second, ready);
    client.answer(&form, "accept");
    let refused = client.result(id);
    assert_eq!(refused["error"]["code"], "inventory_changed", "{refused}");
    assert!(
        refused["error"]["context"]["message"]
            .as_str()
            .unwrap()
            .contains("running work differs"),
        "{refused}"
    );
    // The refusal names the current running work and retries exactly the
    // reviewed removal, which kept the workspace data.
    let context = &refused["error"]["context"];
    assert_eq!(
        context["executions"],
        json!([execution, second]),
        "{refused}"
    );
    assert_eq!(context["next_actions"][0]["tool"], "process_stop");
    assert_eq!(context["next_actions"][1]["tool"], "workspace_remove");
    assert_eq!(
        context["next_actions"][1]["arguments"]["keep"],
        json!(["data"]),
        "{refused}"
    );
    assert_execution_ready(&runtime, &execution);
    assert_execution_ready(&runtime, &second);

    let id = client.request("workspace_remove", json!({"workspace":"acme"}));
    let form = client.recv();
    assert_eq!(form["method"], "elicitation/create", "{form}");
    let review = form["params"]["message"].as_str().unwrap();
    assert!(
        review.contains("confirming stops the workspace's services and commands first"),
        "{review}"
    );
    assert!(birth_alive(&birth));
    client.answer(&form, "accept");
    let removed = client.result(id);
    assert_eq!(
        removed["data"]["operation"]["phase"], "succeeded",
        "{removed}"
    );
    assert_eq!(
        removed["data"]["outcomes"]["registration"], "closed",
        "{removed}"
    );
    assert_eq!(removed["data"]["outcomes"]["data"], "cleared", "{removed}");
    assert!(!birth_alive(&birth));
    assert!(!added.exists());
    assert!(runtime.manager.checkout.join("service.pid").exists());
    assert!(client.close().success());
}

#[test]
fn confirmed_removal_of_a_never_ready_service_stops_it_or_refuses_with_its_execution() {
    let runtime = Runtime::new(json!({"version":2,"services":{"worker":{"kind":"process",
            "command":["/bin/sh","-c","echo $$ > service.pid; exec /bin/sleep 300"],
            "ready":{"exec":{"command":["/usr/bin/false"]}}}}}));
    let execution = format!("{:032x}", 921);
    invoke(
        &runtime,
        json!({"command":"run_targets","workspace":"acme","targets":["worker"],"request_id":execution,"detach":true,"environment":{}}),
    );
    let waiting = wait_execution(&runtime, &execution, |value| {
        runtime.manager.checkout.join("service.pid").exists()
            && value["execution"]["phase"] == "waiting"
    });
    assert_eq!(waiting["instances"][0]["phase"], "starting", "{waiting}");
    let birth = service_birth(&runtime);
    let preview = runtime.call(&["workspace", "remove", "-w", "acme", "--dry-run"]);
    let data = Path::new(preview["workspace"]["data_path"].as_str().unwrap());
    let mut client = crate::workspaces::mcp::Client::start(
        &runtime.manager.root,
        &runtime.manager.project,
        json!({"elicitation":{"form":{}}}),
    );
    // Running work writes workspace data while the person reads the review:
    // the confirmation no longer matches it, so nothing is stopped or removed.
    let id = client.request("workspace_remove", json!({"workspace":"acme"}));
    let form = client.recv();
    assert_eq!(form["method"], "elicitation/create", "{form}");
    fs::write(data.join("written-during-review"), "acme").unwrap();
    let accepted = Instant::now();
    client.answer(&form, "accept");
    let refused = client.result(id);
    assert!(accepted.elapsed() < Duration::from_secs(10), "{refused}");
    let error = &refused["error"];
    assert_eq!(error["code"], "inventory_changed", "{refused}");
    assert_eq!(
        error["context"]["executions"],
        json!([execution]),
        "{refused}"
    );
    let next = &error["context"]["next_actions"];
    assert_eq!(next[0]["tool"], "process_stop", "{refused}");
    assert_eq!(
        next[0]["arguments"]["workspace"],
        preview["workspace"]["id"]
    );
    assert_eq!(next[1]["tool"], "workspace_remove", "{refused}");
    let still = invoke(
        &runtime,
        json!({"command":"execution","execution":execution}),
    );
    assert_eq!(still["execution"]["phase"], "waiting", "{still}");
    assert!(birth_alive(&birth));

    // A fresh review stops the work it lists and removes the workspace.
    let id = client.request("workspace_remove", json!({"workspace":"acme"}));
    let form = client.recv();
    assert_eq!(form["method"], "elicitation/create", "{form}");
    let accepted = Instant::now();
    client.answer(&form, "accept");
    let removed = client.result(id);
    assert!(accepted.elapsed() < Duration::from_secs(10), "{removed}");
    assert_eq!(
        removed["data"]["operation"]["phase"], "succeeded",
        "{removed}"
    );
    assert!(!data.join("written-during-review").exists());
    assert!(!birth_alive(&birth));
    assert!(client.close().success());
}

#[test]
fn confirmed_mcp_removal_stays_stable_when_stopping_work_archives_history() {
    let runtime = Runtime::new(json!({
        "version": 2,
        "commands": {
            "check": {
                "command": ["/bin/sh", "-c", "printf ok > \"$TMPDIR/item\""]
            }
        },
        "services": {
            "worker": {
                "kind": "process",
                "command": ["/bin/sh", "-c", "echo $$ > service.pid; exec /bin/sleep 300"],
                "ready": { "exec": { "command": ["/bin/sh", "-c", "test -s service.pid"] } }
            },
            "helper": {
                "kind": "process",
                "command": ["/bin/sh", "-c", "echo $$ > helper.pid; exec /bin/sleep 300"],
                "ready": { "exec": { "command": ["/bin/sh", "-c", "test -s helper.pid"] } }
            }
        }
    }));
    // Three finished commands plus two running services exceed RECENT (4), so
    // stopping the running services during workspace_remove archives the oldest
    // command into history before removal admission recomputes its inventory.
    for _ in 0..3 {
        let ran = runtime.call(&["process", "run", "-w", "acme", "check"]);
        assert_eq!(ran["execution"]["phase"], "succeeded", "{ran}");
    }
    for (index, target) in [(940_u32, "worker"), (941_u32, "helper")] {
        let request = format!("{index:032x}");
        invoke(
            &runtime,
            json!({"command":"run_targets","workspace":"acme","targets":[target],"request_id":request,"detach":true,"environment":{}}),
        );
        wait_execution(&runtime, &request, ready);
    }
    let birth = service_birth(&runtime);
    let mut client = crate::workspaces::mcp::Client::start(
        &runtime.manager.root,
        &runtime.manager.project,
        json!({"elicitation":{"form":{}}}),
    );
    let preview = client.call("workspace_remove_preview", json!({"workspace":"acme"}));
    assert_eq!(preview["ok"], true, "{preview}");
    assert_eq!(
        preview["data"]["removal"]["plan"]["targets"]["temporary"]["generations"], 5,
        "{preview}"
    );
    let id = client.request("workspace_remove", json!({"workspace":"acme"}));
    let form = client.recv();
    assert_eq!(form["method"], "elicitation/create", "{form}");
    client.answer(&form, "accept");
    let removed = client.result(id);
    assert_eq!(
        removed["data"]["operation"]["phase"], "succeeded",
        "{removed}"
    );
    assert_eq!(removed["data"]["outcomes"]["data"], "cleared", "{removed}");
    assert!(!birth_alive(&birth));
    assert!(client.close().success());
}

#[test]
fn two_detached_executions_share_initialization_and_last_owner_cleans_dependencies() {
    let runtime = Runtime::new(json!({"version":2,"services":{
        "database":{"kind":"process","command":["/bin/sleep","300"],"ready":{"exec":{"command":["/usr/bin/true"]}}},
        "web":{"kind":"process","command":["/bin/sleep","300"],"depends_on":{"setup":"completed"}},
        "unused":{"kind":"compose","files":["missing.yaml"]}
    },"commands":{"setup":{"command":["/bin/sh","-c","printf x >> init-count"],"depends_on":{"database":"ready"}}}}));
    let first = format!("{:032x}", 1);
    let second = format!("{:032x}", 2);
    for request in [&first, &second] {
        invoke(
            &runtime,
            json!({"command":"run_targets","workspace":"acme","targets":["web"],"request_id":request,"detach":true,"environment":{"USER":"acme"}}),
        );
        wait_execution(&runtime, request, ready);
    }
    assert_eq!(
        fs::read_to_string(runtime.manager.checkout.join("init-count")).unwrap(),
        "x"
    );
    let one = invoke(&runtime, json!({"command":"execution","execution":first}));
    let two = invoke(&runtime, json!({"command":"execution","execution":second}));
    assert_eq!(one["execution"]["roots"], two["execution"]["roots"]);
    let snapshot = committed_state(&runtime.manager.root);
    let expected =
        Sha256::digest(br#"{"USER":"acme"}"#)
            .iter()
            .fold(String::new(), |mut text, byte| {
                write!(text, "{byte:02x}").unwrap();
                text
            });
    for run in snapshot["runs"].as_object().unwrap().values() {
        assert_eq!(run["environment_digest"], expected);
        assert_eq!(run["environment_keys"], json!(["USER"]));
    }
    invoke(
        &runtime,
        json!({"command":"stop_execution","execution":first}),
    );
    wait_execution(&runtime, &first, |value| {
        value["execution"]["phase"] == "cancelled"
    });
    assert_execution_ready(&runtime, &second);
    invoke(
        &runtime,
        json!({"command":"stop_execution","execution":second}),
    );
    let stopped = wait_execution(&runtime, &second, |value| {
        value["execution"]["phase"] == "cancelled"
    });
    assert!(
        stopped["instances"]
            .as_array()
            .unwrap()
            .iter()
            .all(|instance| instance["phase"] == "stopped")
    );
    assert_eq!(
        fs::read_to_string(runtime.manager.checkout.join("sentinel")).unwrap(),
        "user changes"
    );
}

#[test]
fn callers_with_different_terminals_share_one_service() {
    let runtime = Runtime::new(json!({"version":2,"services":{
        "web":{"kind":"process","command":["/bin/sleep","300"]}
    }}));
    let terminal = [
        ("TERM", "xterm-256color"),
        ("COLORTERM", "truecolor"),
        ("TERM_PROGRAM", "acme-terminal"),
        ("FORCE_COLOR", "1"),
    ];
    let mut executions = Vec::new();
    for attached in [true, false] {
        let mut client = command(&runtime.manager.root);
        client.args(["process", "run", "web", "--workspace", "acme", "--detach"]);
        for (key, value) in terminal {
            if attached {
                client.env(key, value);
            } else {
                // An agent host without a terminal.
                client.env_remove(key);
            }
        }
        let output = client.output().unwrap();
        let result: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert!(output.status.success(), "{result}");
        let execution = result["data"]["execution"]["id"]
            .as_str()
            .unwrap_or_else(|| panic!("{result}"))
            .to_owned();
        wait_execution(&runtime, &execution, ready);
        executions.push(execution);
    }
    let second = wait_execution(&runtime, &executions[1], ready);
    assert!(
        second["instances"]
            .as_array()
            .unwrap()
            .iter()
            .any(|instance| instance["target"] == "web" && instance["reused"] == true),
        "{second}"
    );
    for execution in &executions {
        invoke(
            &runtime,
            json!({"command":"stop_execution","execution":execution}),
        );
        wait_execution(&runtime, execution, |value| {
            value["execution"]["phase"] == "cancelled"
        });
    }
}

#[test]
fn foreground_connection_loss_cancels_only_its_execution() {
    let runtime = Runtime::new(
        json!({"version":2,"services":{"worker":{"kind":"process","command":["/bin/sleep","300"]}}}),
    );
    let execution = format!("{:032x}", 3);
    let (response, owner) = raw_owner(
        &runtime.manager.root,
        &json!({"command":"run_targets","workspace":"acme","targets":["worker"],"request_id":execution,"detach":false,"environment":{}}),
    );
    assert!(response["code"].is_null(), "{response}");
    wait_execution(&runtime, &execution, ready);
    drop(owner);
    let ended = wait_execution(&runtime, &execution, |value| {
        value["execution"]["phase"] == "cancelled"
    });
    assert_eq!(ended["execution"]["reason"], "client_disconnected");
    assert_eq!(ended["instances"][0]["phase"], "stopped");
}

#[test]
fn retrying_foreground_admission_inspects_the_execution_without_taking_its_owner() {
    let runtime = Runtime::new(
        json!({"version":2,"services":{"worker":{"kind":"process","command":["/bin/sleep","300"]}}}),
    );
    let execution = format!("{:032x}", 1301);
    let action = json!({"command":"run_targets","workspace":"acme","targets":["worker"],"request_id":execution,"detach":false,"environment":{}});
    let (admitted, first) = raw_owner(&runtime.manager.root, &action);
    assert!(admitted["code"].is_null(), "{admitted}");
    wait_execution(&runtime, &execution, ready);
    let (retried, mut second) = raw_owner(&runtime.manager.root, &action);
    assert_eq!(retried["data"]["execution"]["id"], execution);
    assert_eq!(retried["data"]["owner_attached"], true);
    // The retry's connection is not an owner: the manager closes it, so it
    // reads EOF (Darwin then refuses timeout changes on it).
    let _ = second.set_read_timeout(Some(Duration::from_secs(5)));
    assert_eq!(std::io::Read::read(&mut second, &mut [0]).unwrap(), 0);
    drop(second);
    assert!(ready(&invoke(
        &runtime,
        json!({"command":"execution","execution":execution})
    )));
    drop(first);
    wait_execution(&runtime, &execution, |value| {
        value["execution"]["phase"] == "cancelled"
    });
}

#[test]
fn foreground_cli_runs_finite_roots_with_exact_output_and_exit_code() {
    let runtime = Runtime::new(
        json!({"version":2,"services":{"unused":{"kind":"process","command":["/bin/sh","-c","touch forbidden"]}},"commands":{"check":{"command":["/bin/sh","-c","printf 'literal output'; exit 37"]}}}),
    );
    let output = Command::new(env!("CARGO_BIN_EXE_hub"))
        .envs(scope_env(&runtime.manager.root))
        .args(project_args(&runtime.manager.root))
        .args(["process", "run", "check", "--workspace", "acme"])
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(37),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, b"literal output");
    assert!(!runtime.manager.checkout.join("forbidden").exists());
    let registry = committed_state(&runtime.manager.root);
    assert_eq!(
        registry["executions"]["instances"]
            .as_object()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn retained_logs_and_operations_are_readable_offline_without_relaunching_the_manager() {
    let mut runtime = Runtime::new(
        json!({"version":2,"commands":{"check":{"command":["/bin/sh","-c","printf 'saved output'"]}}}),
    );
    let completed = runtime.call(&["process", "run", "check", "--workspace", "acme"]);
    assert_eq!(completed["execution"]["phase"], "succeeded");
    assert!(completed["execution"].get("request_digest").is_none());
    let generation = completed["execution"]["roots"]["check"]
        .as_str()
        .unwrap()
        .to_owned();
    runtime.manager.stop();
    let journal = fs::read(runtime.manager.root.join("journal.jsonl")).unwrap();
    let logs = Command::new(env!("CARGO_BIN_EXE_hub"))
        .envs(scope_env(&runtime.manager.root))
        .args(project_args(&runtime.manager.root))
        .args(["process", "logs", "-w", "acme", "--operation", &generation])
        .output()
        .unwrap();
    assert!(
        logs.status.success(),
        "{}",
        String::from_utf8_lossy(&logs.stderr)
    );
    assert_eq!(logs.stdout, b"saved output");
    let operation = runtime.call(&[
        "operation",
        "show",
        completed["startup_operation_id"].as_str().unwrap(),
    ]);
    assert_eq!(operation["observation"], "offline");
    assert_eq!(operation["execution"]["phase"], "succeeded");
    assert!(
        !endpoints(&runtime.manager.root)
            .join("manager.sock")
            .exists()
    );
    assert!(
        !endpoints(&runtime.manager.root)
            .join("control.sock")
            .exists()
    );
    assert_eq!(
        fs::read(runtime.manager.root.join("journal.jsonl")).unwrap(),
        journal
    );
}

#[test]
fn exec_and_shell_are_portless_and_never_launch_recipe_services() {
    let runtime = Runtime::new(
        json!({"version":2,"services":{"unused":{"kind":"process","command":["/bin/sh","-c","touch forbidden"],"inherit_env":["ACME_UNUSED_INPUT_MUST_NOT_BE_REQUIRED"]}}}),
    );
    for (command, expected) in [
        (&["process", "exec"][..], "exec-output"),
        (&["shell"][..], "shell-output"),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_hub"))
            .envs(scope_env(&runtime.manager.root))
            .args(project_args(&runtime.manager.root))
            .args(command)
            .args([
                "--workspace",
                "acme",
                "--",
                "/bin/sh",
                "-c",
                &format!("test -n \"$HUB_EXECUTION_ID\"; printf {expected}"),
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(output.stdout, expected.as_bytes());
        assert!(!runtime.manager.checkout.join("forbidden").exists());
    }
}

#[test]
fn an_explicit_exec_borrow_keeps_the_original_service_alive_until_its_own_exit() {
    struct Client(Child);
    impl Drop for Client {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let runtime = Runtime::new(
        json!({"version":2,"services":{"api":{"kind":"process","command":[node(),"-e","require('net').createServer(()=>{}).listen(Number(process.argv[1]),'127.0.0.1')","${hub.ports.API_PORT}"],"ports":{"API_PORT":{"protocol":"tcp"}},"ready":{"tcp":{"port":"API_PORT"}}}}}),
    );
    let execution = format!("{:032x}", 4);
    invoke(
        &runtime,
        json!({"command":"run_targets","workspace":"acme","targets":["api"],"request_id":execution,"detach":true,"environment":{}}),
    );
    wait_execution(&runtime, &execution, ready);
    let mut borrower = Client(Command::new(env!("CARGO_BIN_EXE_hub")).envs(scope_env(&runtime.manager.root)).args(project_args(&runtime.manager.root)).args(["process", "exec", "--workspace", "acme", "--execution", &execution, "--", "/bin/sh", "-c", "printf '%s' \"$API_PORT\" > borrowed-port; while test ! -f release; do sleep 0.02; done"]).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap());
    let marker = runtime.manager.checkout.join("borrowed-port");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !marker.exists() {
        assert!(Instant::now() < deadline, "borrowed exec did not start");
        std::thread::sleep(Duration::from_millis(20));
    }
    let mut status = runtime.status();
    while !status["instances"]
        .as_array()
        .unwrap()
        .iter()
        .any(|instance| instance["target"] == "command" && instance["phase"] == "running")
    {
        assert!(
            Instant::now() < deadline,
            "borrower did not publish running: {status}"
        );
        std::thread::sleep(Duration::from_millis(20));
        status = runtime.status();
    }
    assert_eq!(
        fs::read_to_string(marker).unwrap(),
        status["runtime"]["ports"]["API_PORT"]["port"]
            .as_u64()
            .unwrap()
            .to_string()
    );
    invoke(
        &runtime,
        json!({"command":"stop_execution","execution":execution}),
    );
    wait_execution(&runtime, &execution, |value| {
        value["execution"]["phase"] == "cancelled"
    });
    assert_eq!(runtime.status()["state"], "running");
    fs::write(runtime.manager.checkout.join("release"), "release").unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = borrower.0.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        assert!(Instant::now() < deadline, "borrower did not finish cleanup");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(runtime.status()["state"], "stopped");
}

#[test]
fn manager_loss_settles_by_itself_and_never_replays_a_target() {
    let mut runtime = Runtime::new(
        json!({"version":2,"services":{"worker":{"kind":"process","command":["/bin/sh","-c","printf x >> start-count; exec /bin/sleep 300"]}}}),
    );
    let execution = format!("{:032x}", 5);
    invoke(
        &runtime,
        json!({"command":"run_targets","workspace":"acme","targets":["worker"],"request_id":execution,"detach":true,"environment":{}}),
    );
    let running = wait_execution(&runtime, &execution, ready);
    let generation = running["execution"]["roots"]["worker"]
        .as_str()
        .unwrap()
        .to_owned();
    // The worker outlives its manager. The next manager stops and settles it
    // without any recovery request.
    runtime.manager.kill();
    runtime.manager.start();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let result = invoke(
            &runtime,
            json!({"command":"execution","execution":execution}),
        );
        assert_ne!(
            result["execution"]["phase"], "recovery_required",
            "{result}"
        );
        if result["execution"]["phase"] == "cancelled" {
            assert_eq!(result["execution"]["reason"], "interrupted");
            assert_eq!(result["execution"]["failure"], Value::Null);
            assert_eq!(result["instances"][0]["phase"], "stopped");
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the next manager did not settle the execution: {result}"
        );
        std::thread::sleep(Duration::from_millis(30));
    }
    assert_eq!(runtime.status()["state"], "stopped");
    let operation = runtime.call(&["operation", "show", &generation]);
    assert_ne!(
        operation["operation"]["phase"], "recovery_required",
        "{operation}"
    );
    assert_eq!(
        fs::read_to_string(runtime.manager.checkout.join("start-count")).unwrap(),
        "x"
    );
}

#[test]
fn inspection_after_manager_loss_reports_settled_work_without_a_manager() {
    let mut runtime = Runtime::new(
        json!({"version":2,"services":{"worker":{"kind":"process","command":["/bin/sleep","300"]}}}),
    );
    let execution = format!("{:032x}", 6);
    invoke(
        &runtime,
        json!({"command":"run_targets","workspace":"acme","targets":["worker"],"request_id":execution,"detach":true,"environment":{}}),
    );
    wait_execution(&runtime, &execution, ready);
    runtime.manager.kill();
    // Losing the manager ends its guards' processes. Inspection, which never
    // starts a manager, observes their absence and reports nothing to recover.
    let deadline = Instant::now() + Duration::from_secs(20);
    let status = loop {
        let status = runtime.status();
        assert_eq!(status["observation"], "offline", "{status}");
        assert_ne!(status["state"], "recovery_required", "{status}");
        if status["state"] == "stopped" {
            break status;
        }
        assert_eq!(status["state"], "stopping", "{status}");
        assert!(
            Instant::now() < deadline,
            "processes outlived their lost manager: {status}"
        );
        std::thread::sleep(Duration::from_millis(30));
    };
    assert_eq!(status["reconciliation"], "pending");
    assert_eq!(status["executions"][0]["phase"], "cancelled", "{status}");
    assert_eq!(status["executions"][0]["reason"], "interrupted");
    assert_eq!(status["instances"][0]["phase"], "stopped");
    let listed = runtime.call(&["workspace", "list"]);
    assert_eq!(listed["workspaces"][0]["state"], "stopped", "{listed}");
}

/// Sends one of Hub's controls on the reserved endpoint: identity as the
/// `details` extension, retirement as the runtime's built-in, and Hub's other
/// actions as extensions carrying their fields. The reply is reduced to
/// `ok`, `data` and Hub's `error`.
fn control(runtime: &Runtime, request: u64, action: Value) -> Value {
    let Value::Object(mut fields) = action else {
        panic!("control fixture needs an object")
    };
    let name = fields
        .remove("command")
        .unwrap()
        .as_str()
        .unwrap()
        .to_owned();
    let retire = name == "retire_if_empty";
    let manager = retire.then(|| fields.remove("manager_id")).flatten();
    let reply = exchange(
        &endpoint(&runtime.manager.root, true),
        &json!({"control_version":1,"request_id":format!("{request:032x}"),
            "action":if name == "identity" { "details" } else { &name },
            "manager_id":manager,
            "arguments":if retire { Value::Null } else { Value::Object(fields) }}),
    );
    assert_eq!(reply["control_version"], 1);
    let (ok, data, error) = if retire && reply["data"]["retired"] == false {
        (false, Value::Null, json!({"code":"manager_busy"}))
    } else if retire && reply["data"]["retired"] == true {
        (true, json!({"shutdown":true}), Value::Null)
    } else if reply["code"].is_null() {
        (true, reply["data"].clone(), Value::Null)
    } else if reply["code"] == "product" {
        (false, Value::Null, reply["data"].clone())
    } else {
        (false, Value::Null, json!({"code":reply["code"]}))
    };
    json!({"manager_id":reply["manager_id"],"ok":ok,"data":data,"error":error})
}

#[test]
fn frozen_controls_survive_incompatible_ipc_and_preserve_other_execution_owners() {
    let runtime = Runtime::new(
        json!({"version":2,"services":{"worker":{"kind":"process","command":["/bin/sleep","300"]}}}),
    );
    let first = format!("{:032x}", 6);
    let second = format!("{:032x}", 7);
    for execution in [&first, &second] {
        invoke(
            &runtime,
            json!({"command":"run_targets","workspace":"acme","targets":["worker"],"request_id":execution,"detach":true,"environment":{}}),
        );
        wait_execution(&runtime, execution, ready);
    }
    let incompatible = raw_with(&runtime.manager.root, 999, &json!({"command":"list"}));
    assert_eq!(incompatible["code"], "incompatible");
    let identity = control(&runtime, 101, json!({"command":"identity"}));
    assert_eq!(identity["ok"], true);
    let manager = identity["manager_id"].as_str().unwrap();
    let page = control(
        &runtime,
        108,
        json!({"command":"blockers","limit":1,"cursor":null}),
    );
    assert_eq!(page["data"]["items"].as_array().unwrap().len(), 1);
    let cursor = page["data"]["continuation"].clone();
    assert!(cursor.is_object());
    let next = control(
        &runtime,
        109,
        json!({"command":"blockers","limit":1,"cursor":cursor}),
    );
    assert_eq!(next["ok"], true, "{next}");
    let stopped = control(
        &runtime,
        102,
        json!({"command":"stop_execution","execution":first,"manager_id":manager}),
    );
    assert_eq!(stopped["ok"], true);
    wait_execution(&runtime, &first, |value| {
        value["execution"]["phase"] == "cancelled"
    });
    let changed = control(
        &runtime,
        110,
        json!({"command":"blockers","limit":1,"cursor":cursor}),
    );
    assert_eq!(changed["error"]["code"], "stale_cursor");
    let retry = control(
        &runtime,
        102,
        json!({"command":"stop_execution","execution":first,"manager_id":manager}),
    );
    assert_eq!(
        retry["data"]["operation_id"],
        stopped["data"]["operation_id"]
    );
    assert_eq!(retry["data"]["blockers"], json!([]));
    let conflict = control(
        &runtime,
        102,
        json!({"command":"stop_execution","execution":second,"manager_id":manager}),
    );
    assert_eq!(conflict["error"]["code"], "request_conflict");
    assert_execution_ready(&runtime, &second);
    let busy = control(
        &runtime,
        103,
        json!({"command":"retire_if_empty","manager_id":manager}),
    );
    assert_eq!(busy["error"]["code"], "manager_busy");
    let stale = control(
        &runtime,
        104,
        json!({"command":"stop_execution","execution":second,"manager_id":format!("{:032x}",999)}),
    );
    assert_eq!(stale["error"]["code"], "stale_manager");
    control(
        &runtime,
        105,
        json!({"command":"stop_execution","execution":second,"manager_id":manager}),
    );
    wait_execution(&runtime, &second, |value| {
        value["execution"]["phase"] == "cancelled"
    });
    let ended = control(
        &runtime,
        106,
        json!({"command":"operation","operation":format!("{:032x}",105)}),
    );
    assert_eq!(ended["data"]["phase"], "succeeded");
    let retired = control(
        &runtime,
        107,
        json!({"command":"retire_if_empty","manager_id":manager}),
    );
    assert_eq!(retired["data"]["shutdown"], true, "{retired}");
}

#[test]
fn reserved_control_worker_stops_owned_work_while_ordinary_request_capacity_is_full() {
    let runtime = Runtime::new(
        json!({"version":2,"services":{"worker":{"kind":"process","command":["/bin/sleep","300"]}}}),
    );
    let execution = format!("{:032x}", 1401);
    invoke(
        &runtime,
        json!({"command":"run_targets","workspace":"acme","targets":["worker"],"request_id":execution,"detach":true,"environment":{}}),
    );
    wait_execution(&runtime, &execution, ready);
    let streams: Vec<_> = (0..24)
        .map(|_| {
            UnixStream::connect(endpoints(&runtime.manager.root).join("manager.sock")).unwrap()
        })
        .collect();
    let deadline = Instant::now() + Duration::from_secs(2);
    let identity = loop {
        let identity = control(&runtime, 1402, json!({"command":"identity"}));
        if identity["data"]["active_requests"].as_u64().unwrap() >= 25 {
            break identity;
        }
        assert!(
            Instant::now() < deadline,
            "ordinary queue did not fill: {identity}"
        );
        std::thread::yield_now();
    };
    let stopped = control(
        &runtime,
        1403,
        json!({"command":"stop_execution","execution":execution,"manager_id":identity["manager_id"]}),
    );
    assert_eq!(stopped["ok"], true, "{stopped}");
    loop {
        let result = control(
            &runtime,
            1404,
            json!({"command":"operation","operation":format!("{:032x}",1403)}),
        );
        if result["data"]["phase"] == "succeeded" {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "reserved stop did not settle before ordinary timeouts: {result}"
        );
        std::thread::yield_now();
    }
    drop(streams);
    wait_execution(&runtime, &execution, |value| {
        value["execution"]["phase"] == "cancelled"
    });
}

fn assert_execution_ready(runtime: &Runtime, execution: &str) {
    assert!(ready(&invoke(
        runtime,
        json!({"command":"execution","execution":execution})
    )));
}
