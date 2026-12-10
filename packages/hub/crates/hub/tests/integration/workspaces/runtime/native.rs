//! Native guard, descendant, readiness and resource-receipt acceptance.

use super::*;

/// Sends an ordinary mutating command, `stop`, until the workspace settles:
/// each such command retries blocked cleanup.
pub(super) fn settle_by_command(runtime: &Runtime, selector: &str, limit: Duration) -> Value {
    let deadline = Instant::now() + limit;
    loop {
        let status = runtime.call(&["workspace", "show", "-w", selector]);
        if status["state"] == "stopped" {
            return status;
        }
        assert!(
            Instant::now() < deadline,
            "blocked cleanup did not settle after its blocker was removed: {status}"
        );
        // A blocked stop may refuse; the command still retries settlement.
        let _ = command(&runtime.manager.root)
            .args(["process", "stop", "-w", selector])
            .output()
            .unwrap();
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Releases the fixture's escaped loop even when an assertion fails first.
pub(super) struct Release(pub(super) PathBuf);
impl Drop for Release {
    fn drop(&mut self) {
        let _ = fs::write(&self.0, "release");
    }
}

/// A detached process stays alive until the test observes recovery and releases it.
pub(super) fn held_escape() -> Value {
    json!([
        node(),
        "-e",
        r"
        require('node:child_process').spawn(process.execPath, ['-e', `
            const fs = require('node:fs');
            const tmp = 'escaped-pid.' + process.pid + '.tmp';
            fs.writeFileSync(tmp, String(process.pid));
            fs.renameSync(tmp, 'escaped-pid');
            setInterval(() => {
                if (fs.existsSync('release')) process.exit(0);
            }, 50);
            setTimeout(() => process.exit(1), 30000);
        `], { detached: true, stdio: 'ignore' });
        setInterval(() => {}, 1000);
    "
    ])
}

/// Waits for the detached fixture to publish its PID file atomically.
pub(super) fn read_escaped_pid(checkout: &Path) -> i32 {
    let path = checkout.join("escaped-pid");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(text) = fs::read_to_string(&path)
            && let Ok(pid) = text.trim().parse::<i32>()
        {
            return pid;
        }
        assert!(
            Instant::now() < deadline,
            "the escaped fixture did not write {}",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

pub(super) fn alive(pid: i32) -> bool {
    nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_ok()
}

#[test]
fn escaped_births_settle_automatically_after_their_exit() {
    let runtime = Runtime::migrated(json!({"version":1,"services":{
        "worker":{"kind":"process","lifecycle":"job","process_groups":"strict","command":held_escape()}
    }}));
    let release = Release(runtime.manager.checkout.join("release"));
    let admitted = runtime.begin();
    runtime.wait(|status| {
        status["instances"][0]["failure"]
            .as_str()
            .is_some_and(|failure| failure.contains("process_escaped"))
    });
    let pid = read_escaped_pid(&runtime.manager.checkout);
    // Exit the escaped process and observe only. The manager must start
    // reconciliation without a new mutating request.
    drop(release);
    let deadline = Instant::now() + Duration::from_secs(10);
    while alive(pid) {
        assert!(
            Instant::now() < deadline,
            "the escaped fixture did not exit"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let stopped = runtime.wait(|status| status["state"] == "stopped");
    assert_eq!(stopped["executions"][0]["phase"], "failed", "{stopped}");
    assert_eq!(
        runtime.saved_node(&admitted, "worker")["cleanup_errors"],
        json!([])
    );
}

#[test]
fn a_named_command_follows_descendants_across_process_groups() {
    let runtime = Runtime::new(json!({"version":2,"commands":{
        "build":{"command":[node(),"-e",r#"
            const { spawn } = require('node:child_process');
            const task = spawn(process.execPath, ['-e', `
                const { spawn } = require('node:child_process');
                setTimeout(() => {
                    const child = spawn(process.execPath, ['-e',
                        "setTimeout(() => require('node:fs').writeFileSync('finished', 'yes'), 500)"
                    ], { detached: true, stdio: 'ignore' });
                    child.unref();
                }, 150);
                setTimeout(() => {}, 400);
            `], { detached: true, stdio: 'ignore' });
            task.unref();
            setTimeout(() => {}, 450);
        "#]}
    }}));
    let output = runtime.call(&["process", "run", "build", "-w", "acme"]);
    let run = runtime.saved_node(&output, "build");
    assert_eq!(run["services"]["build"]["report"]["exit_code"], 0, "{run}");
    assert_eq!(run["services"]["build"]["report"]["cleaned"], true, "{run}");
    assert_eq!(
        fs::read_to_string(runtime.manager.checkout.join("finished")).unwrap(),
        "yes"
    );
}

fn start_delegated_docker_fixture() -> (Runtime, u16, Value) {
    let runtime = Runtime::new(json!({"version":2,"services":{
        "stack":{"kind":"process","docker_context":"fixture","process_groups":"follow",
            "command":[node(),"-e",r"
                const child = require('node:child_process').spawn(process.execPath, ['-e', `
                    const fs = require('node:fs');
                    const http = require('node:http');
                    let remaining = 2;
                    for (const key of ['STACK_PORT', 'NATIVE_PORT']) {
                        const port = Number(process.env[key]);
                        const host = key === 'STACK_PORT' ? '127.0.0.1' : '::1';
                        const server = http.createServer((req, res) => res.end('healthy'))
                            .listen(port, host, () => {
                                if (--remaining === 0) fs.writeFileSync('stack-port', process.env.STACK_PORT);
                            });
                        if (key === 'STACK_PORT') {
                            const check = setInterval(() => {
                                if (!fs.existsSync('replace-listener')) return;
                                clearInterval(check);
                                server.close(() => {
                                    http.createServer((req, res) => res.end('replacement'))
                                        .listen(port, host, () => fs.writeFileSync('listener-replaced', ''));
                                });
                                server.closeAllConnections();
                            }, 25);
                        }
                    }
                `], {detached: true, stdio: 'ignore'});
                require('node:fs').writeFileSync('stack-child', String(child.pid));
                setInterval(() => {}, 1000);
            "],
            "ports":{
                "STACK_PORT":{"protocol":"tcp","listener":{"docker":{"label":"example.project=fixture"}}},
                "NATIVE_PORT":{"protocol":"tcp"}
            },
            "route":{"port":"STACK_PORT"},
            "ready":{"http":{"url":"http://127.0.0.1:${hub.ports.STACK_PORT}/health"},"timeout_ms":12000}
        },
        "client":{"kind":"process","depends_on":{"stack":"ready"},
            "command":[node(),"-e","require('node:fs').writeFileSync('client-port',process.env.STACK_PORT);setInterval(()=>{},1000)"]}
    }, "hooks": {
        "before_launch":[{"id":"launch","target":"stack","action":"command",
            "command":["/bin/sh","-c","echo launch >> stack-events"]}],
        "after_stop":[{"id":"stop","target":"stack","action":"command",
            "command":["/bin/sh","-c","echo stop >> stack-events"]}]
    }}));
    super::targets::approve_command_hooks(&runtime);
    let gateway = port();
    runtime.call(&[
        "process",
        "gateway",
        "enable",
        "--port",
        &gateway.to_string(),
    ]);
    let checkout = &runtime.manager.checkout;
    let shim = checkout.join("docker");
    fs::write(&shim, r#"#!/bin/sh
case "$1 $2 $3 $4" in
 'context inspect fixture ') printf '[{"Endpoints":{"docker":{"Host":"unix:///fixture"}}}]' ;;
 '--host unix:///fixture info --format') printf '"fixture-engine"' ;;
 '--host unix:///fixture container ls')
   test "$8" = label=example.project=fixture || exit 9
   printf '%064d\n' 1 ;;
 '--host unix:///fixture container inspect')
   if test -f miss-inspection; then
     if test -f missed-inspection; then
       touch retried-inspection
     else
       rm -f inspected
       touch missed-inspection
     fi
     exit 1
   fi
   port=$(cat stack-port) || exit 1
   if test -f permit; then label=fixture; else label=foreign; fi
   printf '{"labels":{"example.project":"%s"},"running":true,"paused":false,"ports":{"8000/tcp":[{"HostIp":"0.0.0.0","HostPort":"%s"}]}}\n' "$label" "$port"
   touch inspected ;;
 *) exit 9 ;;
esac
"#).unwrap();
    fs::set_permissions(&shim, fs::Permissions::from_mode(0o700)).unwrap();
    let path = format!("{}:{}", checkout.display(), std::env::var("PATH").unwrap());
    let started = runtime.admit(
        "acme",
        &["client".into()],
        false,
        &std::collections::BTreeMap::from([("PATH".into(), path)]),
    );
    runtime.wait(|_| checkout.join("inspected").exists());
    (runtime, gateway, started)
}

fn wait_for_delegated_route(runtime: &Runtime, host: &str, state: &str) {
    // Suspension closes in-flight sockets. Observe the route transition first
    // so the next HTTP request begins against the state it asserts.
    runtime.wait(|_| {
        runtime.call(&["process", "url", "-w", "acme"])["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["route"]["host"] == host && item["route"]["state"] == state)
    });
}

fn assert_delegated_route_tracks_ownership(runtime: &Runtime, gateway: u16, host: &str) {
    let checkout = &runtime.manager.checkout;
    assert_eq!(
        super::routing::request(gateway, host, "/health").text(),
        "healthy"
    );
    fs::write(checkout.join("miss-inspection"), "").unwrap();
    // Starting the retry proves the observer consumed the failed sample.
    // Keep the fault armed through the request so recovery cannot mask a 503.
    runtime.wait(|_| checkout.join("retried-inspection").exists());
    fs::write(checkout.join("replace-listener"), "").unwrap();
    runtime.wait(|_| checkout.join("listener-replaced").exists());
    let listener = fs::read_to_string(checkout.join("stack-port"))
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(
        super::routing::request(listener, "127.0.0.1", "/health").text(),
        "replacement"
    );
    assert_eq!(
        super::routing::request(gateway, host, "/health").status,
        503,
        "the route must wait for a fresh Docker inspection"
    );
    fs::remove_file(checkout.join("replace-listener")).unwrap();
    fs::remove_file(checkout.join("miss-inspection")).unwrap();
    wait_for_delegated_route(runtime, host, "published");
    let recovered = super::routing::request(gateway, host, "/health");
    assert_eq!(recovered.status, 200);
    assert_eq!(recovered.text(), "replacement");
    assert!(checkout.join("inspected").exists());

    fs::remove_file(checkout.join("permit")).unwrap();
    wait_for_delegated_route(runtime, host, "suspended");
    assert_eq!(
        super::routing::request(gateway, host, "/health").status,
        503
    );
    fs::write(checkout.join("permit"), "").unwrap();
    wait_for_delegated_route(runtime, host, "published");
    assert_eq!(
        super::routing::request(gateway, host, "/health").status,
        200
    );
}

#[test]
fn delegated_docker_listeners_gate_dependencies_and_follow_native_children() {
    let (runtime, gateway, started) = start_delegated_docker_fixture();
    let checkout = &runtime.manager.checkout;
    assert!(!checkout.join("client-port").exists());
    fs::write(checkout.join("permit"), "").unwrap();
    let settled = runtime.settled(started);
    assert_eq!(settled["operation"]["phase"], "succeeded", "{settled}");
    runtime.wait(|_| checkout.join("client-port").exists());
    let urls = runtime.call(&["process", "url", "-w", "acme"]);
    let status = runtime.status();
    for (name, family, evidence) in [
        ("STACK_PORT", "127.0.0.1", "verified_wildcard"),
        ("NATIVE_PORT", "[::1]", "verified_ipv6"),
    ] {
        let port = status["runtime"]["ports"][name]["port"].as_u64().unwrap();
        assert_eq!(status["runtime"]["endpoints"][name], evidence, "{status}");
        assert!(
            urls["items"].as_array().unwrap().iter().any(|item| {
                item["name"] == name && item["endpoint"] == format!("{family}:{port}")
            }),
            "{urls}"
        );
    }
    assert_eq!(
        fs::read_to_string(checkout.join("client-port")).unwrap(),
        fs::read_to_string(checkout.join("stack-port")).unwrap()
    );
    let pid: i32 = fs::read_to_string(checkout.join("stack-child"))
        .unwrap()
        .parse()
        .unwrap();
    assert!(alive(pid));
    let route = urls["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["kind"] == "route")
        .unwrap();
    let host = route["route"]["host"].as_str().unwrap();
    assert_delegated_route_tracks_ownership(&runtime, gateway, host);

    let execution = settled["execution"]["id"].as_str().unwrap();
    let client = runtime.saved_node(&settled, "client");
    let client_guard = &client["services"]["client"]["guard"];
    let original_stack = runtime.saved_node(&settled, "stack");
    let restart = [
        "process",
        "restart",
        "-w",
        "acme",
        "--execution",
        execution,
        "--target",
        "stack",
        "--request-id",
        "00000000000000000000000000000001",
        "--timeout-ms",
        "15000",
    ];
    let restarted = runtime.call(&restart);
    assert_eq!(restarted["operation"]["phase"], "succeeded", "{restarted}");
    assert_eq!(runtime.call(&restart)["operation"], restarted["operation"]);
    let new_stack = runtime.saved_node(&settled, "stack");
    assert_eq!(new_stack["ports"], original_stack["ports"]);
    assert_ne!(
        new_stack["services"]["stack"]["guard"],
        original_stack["services"]["stack"]["guard"]
    );
    assert_eq!(
        &runtime.saved_node(&settled, "client")["services"]["client"]["guard"],
        client_guard
    );
    assert_eq!(
        fs::read_to_string(checkout.join("stack-events")).unwrap(),
        "launch\nstop\nlaunch\n"
    );
    assert!(!alive(pid));
    assert_eq!(
        super::routing::request(gateway, host, "/health").text(),
        "healthy"
    );
    let pid: i32 = fs::read_to_string(checkout.join("stack-child"))
        .unwrap()
        .parse()
        .unwrap();
    assert!(alive(pid));
    runtime.call(&["process", "stop", "-w", "acme"]);
    runtime.wait(|status| status["state"] == "stopped");
    assert!(!alive(pid));
    assert_eq!(
        fs::read_to_string(checkout.join("stack-events")).unwrap(),
        "launch\nstop\nlaunch\nstop\n"
    );
}

#[test]
fn a_named_command_following_groups_applies_its_deadline_after_the_parent_exits() {
    let runtime = Runtime::new(json!({"version":2,"commands":{
        "build":{"process_groups":"follow","timeout_ms":2000,"command":[node(),"-e",r#"
            const task = require('node:child_process').spawn(process.execPath, ['-e',
                "setInterval(() => { if (require('node:fs').existsSync('release')) process.exit(0); }, 50)"
            ], { detached: true, stdio: 'ignore' });
            task.unref();
            require('node:fs').writeFileSync('task-pid', String(task.pid));
            setTimeout(() => {}, 450);
        "#]}
    }}));
    let _release = Release(runtime.manager.checkout.join("release"));
    let output = runtime.settled(runtime.admit(
        "acme",
        &["build".into()],
        false,
        &std::collections::BTreeMap::new(),
    ));
    let run = runtime.saved_node(&output, "build");
    let report = &run["services"]["build"]["report"];
    assert_eq!(report["exit_code"], 0, "{run}");
    assert_eq!(report["cleaned"], true, "{run}");
    assert_eq!(run["failure_code"], "job_timeout", "{run}");
    let pid = fs::read_to_string(runtime.manager.checkout.join("task-pid"))
        .unwrap()
        .parse()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while alive(pid) {
        assert!(
            Instant::now() < deadline,
            "the timed-out descendant did not exit"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn refused_retirement_preserves_running_services_and_names_the_workspace() {
    let runtime = Runtime::migrated(json!({"version":1,"services":{
        "worker":{"kind":"process","command":["/bin/sleep","300"]}
    }}));
    let started = runtime.start();
    assert_eq!(started["operation"]["phase"], "succeeded");
    let output = command(&runtime.manager.root)
        .args(["manager", "stop"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["error"]["code"], "manager_busy", "{result}");
    let message = result["error"]["context"]["message"].as_str().unwrap();
    assert!(message.contains("project#acme"), "{message}");
    assert!(
        message.contains("hub process stop -w WORKSPACE"),
        "{message}"
    );
    assert_eq!(runtime.status()["state"], "running");
    assert_eq!(runtime.stop()["state"], "stopped");
}

#[test]
fn settlement_by_the_next_manager_preserves_a_failed_start() {
    let mut runtime = Runtime::migrated(json!({"version":1,"services":{
        "job":{"kind":"process","lifecycle":"job","command":["/bin/sh","-c","exit 23"]}
    }}));
    let failed = runtime.start();
    assert_eq!(failed["operation"]["phase"], "failed", "{failed}");
    let operation = failed["operation"]["id"].as_str().unwrap().to_owned();
    runtime.wait(|status| status["state"] == "stopped");
    runtime.manager.kill();
    runtime.manager.start();
    // The next owner's settlement never rewrites an observed failure as an
    // interruption, and its cleanup stays complete.
    let settled = runtime.wait(|s| s["state"] == "stopped" && s["reconciliation"].is_null());
    assert_eq!(settled["executions"][0]["phase"], "failed", "{settled}");
    assert_ne!(
        settled["executions"][0]["reason"], "interrupted",
        "{settled}"
    );
    assert_eq!(
        runtime.call(&["operation", "show", &operation])["operation"]["phase"],
        "failed"
    );
    assert_eq!(
        runtime.saved_node(&failed, "job")["cleanup_errors"],
        json!([])
    );
}

#[test]
fn http_readiness_checks_listener_ownership_and_detects_post_start_failure() {
    let port = port();
    let script = format!(
        "require('http').createServer((q,s)=>s.end('ready')).listen({port},'127.0.0.1'); setTimeout(()=>{{}},100000);"
    );
    let runtime = Runtime::migrated(
        json!({"version":1,"services":{"web":{"kind":"process","command":[node(),"-e",script],"ready":{"http":{"url":format!("http://127.0.0.1:{port}/health")},"timeout_ms":5000}}}}),
    );
    let result = runtime.start();
    assert_eq!(result["operation"]["phase"], "succeeded", "{result}");
    let app = runtime.status()["runtime"]["services"]["web"]["report"]["application"].clone();
    cleanup_native(&app);
    let failed =
        runtime.wait(|s| s["state"] == "stopped" && s["executions"][0]["phase"] == "failed");
    assert!(
        matches!(
            failed["executions"][0]["failure"].as_str(),
            Some("web: service_exited" | "web: readiness_failed")
        ),
        "{failed}"
    );
    assert_eq!(runtime.stop()["state"], "stopped");
}

#[test]
fn sustained_http_readiness_loss_degrades_and_recovers_the_same_generation() {
    let port = port();
    // The server answers 503 while the `ready` file is missing, as a dev
    // server does while rebuilding, without closing its listener.
    let script = format!(
        "const fs=require('fs');fs.writeFileSync('ready','');require('http').createServer((q,s)=>{{s.statusCode=fs.existsSync('ready')?200:503;s.end();}}).listen({port},'127.0.0.1');"
    );
    let runtime = Runtime::migrated(
        json!({"version":1,"services":{"web":{"kind":"process","command":[node(),"-e",script],"ready":{"http":{"url":format!("http://127.0.0.1:{port}/health")},"timeout_ms":1000}}}}),
    );
    let started = runtime.start();
    assert_eq!(started["operation"]["phase"], "succeeded", "{started}");
    let phase = |status: &Value| status["instances"][0]["phase"].clone();
    let before = runtime.status();
    fs::remove_file(runtime.manager.checkout.join("ready")).unwrap();
    let degraded = runtime.wait(|s| phase(s) == "degraded");
    assert!(degraded["executions"][0]["failure"].is_null(), "{degraded}");
    assert_eq!(degraded["instances"][0]["id"], before["instances"][0]["id"]);
    // Stays degraded across several backed-off checks without failing.
    std::thread::sleep(Duration::from_secs(3));
    let still = runtime.status();
    assert_eq!(phase(&still), "degraded", "{still}");
    assert!(still["executions"][0]["failure"].is_null(), "{still}");
    fs::write(runtime.manager.checkout.join("ready"), "").unwrap();
    // The execution follows its instance on the next scheduling pass.
    let recovered =
        runtime.wait(|s| phase(s) == "ready" && s["executions"][0]["phase"] == "running");
    assert_eq!(
        recovered["instances"][0]["id"],
        before["instances"][0]["id"]
    );
    assert!(
        recovered["executions"][0]["failure"].is_null(),
        "{recovered}"
    );
    assert_eq!(runtime.stop()["state"], "stopped");
}

#[test]
fn a_foreign_healthy_listener_cannot_satisfy_readiness_or_be_signaled() {
    let mut foreign = crate::owned_child::OwnedChild(
        Command::new(node())
            .args(["-e", "const s=require('http').createServer((q,r)=>r.end('healthy'));s.listen(0,'127.0.0.1',()=>console.log(s.address().port));"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut line = String::new();
    BufReader::new(foreign.0.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let port: u16 = line.trim().parse().unwrap();
    let mut service = worker();
    service["ready"] = json!({"http":{"url":format!("http://127.0.0.1:{port}/")},"timeout_ms":300});
    let runtime = Runtime::migrated(json!({"version":1,"services":{"web":service}}));
    let result = runtime.start();
    let alive = foreign.0.try_wait().unwrap().is_none();
    foreign.0.kill().unwrap();
    foreign.0.wait().unwrap();
    assert_eq!(result["operation"]["phase"], "failed", "{result}");
    assert!(alive);
}

#[test]
fn cancellation_force_stop_and_parent_exit_cover_descendants() {
    let runtime = Runtime::migrated(
        json!({"version":1,"services":{"wrapper":{"kind":"process","command":[node(),"-e","const c=require('child_process').spawn(process.execPath,['-e','process.on(\"SIGTERM\",()=>{});setInterval(()=>{},1000)'],{stdio:'inherit'});require('fs').writeFileSync('child-pid',String(c.pid));setTimeout(()=>process.exit(0),400);"]}}}),
    );
    assert_eq!(runtime.start()["operation"]["phase"], "succeeded");
    let stopped =
        runtime.wait(|s| s["state"] == "stopped" && s["executions"][0]["phase"] == "failed");
    assert_eq!(stopped["executions"][0]["phase"], "failed");
    assert!(
        stopped["executions"][0]["failure"]
            .as_str()
            .unwrap()
            .contains("service_exited")
    );
    let pid: i32 = fs::read_to_string(runtime.manager.checkout.join("child-pid"))
        .unwrap()
        .parse()
        .unwrap();
    assert!(
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_err(),
        "descendant outlived cleanup"
    );
    assert_eq!(runtime.stop()["state"], "stopped");
    let pending = Runtime::migrated(
        json!({"version":1,"services":{"job":{"kind":"process","lifecycle":"job","command":["/bin/sleep","30"]}}}),
    );
    let accepted = pending.begin();
    let operation = accepted["operation"]["id"].as_str().unwrap();
    let generation = accepted["operation"]["generation_id"].as_str().unwrap();
    pending.call(&["operation", "cancel", operation, "--generation", generation]);
    pending.wait(|s| s["state"] == "stopped");
    assert_eq!(
        pending.settled(accepted.clone())["operation"]["phase"],
        "cancelled"
    );
}

#[test]
fn stop_during_startup_settles_both_operations_before_manager_shutdown() {
    let runtime = Runtime::migrated(
        json!({"version":1,"services":{"job":{"kind":"process","lifecycle":"job","command":["/bin/sleep","30"]}}}),
    );
    let start = runtime.begin();
    runtime.wait(|s| s["runtime"]["services"]["job"]["report"]["application"].is_object());
    let stop = runtime.call(&["process", "stop", "-w", "acme"]);
    runtime.wait(|s| s["state"] == "stopped");
    assert_eq!(
        runtime.call(&[
            "operation",
            "show",
            start["operation"]["id"].as_str().unwrap()
        ])["operation"]["phase"],
        "cancelled"
    );
    assert_eq!(
        runtime.call(&[
            "operation",
            "show",
            stop["operation"]["id"].as_str().unwrap()
        ])["operation"]["phase"],
        "succeeded"
    );
    assert_eq!(runtime.call(&["manager", "stop"])["shutdown"], true);
}

#[test]
fn noisy_binary_output_rotates_without_blocking_jobs() {
    let runtime = Runtime::migrated(
        json!({"version":1,"services":{"output":{"kind":"process","lifecycle":"job","command":[node(),"-e","const b=Buffer.alloc(1024*1024,255);for(let i=0;i<34;i++){process.stdout.write(b);process.stderr.write(b)}"]}}}),
    );
    let completed = runtime.start();
    assert_eq!(completed["operation"]["phase"], "succeeded");
    let saved = runtime.saved_node(&completed, "output");
    let directory = PathBuf::from(saved["plan_path"].as_str().unwrap())
        .parent()
        .unwrap()
        .join("output");
    for stream in ["stdout", "stderr"] {
        for suffix in [".log", ".log.1", ".log.2"] {
            let file = directory.join(format!("{stream}{suffix}"));
            assert!(file.metadata().unwrap().len() <= 10 * 1024 * 1024);
        }
        let log = runtime.call(&[
            "process",
            "logs",
            "-w",
            "acme",
            "--service",
            "output",
            "--stream",
            stream,
        ]);
        assert!(log["next_cursor"].is_string());
        assert!(log["bytes"].as_str().unwrap().len() <= 65536_usize.div_ceil(3) * 4);
    }
}

#[test]
fn a_detached_descendant_is_reported_as_incomplete_cleanup() {
    let runtime = Runtime::migrated(json!({"version":1,"services":{"escape":{
        "kind":"process","process_groups":"strict","command":held_escape()
    }}}));
    let _release = Release(runtime.manager.checkout.join("release"));
    let admitted = runtime.begin();
    let final_state = runtime.wait(|s| s["state"] == "recovery_required");
    let run = runtime.saved_node(&admitted, "escape");
    let report = &run["services"]["escape"]["report"];
    assert_eq!(report["cleaned"], false, "{run}");
    assert!(
        report["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|issue| issue == "process_escaped"),
        "{final_state}"
    );
    let pid = read_escaped_pid(&runtime.manager.checkout);
    assert!(alive(pid), "the escaped process must still be running");
}

#[test]
fn setup_job_timeout_exec_probe_timeout_and_repeatability_are_visible() {
    let timeout = Runtime::migrated(
        json!({"version":1,"services":{"setup":{"kind":"process","lifecycle":"job","timeout_ms":150,"command":["/bin/sleep","30"]}}}),
    );
    let result = timeout.start();
    assert_eq!(result["operation"]["phase"], "failed", "{result}");
    assert!(
        result["execution"]["failure"]
            .as_str()
            .unwrap()
            .contains("job_timeout")
    );
    let probe = Runtime::migrated(
        json!({"version":1,"services":{"service":{"kind":"process","command":["/bin/sleep","30"],"ready":{"exec":{"command":["/bin/sleep","30"]},"timeout_ms":5000}}}}),
    );
    let result = probe.start();
    assert_eq!(result["operation"]["phase"], "failed", "{result}");
    assert!(
        result["execution"]["failure"]
            .as_str()
            .unwrap()
            .contains("probe_timeout")
    );
}

#[test]
fn changed_inputs_require_stop_and_request_types_cannot_alias_each_other() {
    let runtime = Runtime::migrated(json!({"version":1,"services":{"worker":worker()}}));
    runtime.start();
    let registration = runtime.status()["operation_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let output = command(&runtime.manager.root)
        .args([
            "process",
            "run",
            "worker",
            "--workspace",
            "acme",
            "--detach",
            "--request-id",
            &registration,
        ])
        .output()
        .unwrap();
    let refused: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(refused["error"]["code"], "request_conflict");
    let changed =
        json!({"version":2,"env":{"NEW_VALUE":"explicit"},"services":{"worker":worker()}});
    fs::write(
        runtime.manager.checkout.join("hub.yml"),
        changed.to_string(),
    )
    .unwrap();
    let output = command(&runtime.manager.root)
        .args([
            "process",
            "run",
            "worker",
            "--workspace",
            "acme",
            "--detach",
        ])
        .output()
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap()["error"]["code"],
        "service_conflict"
    );
    let stopped = runtime.call(&["process", "stop", "-w", "acme"]);
    let stop_id = stopped["operation"]["id"].as_str().unwrap();
    assert_eq!(runtime.status()["state"], "stopped");
    let output = command(&runtime.manager.root)
        .args([
            "process",
            "run",
            "worker",
            "--workspace",
            "acme",
            "--detach",
            "--request-id",
            stop_id,
        ])
        .output()
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap()["error"]["code"],
        "request_conflict"
    );
    assert_eq!(runtime.start()["operation"]["phase"], "succeeded");
    assert_eq!(runtime.stop()["state"], "stopped");
}

#[test]
fn an_unacknowledged_guard_never_executes_project_code() {
    use std::os::unix::{fs::DirBuilderExt, process::CommandExt};
    let runtime = Runtime::migrated(
        json!({"version":1,"services":{"setup":{"kind":"process","lifecycle":"job","command":["/bin/sh","-c","echo run >> executions"]}}}),
    );
    let started = runtime.start();
    assert_eq!(started["operation"]["phase"], "succeeded");
    let run = runtime.saved_node(&started, "setup");
    let plan = PathBuf::from(run["plan_path"].as_str().unwrap());
    let directory = plan.parent().unwrap();
    let backup = directory.with_extension("saved-fixture");
    let bytes = fs::read(&plan).unwrap();
    let document: Value = serde_json::from_slice(&bytes).unwrap();
    let alias = Path::new(
        document["services"]["setup"]["command"]["environment"]["TMPDIR"]
            .as_str()
            .unwrap(),
    );
    let alias_parent = alias.parent().unwrap();
    assert_eq!(alias_parent.parent(), Some(Path::new("/private/tmp")));
    let cleanup_deadline = Instant::now() + Duration::from_secs(3);
    while alias_parent.exists() {
        assert!(
            Instant::now() < cleanup_deadline,
            "old link was not retired"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    // The generation's own stored receipt, in its frozen form.
    let mut receipt: Value =
        serde_json::from_slice(&fs::read(directory.join("owner.json")).unwrap()).unwrap();
    fs::rename(directory, &backup).unwrap();
    fs::create_dir(directory).unwrap();
    fs::set_permissions(directory, fs::Permissions::from_mode(0o700)).unwrap();
    fs::create_dir(directory.join("setup")).unwrap();
    fs::set_permissions(directory.join("setup"), fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(&plan, &bytes).unwrap();
    fs::set_permissions(&plan, fs::Permissions::from_mode(0o600)).unwrap();
    // Receipts name folders by path; the recreated ones are at the same paths.
    let bind = |path: &Path| json!({ "path": path });
    receipt["directory"] = bind(directory);
    receipt["services"]["setup"] = bind(&directory.join("setup"));
    fs::create_dir(directory.join(".tmp")).unwrap();
    fs::set_permissions(directory.join(".tmp"), fs::Permissions::from_mode(0o700)).unwrap();
    receipt["paths"]["tmp"] = bind(&directory.join(".tmp"));
    let marker = directory.join("owner.json");
    fs::write(&marker, receipt.to_string()).unwrap();
    fs::set_permissions(&marker, fs::Permissions::from_mode(0o600)).unwrap();
    fs::DirBuilder::new()
        .mode(0o700)
        .create(alias_parent)
        .unwrap();
    std::os::unix::fs::symlink(directory.join(".tmp"), alias).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_hub"))
        .arg("process-guard")
        .arg(&plan)
        .arg("setup")
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let report = directory.join("setup/report.json");
    let deadline = Instant::now() + Duration::from_secs(3);
    while !report.exists() {
        assert!(
            child.try_wait().unwrap().is_none(),
            "guard exited before waiting for RUN"
        );
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&report).unwrap()).unwrap()["phase"],
        "waiting"
    );
    assert_eq!(
        fs::read_to_string(runtime.manager.checkout.join("executions")).unwrap(),
        "run\n"
    );
    child.stdin.take(); // Owner disappears before granting RUN.
    assert!(child.wait().unwrap().success());
    assert_eq!(
        fs::read_to_string(runtime.manager.checkout.join("executions")).unwrap(),
        "run\n"
    );
    fs::remove_file(alias).unwrap();
    fs::remove_dir(alias_parent).unwrap();
    fs::remove_dir_all(directory).unwrap();
    fs::rename(backup, directory).unwrap();
}

#[test]
fn live_runtime_retries_administration_and_unavailable_logs_have_exact_boundaries() {
    let runtime = Runtime::migrated(json!({"version":1,"services":{"worker":worker()}}));
    let started = runtime.start();
    let run = runtime.saved_node(&started, "worker");
    let environment: std::collections::BTreeMap<_, _> = run["environment_keys"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|key| {
            let key = key.as_str().unwrap();
            std::env::var(key).ok().map(|value| (key.to_owned(), value))
        })
        .collect();
    let mut retry = json!({"command":"run_targets","workspace":"acme","targets":["worker"],"request_id":started["execution"]["id"],"detach":false,"environment":environment});
    let (observed, _) = raw_owner(&runtime.manager.root, &retry);
    assert_eq!(
        observed["data"]["operation"]["id"],
        started["operation"]["id"]
    );
    for (args, code) in [
        (vec!["manager", "stop"], "manager_busy"),
        (
            vec!["process", "logs", "-w", "acme", "--service", "unknown"],
            "runtime_log",
        ),
    ] {
        let output = command(&runtime.manager.root).args(args).output().unwrap();
        assert!(!output.status.success());
        assert_eq!(
            serde_json::from_slice::<Value>(&output.stdout).unwrap()["error"]["code"],
            code
        );
    }
    retry["environment"]["HOME"] = json!("/acme/changed-home");
    assert_eq!(
        error_code(&raw_owner(&runtime.manager.root, &retry).0),
        "request_conflict"
    );
    assert_eq!(runtime.status()["state"], "running");
    assert_eq!(runtime.stop()["state"], "stopped");
}

#[test]
fn primary_health_failure_and_private_receipt_failure_are_both_retained() {
    // The probe never passes, so startup times out and Hub stops the worker;
    // readiness lost after startup would only degrade it.
    let probe = "test -f ready";
    let runtime = Runtime::new(
        json!({"version":2,"services":{"worker":{"kind":"process","command":["/bin/sh","-c","trap 'touch cleanup-wait; while [ ! -f cleanup-release ]; do sleep 0.01; done; exit 0' TERM; while :; do sleep 0.1; done"],"ready":{"exec":{"command":["/bin/sh","-c",probe]},"timeout_ms":1000}}}}),
    );
    let started = runtime.begin();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !runtime.manager.checkout.join("cleanup-wait").exists() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    let run = runtime.saved_node(&started, "worker");
    let marker = PathBuf::from(run["plan_path"].as_str().unwrap())
        .parent()
        .unwrap()
        .join("owner.json");
    let original = fs::read(&marker).unwrap();
    // Receipts name folders by path: one naming another folder is corrupt.
    let mut receipt: Value = serde_json::from_slice(&original).unwrap();
    receipt["directory"]["path"] = json!(format!(
        "{}-other",
        receipt["directory"]["path"].as_str().unwrap()
    ));
    fs::write(&marker, receipt.to_string()).unwrap();
    fs::write(runtime.manager.checkout.join("cleanup-release"), "release").unwrap();
    runtime.wait(|status| status["state"] == "recovery_required");
    let failed = runtime.saved_node(&started, "worker");
    assert!(
        failed["failure"]
            .as_str()
            .unwrap()
            .contains("readiness_failed"),
        "{failed}"
    );
    assert!(
        failed["cleanup_errors"]
            .as_array()
            .unwrap()
            .contains(&json!("runtime_storage")),
        "{failed}"
    );
    // While the receipt names another folder, an ordinary mutating command
    // retries and stays blocked; restoring it lets the next command settle.
    let _ = command(&runtime.manager.root)
        .args(["process", "stop", "-w", "acme"])
        .output()
        .unwrap();
    assert_eq!(runtime.status()["state"], "recovery_required");
    fs::write(marker, original).unwrap();
    settle_by_command(&runtime, "acme", Duration::from_secs(15));
}

#[test]
fn stopping_one_workspace_cannot_signal_its_neighbor_under_the_same_manager() {
    let runtime = Runtime::migrated(json!({"version":1,"services":{"worker":worker()}}));
    let neighbor = runtime.manager.project.parent().unwrap().join("neighbor");
    fs::create_dir(&neighbor).unwrap();
    fs::write(
        neighbor.join("hub.yml"),
        json!({"version":2,"services":{"worker":worker()}}).to_string(),
    )
    .unwrap();
    runtime.call(&[
        "--project",
        runtime.manager.project.to_str().unwrap(),
        "workspace",
        "attach",
        "neighbor",
        neighbor.to_str().unwrap(),
    ]);
    let b = runtime.settled(runtime.call(&[
        "process",
        "run",
        "worker",
        "--workspace",
        "neighbor",
        "--detach",
    ]));
    assert_eq!(b["operation"]["phase"], "succeeded");
    let a = runtime.start();
    assert_eq!(a["operation"]["phase"], "succeeded");
    assert_ne!(
        runtime.saved_node(&a, "worker")["services"]["worker"]["guard"],
        runtime.saved_node(&b, "worker")["services"]["worker"]["guard"]
    );
    assert_eq!(runtime.stop()["state"], "stopped");
    let neighbor = runtime.call(&["workspace", "show", "-w", "neighbor"]);
    assert_eq!(neighbor["state"], "running", "{neighbor}");
    runtime.call(&["process", "stop", "-w", "neighbor"]);
    let deadline = Instant::now() + Duration::from_secs(12);
    while runtime.call(&["workspace", "show", "-w", "neighbor"])["state"] != "stopped" {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn independent_jobs_reach_a_shared_barrier_before_any_can_complete() {
    let mut services = serde_json::Map::new();
    let executable = node();
    for index in 0..8 {
        services.insert(format!("job-{index}"),json!({"kind":"process","lifecycle":"job","timeout_ms":10000,
            "command":[executable,"-e","const fs=require('fs');fs.writeFileSync(process.argv[1], 'started');setInterval(()=>{if(fs.readdirSync('.').filter(p=>p.endsWith('.started')).length===8)process.exit(0)},20);",format!("job-{index}.started")]}));
    }
    let runtime = Runtime::migrated(json!({"version":1,"services":services}));
    let result = runtime.start();
    assert_eq!(result["operation"]["phase"], "succeeded", "{result}");
    assert_eq!(
        runtime.wait(|status| status["state"] == "stopped")["state"],
        "stopped"
    );
    assert!((0..8).all(
        |index| runtime.saved_node(&result, &format!("job-{index}"))["services"]
            [format!("job-{index}")]["phase"]
            == "completed"
    ));
}

fn worker() -> Value {
    json!({"kind":"process","command":["/bin/sh","-c","trap 'exit 0' TERM; while :; do sleep 0.1; done"]})
}

/// The text of one `process logs --json` page, from its base64 `bytes`.
fn log_text(page: &Value) -> String {
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(page["bytes"].as_str().expect("log bytes"))
        .expect("base64 log bytes");
    String::from_utf8(bytes).expect("UTF-8 log text")
}

#[test]
fn jobs_dependencies_exact_arguments_environment_logs_and_retention() {
    let runtime = Runtime::migrated(
        json!({"version":1,"env":{"ACME_VALUE":"literal $HOME; two words"},"services":{
            "setup":{"kind":"process","lifecycle":"job","command":["/bin/sh","-c","printf '%s' \"$1\" > setup; printf 'setup-output'","acme","literal argument ; $HOME"]},
            "worker":{"kind":"process","depends_on":{"setup":"completed"},"env":{"LOCAL_VALUE":"local"},"command":["/bin/sh","-c","test -f setup || exit 9; printf '%s|%s' \"$ACME_VALUE\" \"$LOCAL_VALUE\"; trap 'exit 0' TERM; while :; do sleep 0.1; done"]}
        }}),
    );
    let started = runtime.start();
    assert_eq!(started["operation"]["phase"], "succeeded", "{started}");
    let status = runtime.status();
    assert_eq!(status["state"], "running");
    assert_eq!(
        runtime.saved_node(&started, "setup")["services"]["setup"]["phase"],
        "completed"
    );
    assert_eq!(
        fs::read_to_string(runtime.manager.checkout.join("setup")).unwrap(),
        "literal argument ; $HOME"
    );
    assert_eq!(
        log_text(&runtime.call(&["process", "logs", "-w", "acme", "--service", "worker"])),
        "literal $HOME; two words|local"
    );
    assert!(!status.to_string().contains("literal $HOME"));
    let data = PathBuf::from(status["data_path"].as_str().unwrap());
    fs::write(data.join("retained"), "persistent").unwrap();
    let stopped = runtime.stop();
    assert_eq!(stopped["state"], "stopped", "{stopped}");
    assert_eq!(
        fs::read_to_string(data.join("retained")).unwrap(),
        "persistent"
    );
    let restarted = runtime.start();
    assert_ne!(
        restarted["operation"]["generation_id"],
        started["operation"]["generation_id"]
    );
    assert_eq!(runtime.status()["state"], "running");
    assert_eq!(runtime.stop()["state"], "stopped");
}

#[test]
fn readiness_failure_blocks_dependents_and_another_workspace_stays_running() {
    let runtime = Runtime::migrated(json!({"version":1,"services":{
        "setup":{"kind":"process","lifecycle":"job","command":["/bin/sh","-c","exit 7"]},
        "dependent":{"kind":"process","depends_on":{"setup":"completed"},"command":["/bin/sh","-c","touch should-not-exist"]}
    }}));
    let started = runtime.start();
    assert_eq!(started["operation"]["phase"], "failed", "{started}");
    assert!(!runtime.manager.checkout.join("should-not-exist").exists());
    assert_eq!(
        runtime.saved_node(&started, "dependent")["services"]["dependent"]["phase"],
        "pending"
    );
    let healthy = Runtime::migrated(json!({"version":1,"services":{"worker":worker()}}));
    assert_eq!(healthy.start()["operation"]["phase"], "succeeded");
    let readiness = Runtime::migrated(json!({"version":1,"services":{
        "worker":{"kind":"process","command":["/bin/sh","-c","trap 'exit 0' TERM; while :; do sleep 0.1; done"],"ready":{"exec":{"command":["/usr/bin/false"]},"timeout_ms":200}},
        "dependent":{"kind":"process","depends_on":{"worker":"ready"},"command":["/bin/sh","-c","touch should-not-exist"]}
    }}));
    assert_eq!(readiness.start()["operation"]["phase"], "failed");
    assert!(!readiness.manager.checkout.join("should-not-exist").exists());
    assert_eq!(healthy.status()["state"], "running");
    assert_eq!(healthy.stop()["state"], "stopped");
}

#[test]
fn temporary_readiness_loss_recovers_without_replacing_services_or_failing_consumers() {
    let runtime = Runtime::migrated(json!({"version":1,"services":{
        "watcher":{"kind":"process","command":["/bin/sh","-c","touch ready; trap 'exit 0' TERM; while :; do sleep 0.1; done"],"ready":{"exec":{"command":["/bin/test","-f","ready"]},"timeout_ms":10000}},
        "dependent":{"kind":"process","depends_on":{"watcher":"ready"},"command":["/bin/sh","-c","trap 'exit 0' TERM; while :; do sleep 0.1; done"]}
    }}));
    let started = runtime.start();
    assert_eq!(started["operation"]["phase"], "succeeded", "{started}");
    let before = runtime.status();
    fs::remove_file(runtime.manager.checkout.join("ready")).unwrap();
    let pending = runtime.wait(|status| {
        status["instances"]
            .as_array()
            .unwrap()
            .iter()
            .any(|instance| instance["target"] == "watcher" && instance["phase"] == "starting")
    });
    assert!(
        pending["executions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|execution| execution["failure"].is_null())
    );
    fs::write(runtime.manager.checkout.join("ready"), "").unwrap();
    let recovered = runtime.wait(|status| {
        status["instances"]
            .as_array()
            .unwrap()
            .iter()
            .any(|instance| instance["target"] == "watcher" && instance["phase"] == "ready")
    });
    for instance in before["instances"].as_array().unwrap() {
        assert!(
            recovered["instances"]
                .as_array()
                .unwrap()
                .iter()
                .any(|current| current["id"] == instance["id"])
        );
    }
    assert_eq!(recovered["executions"][0]["id"], started["execution"]["id"]);
    assert_eq!(recovered["executions"][0]["phase"], "running");
    assert!(recovered["executions"][0]["failure"].is_null());
    assert_eq!(runtime.stop()["state"], "stopped");
}

#[test]
fn exec_probe_timeout_recovers_within_the_readiness_window_and_clears_its_evidence() {
    let runtime = Runtime::new(json!({"version":2,"services":{
        "watcher":{"kind":"process","command":["/bin/sleep","300"],"ready":{"exec":{"command":["/bin/sh","-c","if test -f block-probe; then exec /bin/sleep 30; fi"]},"timeout_ms":60000}},
        "dependent":{"kind":"process","depends_on":{"watcher":"ready"},"command":["/bin/sleep","300"]}
    }}));
    let started = runtime.start();
    assert_eq!(started["operation"]["phase"], "succeeded", "{started}");
    let before = runtime.saved_node(&started, "watcher");
    let report_path = Path::new(before["plan_path"].as_str().unwrap())
        .parent()
        .unwrap()
        .join("watcher/report.json");
    let report = || -> Value { serde_json::from_slice(&fs::read(&report_path).unwrap()).unwrap() };
    fs::write(runtime.manager.checkout.join("block-probe"), "").unwrap();
    let pending = runtime.wait(|status| {
        report()["issues"]
            .as_array()
            .unwrap()
            .contains(&json!("probe_timeout"))
            && status["instances"]
                .as_array()
                .unwrap()
                .iter()
                .any(|instance| instance["target"] == "watcher" && instance["phase"] != "ready")
    });
    assert!(pending["executions"][0]["failure"].is_null(), "{pending}");
    assert!(
        pending["instances"]
            .as_array()
            .unwrap()
            .iter()
            .any(|instance| instance["target"] == "watcher" && instance["phase"] == "starting"),
        "{pending}"
    );
    assert_eq!(report()["healthy"], false);
    fs::remove_file(runtime.manager.checkout.join("block-probe")).unwrap();
    let recovered = runtime.wait(|status| {
        status["instances"]
            .as_array()
            .unwrap()
            .iter()
            .any(|instance| instance["target"] == "watcher" && instance["phase"] == "ready")
    });
    assert_eq!(recovered["executions"][0]["id"], started["execution"]["id"]);
    assert_eq!(recovered["executions"][0]["phase"], "running");
    assert!(recovered["executions"][0]["failure"].is_null());
    let after = runtime.saved_node(&started, "watcher");
    assert_eq!(after["id"], before["id"]);
    assert_eq!(
        report()["application"],
        before["services"]["watcher"]["report"]["application"]
    );
    assert_eq!(report()["healthy"], true);
    assert_eq!(report()["issues"], json!([]));
    assert_eq!(runtime.stop()["state"], "stopped");
}

#[test]
fn sustained_readiness_loss_degrades_without_stopping_shared_consumers_and_stale_stop_refuses() {
    let runtime = Runtime::migrated(json!({"version":1,"services":{
        "watcher":{"kind":"process","command":["/bin/sh","-c","touch ready; trap 'exit 0' TERM; while :; do sleep 0.1; done"],"ready":{"exec":{"command":["/bin/test","-f","ready"]},"timeout_ms":2000}},
        "dependent":{"kind":"process","depends_on":{"watcher":"ready"},"command":["/bin/sh","-c","touch dependent; trap 'exit 0' TERM; while :; do sleep 0.1; done"]}
    }}));
    let started = runtime.start();
    assert_eq!(started["operation"]["phase"], "succeeded", "{started}");
    let again = runtime.start();
    assert_ne!(again["execution"]["id"], started["execution"]["id"]);
    assert_eq!(again["execution"]["roots"], started["execution"]["roots"]);
    let output = command(&runtime.manager.root)
        .args([
            "process",
            "stop",
            "--execution",
            "00000000000000000000000000000000",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let before = runtime.status();
    fs::remove_file(runtime.manager.checkout.join("ready")).unwrap();
    let degraded = runtime.wait(|s| {
        s["instances"]
            .as_array()
            .unwrap()
            .iter()
            .any(|instance| instance["target"] == "watcher" && instance["phase"] == "degraded")
    });
    // Readiness loss past the window neither fails nor stops anything: both
    // executions keep their exact generations and the dependent keeps running.
    let executions = degraded["executions"].as_array().unwrap();
    assert_eq!(executions.len(), 2, "{degraded}");
    assert!(
        executions
            .iter()
            .all(|execution| execution["failure"].is_null() && execution["phase"] != "failed"),
        "{degraded}"
    );
    let ids = |status: &Value| -> std::collections::BTreeSet<String> {
        status["instances"]
            .as_array()
            .unwrap()
            .iter()
            .map(|instance| instance["id"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(ids(&degraded), ids(&before));
    assert!(
        degraded["instances"]
            .as_array()
            .unwrap()
            .iter()
            .all(|instance| instance["phase"] != "stopped" && instance["phase"] != "stopping"),
        "{degraded}"
    );
    assert!(runtime.manager.checkout.join("dependent").exists());
    // The same generation returns to ready once its check passes again.
    fs::write(runtime.manager.checkout.join("ready"), "").unwrap();
    let recovered = runtime.wait(|s| {
        s["instances"]
            .as_array()
            .unwrap()
            .iter()
            .any(|instance| instance["target"] == "watcher" && instance["phase"] == "ready")
    });
    assert_eq!(ids(&recovered), ids(&before));
    assert!(
        recovered["executions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|execution| execution["phase"] == "running" && execution["failure"].is_null()),
        "{recovered}"
    );
    assert_eq!(runtime.stop()["state"], "stopped");
}

#[test]
fn manager_loss_cleans_processes_and_the_next_manager_settles_them() {
    let mut runtime = Runtime::migrated(json!({"version":1,"services":{"worker":worker()}}));
    let started = runtime.start();
    assert_eq!(started["operation"]["phase"], "succeeded");
    let native = runtime.status()["runtime"]["services"]["worker"]["guard"].clone();
    runtime.manager.kill();
    // Without a manager, inspection observes the guard's own cleanup.
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let status = runtime.status();
        assert_ne!(status["state"], "recovery_required", "{status}");
        if status["state"] == "stopped" {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "guard did not clean after owner loss: {native}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(
        fs::read_to_string(runtime.manager.checkout.join("sentinel")).unwrap(),
        "user changes"
    );
    // The next manager settles the saved records before new work.
    runtime.manager.start();
    let settled = runtime.wait(|s| s["state"] == "stopped" && s["reconciliation"].is_null());
    assert_eq!(
        settled["executions"][0]["reason"], "interrupted",
        "{settled}"
    );
    assert_eq!(runtime.start()["operation"]["phase"], "succeeded");
    assert_eq!(runtime.stop()["state"], "stopped");
}

#[test]
fn data_reset_empties_stopped_generation_temporary_files_and_keeps_logs() {
    let script = r"
        const fs = require('node:fs'), path = require('node:path'), net = require('node:net');
        const { TMPDIR, TMP, TEMP, TEST_TMP, HUB_DATA_DIR } = process.env;
        require('node:assert/strict').deepEqual([TMP, TEMP, TEST_TMP], [TMPDIR, TMPDIR, TMPDIR]);
        const directory = path.join(TMPDIR, 'tsx-501');
        fs.mkdirSync(directory);
        const server = net.createServer().listen(path.join(directory, process.pid + '.pipe'), () => {
            server.close(() => {
                fs.rmdirSync(directory);
                fs.writeFileSync(path.join(HUB_DATA_DIR, 'kept'), 'd');
                console.log('written');
                fs.writeFileSync(path.join(TMPDIR, 'scratch'), TMPDIR);
            });
        });
        setInterval(() => {}, 1000);
    ";
    let runtime = Runtime::migrated(
        json!({"version":1,"services":{"web":{"kind":"process","command":[node(),"-e",script],
            "env":{"TEST_TMP":"${hub.paths.tmp}"}}}}),
    );
    let result = runtime.start();
    assert_eq!(result["operation"]["phase"], "succeeded", "{result}");
    let saved = runtime.saved_node(&result, "web");
    let plan = PathBuf::from(saved["plan_path"].as_str().unwrap());
    let tmp = plan.parent().unwrap().join(".tmp");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !tmp.join("scratch").exists() {
        assert!(Instant::now() < deadline, "service did not write its files");
        std::thread::sleep(Duration::from_millis(20));
    }
    // Temporary files of a running generation are never part of a reset.
    let refused = command(&runtime.manager.root)
        .args(["workspace", "data-reset", "-w", "acme"])
        .output()
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&refused.stdout).unwrap()["error"]["code"],
        "runtime_active"
    );
    assert_eq!(runtime.stop()["state"], "stopped");
    #[cfg(target_os = "macos")]
    {
        let alias = PathBuf::from(fs::read_to_string(tmp.join("scratch")).unwrap());
        assert_ne!(alias, tmp);
        assert_eq!(
            fs::symlink_metadata(alias.parent().unwrap())
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::NotFound
        );
    }
    let inventory = runtime.call(&["workspace", "data-reset", "-w", "acme"]);
    assert_eq!(inventory["targets"]["temporary"]["generations"], 1);
    assert_eq!(inventory["targets"]["temporary"]["entries"], 1);
    assert_eq!(inventory["targets"]["data"]["entries"], 1);
    let reset = runtime.call(&[
        "workspace",
        "data-reset",
        "-w",
        "acme",
        "--confirm",
        inventory["digest"].as_str().unwrap(),
    ]);
    assert_eq!(reset["operation"]["phase"], "succeeded", "{reset}");
    assert_eq!(
        reset["operation"]["cleanup"]["results"]["temporary"]["deleted"],
        1
    );
    // The directory and the generation's receipts and logs remain.
    assert!(tmp.is_dir() && !tmp.join("scratch").exists());
    let logs = runtime.call(&["process", "logs", "-w", "acme", "--service", "web"]);
    assert!(log_text(&logs).contains("written"));
    let mut client = crate::workspaces::mcp::Client::start(
        &runtime.manager.root,
        &runtime.manager.checkout,
        json!({}),
    );
    let mcp = client.call("process_logs", json!({"workspace":"acme","service":"web"}));
    assert_eq!(mcp["data"]["text"], "written\n", "{mcp}");
    assert_eq!(mcp["data"]["bytes"], logs["bytes"], "{mcp}");
    assert!(client.close().success());
    assert_eq!(runtime.start()["operation"]["phase"], "succeeded");
    assert_eq!(runtime.stop()["state"], "stopped");
}

#[test]
fn job_result_survives_a_temporary_directory_cleanup_error() {
    let script = r#"
        set -eu
        test -L "$TMPDIR"
        printf '%s' "$TMPDIR" > tmp-alias
        touch "${TMPDIR%/*}/$HUB_GENERATION_ID-leftover"
    "#;
    let runtime = Runtime::new(json!({"version":2,"commands":{
        "probe":{"command":["/bin/sh","-c",script]}
    }}));
    let result = runtime.call(&["process", "run", "probe", "-w", "acme"]);
    let alias = fs::read_to_string(runtime.manager.checkout.join("tmp-alias")).unwrap();
    let alias = Path::new(&alias);
    let directory = alias.parent().unwrap();
    let generation = result["execution"]["roots"]["probe"].as_str().unwrap();
    assert_eq!(
        directory.file_name().unwrap(),
        format!("hub-{generation}").as_str()
    );
    let leftover = directory.join(format!("{generation}-leftover"));
    assert!(leftover.is_file());
    fs::remove_file(leftover).unwrap();
    fs::remove_dir(directory).unwrap();
    assert_eq!(result["operation"]["phase"], "succeeded", "{result}");
    assert_eq!(result["execution"]["phase"], "succeeded", "{result}");
}

#[test]
#[ignore = "launches a maximum-size graph of guarded processes; run in full campaigns"]
fn a_maximum_size_graph_of_chained_and_fanned_jobs_starts_and_stops_completely() {
    // 128 services, the recipe bound: a 16-job chain, 111 jobs fanned out from
    // its end, and one long-running service that waits for all of them.
    let mut services = serde_json::Map::new();
    let job = |depends: Value| json!({"kind":"process","lifecycle":"job","command":["/usr/bin/true"],"depends_on":depends});
    services.insert("chain-0".into(), job(json!({})));
    for i in 1..16 {
        services.insert(
            format!("chain-{i}"),
            job(json!({format!("chain-{}", i - 1): "completed"})),
        );
    }
    let mut all = serde_json::Map::new();
    for i in 0..111 {
        services.insert(format!("fan-{i}"), job(json!({"chain-15":"completed"})));
        all.insert(format!("fan-{i}"), json!("completed"));
    }
    all.insert("chain-15".into(), json!("completed"));
    let mut hold = worker();
    hold["depends_on"] = Value::Object(all);
    services.insert("hold".into(), hold);
    assert_eq!(services.len(), 128);
    let runtime = Runtime::migrated(json!({"version":1,"services":services}));
    let result = runtime.begin();
    let deadline = Instant::now() + Duration::from_mins(2);
    let mut status = runtime.status();
    let mut progress = 0;
    while status["state"] == "starting" || status["observation"] == "offline" {
        assert!(
            Instant::now() < deadline,
            "graph did not settle: {}",
            status["state"]
        );
        let count = status["instances"].as_array().map_or(0, |nodes| {
            nodes
                .iter()
                .filter(|node| node["phase"] == "stopped")
                .count()
        });
        if count != progress {
            eprintln!("maximum graph: {count} finite nodes cleaned");
            progress = count;
        }
        std::thread::sleep(Duration::from_millis(100));
        status = runtime.status();
    }
    assert!(
        status["instances"].is_array(),
        "manager observation: {status}"
    );
    let failures: Vec<_> = status["instances"].as_array().unwrap().iter().filter(|node| node["failure"].is_string() || !node["cleanup_errors"].as_array().unwrap().is_empty()).map(|node| json!({"target":node["target"],"phase":node["phase"],"failure":node["failure"],"cleanup_errors":node["cleanup_errors"]})).collect();
    assert_eq!(status["state"], "running", "{failures:?}");
    assert!(
        runtime
            .roots
            .iter()
            .filter(|name| *name != "hold")
            .all(|name| {
                let run = runtime.saved_node(&result, name);
                run["services"][name]["report"]["exit_code"] == 0
                    && run["services"][name]["report"]["cleaned"] == true
            })
    );
    assert_eq!(runtime.stop()["state"], "stopped");
    // Stopping while the graph is still launching ends every started job and
    // never launches the waiting service.
    let next = runtime.begin();
    let deadline = Instant::now() + Duration::from_mins(1);
    while !runtime.saved_node(&next, "chain-3")["services"]["chain-3"]["report"].is_object() {
        assert!(Instant::now() < deadline, "graph did not begin");
        std::thread::sleep(Duration::from_millis(20));
    }
    let stopped = runtime.stop();
    assert_eq!(stopped["state"], "stopped", "{stopped}");
    assert!(runtime.saved_node(&next, "hold")["services"]["hold"]["report"].is_null());
    assert!(runtime.roots.iter().all(|name| {
        let run = runtime.saved_node(&next, name);
        let report = &run["services"][name]["report"];
        report.is_null() || report["cleaned"] == true
    }));
}
