//! Opt-in real Docker fixtures; every mutation targets this fixture's recorded objects.
#![cfg(test)]

use super::*;

#[cfg(target_os = "macos")]
mod proxy;
mod recreation;
mod routing;

struct ComposeRuntime(Runtime, std::sync::Mutex<Option<Value>>);
fn recipe() -> Value {
    json!({"version":2,"services":{
        "infrastructure":{"kind":"compose","docker_context":"desktop-linux","files":["compose.yaml"],"env":{"EXPLICIT_LITERAL":"$from-client"},"ports":{"DB_PORT":{"protocol":"tcp"}},"ready":{"compose":"healthy","timeout_ms":30000}},
        "client":{"kind":"process","command":[node(),"-e","const fs=require('fs');fs.writeFileSync('client-port',process.env.DB_PORT);setInterval(()=>{},1000)"],"depends_on":{"infrastructure":"ready"}}
    }})
}
impl ComposeRuntime {
    fn new() -> Self {
        Self::with_inputs(recipe(), SOURCE)
    }

    fn with_inputs(configuration: Value, source: &str) -> Self {
        let fixture = Self(Runtime::new(configuration), std::sync::Mutex::default());
        fs::write(fixture.manager.checkout.join("compose.yaml"), source).unwrap();
        fixture
    }
    /// Adapter assertions inspect the exact saved infrastructure node, including
    /// retained reports after stop. These private receipt fields are not workspace API.
    fn receipt_status(&self) -> Value {
        let mut status = self.0.status();
        if let Some(execution) = self.1.lock().unwrap().as_ref() {
            let run = self.saved_node(execution, "infrastructure");
            status["generation_id"] = run["id"].clone();
            for key in [
                "plan_path",
                "operation_id",
                "ports_released",
                "cleanup_errors",
                "failure",
            ] {
                status["runtime"][key] = run[key].clone();
            }
            for (name, observation) in run["services"].as_object().unwrap() {
                status["runtime"]["services"][name] = observation.clone();
            }
        }
        status
    }
    fn plan(&self) -> Value {
        serde_json::from_slice(
            &fs::read(
                self.receipt_status()["runtime"]["plan_path"]
                    .as_str()
                    .unwrap(),
            )
            .unwrap(),
        )
        .unwrap()
    }
    fn begin(&self) -> Value {
        let result = self.0.begin();
        *self.1.lock().unwrap() = Some(result.clone());
        result
    }
    fn settled(&self) -> Value {
        settle(&self.0, self.begin())
    }
    fn settle(&self, result: Value) -> Value {
        if result["instances"]
            .as_array()
            .is_some_and(|nodes| nodes.iter().any(|node| node["target"] == "infrastructure"))
        {
            *self.1.lock().unwrap() = Some(result.clone());
        }
        settle(&self.0, result)
    }
    fn stop(&self) -> Value {
        let output = command(&self.manager.root)
            .args(["process", "stop", "-w", "acme"])
            .output()
            .unwrap();
        let value: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(value["ok"], true, "{value}");
        self.wait(|s| s["state"] == "stopped" || s["state"] == "recovery_required");
        self.receipt_status()
    }
    /// Waits for automatic settlement, retrying through ordinary mutating
    /// commands, with Docker's longer removal times.
    fn settle_blocked(&self) -> Value {
        super::native::settle_by_command(&self.0, "acme", Duration::from_mins(1));
        self.receipt_status()
    }
    /// Waits for an owner's own automatic settlement after loss, without
    /// sending any command that could retry it.
    fn wait_settled(&self, limit: Duration) -> Value {
        let deadline = Instant::now() + limit;
        loop {
            let status = self.receipt_status();
            if status["state"] == "stopped" && status["reconciliation"].is_null() {
                return status;
            }
            assert!(
                Instant::now() < deadline,
                "Compose resources did not settle by themselves: {status}"
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

fn settle(runtime: &Runtime, result: Value) -> Value {
    wait_for_startup(
        runtime,
        result,
        Duration::from_secs(90),
        Duration::from_millis(100),
    )
}

fn wait_for_startup(
    runtime: &Runtime,
    mut result: Value,
    limit: Duration,
    poll: Duration,
) -> Value {
    let deadline = Instant::now() + limit;
    while matches!(
        result["operation"]["phase"].as_str(),
        Some("accepted" | "effect_pending")
    ) {
        assert!(
            Instant::now() < deadline,
            "Compose startup did not settle: {result}"
        );
        std::thread::sleep(poll);
        result = runtime.call(&[
            "operation",
            "show",
            result["operation"]["id"].as_str().unwrap(),
        ]);
    }
    result
}
impl ComposeRuntime {
    fn exec(&self, args: &[&str]) -> String {
        let plan = self.plan();
        let endpoint = plan["services"]["infrastructure"]["compose"]["endpoint"]
            .as_str()
            .unwrap();
        let status = self.receipt_status();
        let containers =
            status["runtime"]["services"]["infrastructure"]["report"]["compose"]["containers"]
                .as_object()
                .unwrap();
        assert_eq!(containers.len(), 1);
        let id = containers.keys().next().unwrap();
        let mut command = vec!["container", "exec", id.as_str()];
        command.extend(args);
        let result = docker(endpoint, &command);
        assert!(
            result.status.success(),
            "owned container fixture command failed"
        );
        String::from_utf8(result.stdout).unwrap()
    }
    fn body(&self, path: &str) -> String {
        use std::io::{Read, Write};
        let port = self.receipt_status()["runtime"]["ports"]["DB_PORT"]["port"]
            .as_u64()
            .unwrap();
        let mut socket = std::net::TcpStream::connect(format!("127.0.0.1:{port}")).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        write!(socket, "GET /{path} HTTP/1.0\r\nHost: localhost\r\n\r\n").unwrap();
        let mut response = String::new();
        socket.read_to_string(&mut response).unwrap();
        response
    }
}
impl std::ops::Deref for ComposeRuntime {
    type Target = Runtime;
    fn deref(&self) -> &Runtime {
        &self.0
    }
}
impl Drop for ComposeRuntime {
    fn drop(&mut self) {
        cleanup_runtime(&self.0, "acme");
    }
}

fn cleanup_runtime(runtime: &Runtime, selector: &str) {
    let status = runtime.call(&["workspace", "show", "-w", selector]);
    let workspace = status["id"].as_str().unwrap();
    let _ = command(&runtime.manager.root)
        .args(["process", "stop", "-w", selector])
        .output();
    let deadline = Instant::now() + Duration::from_secs(30);
    while !matches!(
        runtime.call(&["workspace", "show", "-w", selector])["state"].as_str(),
        Some("stopped" | "recovery_required")
    ) {
        assert!(Instant::now() < deadline, "fixture stop did not settle");
        std::thread::sleep(Duration::from_millis(100));
    }
    let state = committed_state(&runtime.manager.root);
    for plan in state["node_plans"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(_, plan)| plan)
        .filter(|plan| plan["workspace_id"] == workspace)
    {
        for service in plan["services"].as_object().unwrap().values() {
            if let Some(compose) = service.get("compose") {
                cleanup_intent(compose);
            }
        }
    }
    // With the exact objects gone, the next mutating command settles any
    // blocked record and releases its leases.
    if runtime.call(&["workspace", "show", "-w", selector])["state"] == "recovery_required" {
        super::native::settle_by_command(
            runtime,
            selector,
            deadline.saturating_duration_since(Instant::now()),
        );
    }
}

fn docker(endpoint: &str, args: &[&str]) -> std::process::Output {
    Command::new("docker")
        .args(["--host", endpoint])
        .args(args)
        .env_remove("DOCKER_CONTEXT")
        .output()
        .unwrap()
}

fn cleanup_intent(plan: &Value) {
    let endpoint = plan["endpoint"].as_str().unwrap();
    let engine = docker(endpoint, &["info", "--format", "{{.ID}}"]);
    assert!(engine.status.success());
    assert_eq!(
        String::from_utf8(engine.stdout).unwrap().trim(),
        plan["engine"].as_str().unwrap()
    );
    let owner = plan["owner"].as_str().unwrap();
    let filter = format!("label=io.canonic.hub.owner={owner}");
    for kind in ["container", "network", "volume"] {
        let args = if kind == "container" {
            vec![
                kind, "ls", "--all", "--filter", &filter, "--format", "{{.ID}}",
            ]
        } else {
            vec![
                kind,
                "ls",
                "--filter",
                &filter,
                "--format",
                if kind == "volume" {
                    "{{.Name}}"
                } else {
                    "{{.ID}}"
                },
            ]
        };
        let listed = docker(endpoint, &args);
        assert!(listed.status.success());
        for id in String::from_utf8(listed.stdout).unwrap().lines() {
            let inspected = docker(endpoint, &[kind, "inspect", id]);
            assert!(inspected.status.success());
            let inspected: Value = serde_json::from_slice(&inspected.stdout).unwrap();
            let labels = if kind == "container" {
                &inspected[0]["Config"]["Labels"]
            } else {
                &inspected[0]["Labels"]
            };
            assert_eq!(labels["io.canonic.hub.owner"], owner);
            if kind != "volume" {
                assert_eq!(labels["io.canonic.hub.generation"], plan["generation"]);
            }
            if kind == "network" {
                eprintln!("fixture network options: {}", inspected[0]["Options"]);
            }
            let receipt = inspected[0][if kind == "volume" { "Name" } else { "Id" }]
                .as_str()
                .unwrap();
            let again = docker(endpoint, &[kind, "inspect", receipt]);
            assert!(again.status.success());
            assert_eq!(
                serde_json::from_slice::<Value>(&again.stdout).unwrap()[0][if kind == "volume" {
                    "CreatedAt"
                } else {
                    "Created"
                }],
                inspected[0][if kind == "volume" {
                    "CreatedAt"
                } else {
                    "Created"
                }]
            );
            let args = if kind == "container" {
                vec![kind, "rm", "--force", receipt]
            } else {
                vec![kind, "rm", receipt]
            };
            assert!(docker(endpoint, &args).status.success());
        }
    }
}

struct ForeignResource {
    endpoint: String,
    engine: String,
    kind: &'static str,
    id: String,
    created: Value,
    token: String,
}

struct ServiceSwap {
    directory: PathBuf,
    saved: PathBuf,
    replacement: PathBuf,
    restored: bool,
}
impl ServiceSwap {
    fn restore(&mut self) {
        if self.restored {
            return;
        }
        if self.directory.exists() {
            fs::rename(&self.directory, &self.replacement).unwrap();
        }
        fs::rename(&self.saved, &self.directory).unwrap();
        self.restored = true;
    }
}
impl Drop for ServiceSwap {
    fn drop(&mut self) {
        self.restore();
    }
}
impl Drop for ForeignResource {
    fn drop(&mut self) {
        let engine = docker(&self.endpoint, &["info", "--format", "{{.ID}}"]);
        assert!(engine.status.success());
        assert_eq!(
            String::from_utf8(engine.stdout).unwrap().trim(),
            self.engine
        );
        let inspected = docker(&self.endpoint, &[self.kind, "inspect", &self.id]);
        if !inspected.status.success() {
            return;
        }
        let actual: Value = serde_json::from_slice(&inspected.stdout).unwrap();
        assert_eq!(
            actual[0][if self.kind == "volume" {
                "CreatedAt"
            } else {
                "Created"
            }],
            self.created
        );
        let labels = if self.kind == "container" {
            &actual[0]["Config"]["Labels"]
        } else {
            &actual[0]["Labels"]
        };
        assert_eq!(labels["io.canonic.hub.fixture"], self.token);
        let args = if self.kind == "container" {
            vec![self.kind, "rm", "--force", &self.id]
        } else {
            vec![self.kind, "rm", &self.id]
        };
        assert!(docker(&self.endpoint, &args).status.success());
    }
}

const SOURCE: &str = r#"services:
  database:
    image: busybox:1.37.0
    command: [sh, -c, 'echo ready > /state/index.html; exec httpd -f -p 8080 -h /state']
    ports: ["127.0.0.1:${DB_PORT}:8080"]
    volumes: ["state:/state"]
    environment:
      LITERAL: "$$unexpanded"
      INTERPOLATED: "${EXPLICIT_LITERAL}"
    healthcheck:
      test: [CMD, wget, -q, -O, /dev/null, http://127.0.0.1:8080/]
      interval: 1s
      timeout: 1s
      retries: 10
volumes:
  state: {}
"#;

fn loki_model(volume: &str) -> String {
    SOURCE
        .replace(
            "state:/state",
            &format!("postgres-data:/state\", \"{volume}:/loki\", \"redis-data:/redis"),
        )
        .replace(
            "  state: {}",
            &format!("  postgres-data: {{}}\n  {volume}: {{}}\n  redis-data: {{}}"),
        )
}

fn checked_stop(runtime: &ComposeRuntime, execution: &str) -> Value {
    let output = command(&runtime.manager.root)
        .args([
            "process",
            "stop",
            "--execution",
            execution,
            "--check-replacement",
        ])
        .output()
        .unwrap();
    serde_json::from_slice(&output.stdout).unwrap()
}

fn loki_cutover() -> (ComposeRuntime, Value) {
    let mut config = recipe();
    config["services"]["infrastructure"]["route"] = json!({"port":"DB_PORT"});
    let runtime = ComposeRuntime::with_inputs(config, &loki_model("loki-data"));
    runtime.call(&["process", "gateway", "enable"]);
    let first = runtime.settled();
    assert_eq!(first["operation"]["phase"], "succeeded", "{first}");
    runtime.exec(&[
        "sh",
        "-c",
        "printf persisted > /state/postgres; printf cached > /redis/value",
    ]);
    let plan = runtime.plan();
    let old = &plan["services"]["infrastructure"]["compose"];
    let endpoint = old["endpoint"].as_str().unwrap();
    let retired = old["model"]["volumes"]["loki-data"]["name"]
        .as_str()
        .unwrap();
    let source = runtime.manager.checkout.join("compose.yaml");
    fs::write(&source, loki_model("loki-tsdb-data")).unwrap();
    let stop = checked_stop(&runtime, first["execution"]["id"].as_str().unwrap());
    assert_eq!(stop["ok"], true, "{stop}");
    runtime.wait(|status| status["state"] == "stopped");
    let next = runtime.settled();
    assert_eq!(next["operation"]["phase"], "succeeded", "{next}");
    let receipt = &runtime.receipt_status()["runtime"]["services"]["infrastructure"]["report"]["compose"]
        ["volumes"][retired];
    let volume = docker(endpoint, &["volume", "inspect", retired]);
    assert!(volume.status.success());
    let volume: Value = serde_json::from_slice(&volume.stdout).unwrap();
    assert_eq!(volume[0]["CreatedAt"], receipt["created"]);
    assert!(
        docker(endpoint, &["volume", "rm", retired])
            .status
            .success()
    );
    (runtime, next)
}

#[test]
#[ignore = "requires the explicitly selected desktop-linux Docker engine and image acquisition"]
fn compose_checked_replacement_keeps_postgres_and_redis_across_loki_cutover() {
    let (mut runtime, current) = loki_cutover();
    let execution = current["execution"]["id"].as_str().unwrap();
    let receipt = |runtime: &ComposeRuntime| {
        runtime.receipt_status()["runtime"]["services"]["infrastructure"]["report"]["compose"]["volumes"].clone()
    };
    let before = receipt(&runtime);
    let doctor = runtime.call(&["doctor", "--execution", execution]);
    let assessment = &doctor["compose_replacement"];
    assert_eq!(assessment["ok"], true, "{assessment}");
    assert!(
        assessment["groups"][0]["volumes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["classification"] == "retired" && row["observed"] == "absent")
    );
    let stop = checked_stop(&runtime, execution);
    assert_eq!(stop["ok"], true, "{stop}");
    runtime.wait(|status| status["state"] == "stopped");
    let restarted = runtime.settled();
    assert_eq!(restarted["operation"]["phase"], "succeeded", "{restarted}");
    let after = receipt(&runtime);
    for suffix in ["_postgres-data", "_redis-data", "_loki-tsdb-data"] {
        let name = before
            .as_object()
            .unwrap()
            .keys()
            .find(|name| name.ends_with(suffix))
            .unwrap();
        assert_eq!(after[name], before[name]);
    }
    assert!(runtime.body("postgres").ends_with("persisted"));
    assert_eq!(runtime.exec(&["cat", "/redis/value"]), "cached");
    runtime.stop();
    runtime.0.manager.stop();
    let execution = restarted["execution"]["id"].as_str().unwrap();
    let doctor = runtime.call(&["doctor", "--execution", execution]);
    assert_eq!(doctor["project"]["manager"]["state"], "absent", "{doctor}");
    assert_eq!(doctor["compose_replacement"]["ok"], true, "{doctor}");
}

#[test]
#[ignore = "requires the explicitly selected desktop-linux Docker engine and image acquisition"]
fn compose_checked_replacement_leaves_the_ready_route_when_required_volume_is_missing() {
    let (runtime, current) = loki_cutover();
    let execution = current["execution"]["id"].as_str().unwrap();
    let routes = || runtime.call(&["process", "url", "-w", "acme"]);
    let before = routes();
    let route = before["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "infrastructure")
        .unwrap();
    assert!(route["route"]["gateway_url"].is_string(), "{before}");
    fs::write(
        runtime.manager.checkout.join("compose.yaml"),
        loki_model("loki-data"),
    )
    .unwrap();
    let mut agent = crate::workspaces::mcp::Client::start(
        &runtime.manager.root,
        &runtime.manager.checkout,
        json!({}),
    );
    let doctor = agent.call("doctor", json!({"execution":execution}));
    assert_eq!(
        doctor["data"]["compose_replacement"]["ok"], false,
        "{doctor}"
    );
    let refused = agent.call(
        "process_stop",
        json!({"execution":execution,"check_replacement":true}),
    );
    assert_eq!(
        refused["error"]["code"], "compose_volume_changed",
        "{refused}"
    );
    let volume = &refused["error"]["context"]["volumes"][0];
    assert_eq!(volume["logical_name"], "loki-data");
    assert_eq!(volume["required"], true);
    assert_eq!(volume["observed"], "absent");
    assert_eq!(routes(), before);
    assert!(runtime.body("postgres").ends_with("persisted"));
    assert!(agent.close().success());
}

fn slow_health_fixture(startup_timeout_ms: u64) -> ComposeRuntime {
    let mut configuration = recipe();
    configuration["services"]["infrastructure"]["startup_timeout_ms"] = json!(startup_timeout_ms);
    let source = SOURCE.replace(
        "  database:\n",
        r"  dependency:
    image: busybox:1.37.0
    command: [sh, -c, 'sleep 305; touch /ready; exec sleep 3600']
    healthcheck:
      test: [CMD, test, -f, /ready]
      interval: 1s
      timeout: 1s
      retries: 360
  database:
    depends_on:
      dependency: {condition: service_healthy}
",
    );
    ComposeRuntime::with_inputs(configuration, &source)
}

#[test]
#[ignore = "requires the selected desktop-linux Docker engine"]
fn compose_startup_timeout_stops_a_pending_health_dependency() {
    let fixture = slow_health_fixture(5_000);
    let result = fixture.settled();
    assert_eq!(result["operation"]["phase"], "failed", "{result}");
    let status = fixture.receipt_status();
    assert_eq!(status["state"], "stopped", "{status}");
    assert_eq!(status["runtime"]["ports_released"], true, "{status}");
    assert!(
        status["runtime"]["failure"]
            .as_str()
            .is_some_and(|failure| failure.contains("compose_timeout")),
        "{status}"
    );
}

#[test]
#[ignore = "requires the selected desktop-linux Docker engine and a five-minute health dependency"]
fn compose_startup_timeout_allows_slow_health_dependencies() {
    let fixture = slow_health_fixture(360_000);
    let started = Instant::now();
    let result = wait_for_startup(
        &fixture.0,
        fixture.begin(),
        Duration::from_secs(400),
        Duration::from_secs(2),
    );
    assert_eq!(result["operation"]["phase"], "succeeded", "{result}");
    let elapsed = started.elapsed();
    assert!(elapsed > Duration::from_mins(5), "{elapsed:?}");
    assert!(fixture.body("").ends_with("ready\n"));
    assert_eq!(fixture.stop()["state"], "stopped");
    eprintln!(
        "Compose stack reached readiness in {:.1}s",
        elapsed.as_secs_f64()
    );
}

#[test]
#[ignore = "requires the selected desktop-linux Docker engine and fixture image acquisition"]
fn handover_compose_group_transfers_without_recreating_objects_and_successor_stops_it() {
    let fixture = ComposeRuntime::new();
    let started = fixture.settled();
    if started["operation"]["phase"] != "succeeded" {
        let logs = fixture.call(&[
            "process",
            "logs",
            "-w",
            "acme",
            "--service",
            "infrastructure",
            "--stream",
            "stderr",
        ]);
        panic!("Compose fixture did not start: {started}; stderr: {logs}");
    }
    fixture.exec(&["sh", "-c", "printf retained > /state/handover"]);
    let before = fixture.receipt_status();
    let manager =
        raw_control(&fixture.manager.root, "details", Value::Null, None)["data"]["manager_id"]
            .clone();
    // The successor adopts the Compose guard: the predecessor's pipe closing
    // must not tear the group down, and no object is recreated.
    super::handover::replace(&fixture.0);
    wait_ready(&fixture.manager.root, None);
    assert_ne!(
        raw_control(&fixture.manager.root, "details", Value::Null, None)["data"]["manager_id"],
        manager
    );
    let after = fixture.receipt_status();
    assert_eq!(after["state"], "running", "{after}");
    let infrastructure = |status: &Value, field: &str| {
        status["runtime"]["services"]["infrastructure"]["report"][field].clone()
    };
    assert_eq!(
        infrastructure(&after, "guard"),
        infrastructure(&before, "guard")
    );
    assert_eq!(
        infrastructure(&after, "compose")["containers"],
        infrastructure(&before, "compose")["containers"]
    );
    assert_eq!(
        after["runtime"]["services"]["client"]["report"]["application"],
        before["runtime"]["services"]["client"]["report"]["application"]
    );
    assert!(fixture.body("handover").ends_with("retained"));
    // The successor holds stop authority over the adopted group.
    assert_eq!(fixture.stop()["state"], "stopped");
}

#[test]
#[ignore = "requires the explicitly selected desktop-linux Docker engine and image acquisition"]
fn compose_hybrid_stacks_keep_independent_endpoints_and_persistent_volumes() {
    let a = ComposeRuntime::new();
    let b = ComposeRuntime::new();
    assert_eq!(a.settled()["operation"]["phase"], "succeeded");
    assert_eq!(b.settled()["operation"]["phase"], "succeeded");
    a.exec(&["sh", "-c", "printf workspace-a > /state/value"]);
    b.exec(&["sh", "-c", "printf workspace-b > /state/value"]);
    assert!(a.body("value").ends_with("workspace-a"));
    assert!(b.body("value").ends_with("workspace-b"));
    assert_eq!(a.exec(&["printenv", "LITERAL"]).trim(), "$unexpanded");
    assert_eq!(a.exec(&["printenv", "INTERPOLATED"]).trim(), "$from-client");
    let sa = a.receipt_status();
    let sb = b.receipt_status();
    assert_ne!(
        sa["runtime"]["ports"]["DB_PORT"]["port"],
        sb["runtime"]["ports"]["DB_PORT"]["port"]
    );
    let receipts = |status: &Value| {
        status["runtime"]["services"]["infrastructure"]["report"]["compose"].clone()
    };
    let ra = receipts(&sa);
    let rb = receipts(&sb);
    assert_ne!(ra["containers"], rb["containers"]);
    assert_ne!(ra["volumes"], rb["volumes"]);
    // Cleanup must use the saved model, even when source YAML becomes invalid.
    fs::write(a.manager.checkout.join("compose.yaml"), "invalid: [").unwrap();
    assert_eq!(a.stop()["state"], "stopped");
    assert_eq!(b.receipt_status()["state"], "running");
    fs::write(a.manager.checkout.join("compose.yaml"), SOURCE).unwrap();
    assert_eq!(a.settled()["operation"]["phase"], "succeeded");
    assert!(a.body("value").ends_with("workspace-a"));
    assert_eq!(receipts(&a.receipt_status())["volumes"], ra["volumes"]);
    assert_eq!(a.stop()["state"], "stopped");
    assert_eq!(b.stop()["state"], "stopped");
    // Production stop retains volumes. The fixture's Drop owns their explicit teardown.
    for (runtime, receipt) in [(&a, ra), (&b, rb)] {
        let plan = runtime.plan();
        let endpoint = plan["services"]["infrastructure"]["compose"]["endpoint"]
            .as_str()
            .unwrap();
        for name in receipt["volumes"].as_object().unwrap().keys() {
            let actual = docker(endpoint, &["volume", "inspect", name]);
            assert!(actual.status.success());
            let actual: Value = serde_json::from_slice(&actual.stdout).unwrap();
            assert_eq!(actual[0]["CreatedAt"], receipt["volumes"][name]["created"]);
        }
    }
}

#[test]
#[ignore = "requires the explicitly selected desktop-linux Docker engine and image acquisition"]
fn compose_data_reset_deletes_only_the_workspaces_confirmed_volume() {
    let a = ComposeRuntime::new();
    let b = ComposeRuntime::new();
    assert_eq!(a.settled()["operation"]["phase"], "succeeded");
    assert_eq!(b.settled()["operation"]["phase"], "succeeded");
    a.exec(&["sh", "-c", "printf workspace-a > /state/value"]);
    b.exec(&["sh", "-c", "printf workspace-b > /state/value"]);
    let volumes = |runtime: &ComposeRuntime| {
        runtime.receipt_status()["runtime"]["services"]["infrastructure"]["report"]["compose"]["volumes"]
            .clone()
    };
    let old = volumes(&a);
    let name = old.as_object().unwrap().keys().next().unwrap().clone();
    let endpoint = a.plan()["services"]["infrastructure"]["compose"]["endpoint"]
        .as_str()
        .unwrap()
        .to_owned();
    // A running workspace's volume is in use; reset refuses before any inventory.
    let refused = command(&a.manager.root)
        .args(["workspace", "data-reset", "-w", "acme"])
        .output()
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&refused.stdout).unwrap()["error"]["code"],
        "runtime_active"
    );
    assert_eq!(a.stop()["state"], "stopped");
    let plan = a.call(&["workspace", "data-reset", "-w", "acme"]);
    assert_eq!(plan["targets"]["volumes"][0]["name"], name.as_str());
    assert_eq!(plan["targets"]["volumes"][0]["state"], "present");
    let reset = a.call(&[
        "workspace",
        "data-reset",
        "-w",
        "acme",
        "--confirm",
        plan["digest"].as_str().unwrap(),
    ]);
    assert_eq!(reset["operation"]["phase"], "succeeded", "{reset}");
    assert_eq!(
        reset["operation"]["cleanup"]["results"][format!("volume/{name}")]["deleted"],
        1
    );
    assert!(
        !docker(&endpoint, &["volume", "inspect", &name])
            .status
            .success()
    );
    assert!(b.body("value").ends_with("workspace-b"));
    // The next start creates a fresh volume instead of refusing the old receipt.
    assert_eq!(a.settled()["operation"]["phase"], "succeeded");
    assert!(!a.body("value").ends_with("workspace-a"));
    assert_ne!(volumes(&a)[&name]["created"], old[&name]["created"]);
    assert_eq!(a.stop()["state"], "stopped");
    assert_eq!(b.stop()["state"], "stopped");
}

#[test]
#[ignore = "requires the explicitly selected desktop-linux Docker engine and image acquisition"]
fn compose_failed_start_preserves_neighbor_and_partial_named_data() {
    let a = ComposeRuntime::new();
    let b = ComposeRuntime::new();
    assert_eq!(b.settled()["operation"]["phase"], "succeeded");
    let path = a.manager.checkout.join("hub.yml");
    let mut recipe: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    recipe["services"]["infrastructure"]["ready"]["timeout_ms"] = json!(1000);
    fs::write(&path, serde_json::to_vec(&recipe).unwrap()).unwrap();
    fs::write(
        a.manager.checkout.join("compose.yaml"),
        SOURCE.replace(
            "exec httpd -f -p 8080 -h /state",
            "printf partial > /state/partial; exit 7",
        ),
    )
    .unwrap();
    let failed = a.settled();
    assert_eq!(failed["operation"]["phase"], "failed", "{failed}");
    assert_eq!(a.receipt_status()["state"], "stopped");
    assert!(!a.manager.checkout.join("client-port").exists());
    assert_eq!(b.receipt_status()["state"], "running");
    assert!(b.body("").ends_with("ready\n"));
    recipe["services"]["infrastructure"]["ready"]["timeout_ms"] = json!(30000);
    fs::write(&path, serde_json::to_vec(&recipe).unwrap()).unwrap();
    fs::write(a.manager.checkout.join("compose.yaml"), SOURCE).unwrap();
    assert_eq!(a.settled()["operation"]["phase"], "succeeded");
    assert!(a.body("partial").ends_with("partial"));
}

#[test]
#[ignore = "requires the explicitly selected desktop-linux Docker engine and image acquisition"]
fn compose_manager_and_guard_loss_settle_exact_resources_from_frozen_intent() {
    let mut runtime = ComposeRuntime::new();
    fs::write(
        runtime.manager.checkout.join("compose.yaml"),
        SOURCE.replace("echo ready >", "echo recovery-log; echo ready >"),
    )
    .unwrap();
    let started = runtime.settled();
    assert_eq!(started["operation"]["phase"], "succeeded");
    let status = runtime.receipt_status();
    let guard = status["runtime"]["services"]["infrastructure"]["guard"].clone();
    runtime.0.manager.kill();
    cleanup_native(&guard);
    fs::write(runtime.manager.checkout.join("compose.yaml"), "invalid: [").unwrap();
    // Offline inspection sees uncleaned Compose receipts: pending, not blocked.
    let offline = runtime.receipt_status();
    assert_eq!(offline["state"], "stopping", "{offline}");
    assert_eq!(offline["reconciliation"], "pending", "{offline}");
    // The next manager settles the receipted objects from the frozen model,
    // although the source YAML is now invalid.
    runtime.0.manager.start();
    let settled = runtime.wait_settled(Duration::from_mins(1));
    assert_eq!(settled["executions"][0]["phase"], "cancelled", "{settled}");
    assert_eq!(
        settled["executions"][0]["reason"], "interrupted",
        "{settled}"
    );
    assert_eq!(settled["runtime"]["ports_released"], true);
    let logs = Path::new(status["runtime"]["plan_path"].as_str().unwrap())
        .parent()
        .unwrap()
        .join("infrastructure/stdout.log");
    assert!(fs::read_to_string(logs).unwrap().contains("recovery-log"));
    assert_eq!(
        settled["runtime"]["services"]["infrastructure"]["report"]["compose"]["volumes"],
        status["runtime"]["services"]["infrastructure"]["report"]["compose"]["volumes"]
    );
    // Settlement keeps named volumes.
    let plan = runtime.plan();
    let endpoint = plan["services"]["infrastructure"]["compose"]["endpoint"]
        .as_str()
        .unwrap();
    for name in status["runtime"]["services"]["infrastructure"]["report"]["compose"]["volumes"]
        .as_object()
        .unwrap()
        .keys()
    {
        assert!(
            docker(endpoint, &["volume", "inspect", name])
                .status
                .success()
        );
    }
    let operation = runtime.call(&["operation", "show", node_id(&started, "infrastructure")]);
    assert_ne!(
        operation["operation"]["phase"], "recovery_required",
        "{operation}"
    );
}

#[test]
#[ignore = "requires the explicitly selected desktop-linux Docker engine and image acquisition"]
fn compose_foreign_network_membership_blocks_cleanup_until_the_member_leaves() {
    let runtime = ComposeRuntime::new();
    let started = runtime.settled();
    assert_eq!(started["operation"]["phase"], "succeeded");
    let plan = runtime.plan();
    let compose = &plan["services"]["infrastructure"]["compose"];
    let endpoint = compose["endpoint"].as_str().unwrap();
    let status = runtime.receipt_status();
    let networks = status["runtime"]["services"]["infrastructure"]["report"]["compose"]["networks"]
        .as_object()
        .unwrap();
    let network = networks.keys().next().unwrap();
    let token = compose["generation"].as_str().unwrap();
    let label = format!("io.canonic.hub.fixture={token}");
    let output = docker(
        endpoint,
        &[
            "run",
            "--detach",
            "--network",
            network,
            "--label",
            &label,
            "busybox:1.37.0",
            "sleep",
            "90",
        ],
    );
    assert!(output.status.success());
    let id = String::from_utf8(output.stdout).unwrap().trim().to_owned();
    let inspected = docker(endpoint, &["container", "inspect", &id]);
    assert!(inspected.status.success());
    let inspected: Value = serde_json::from_slice(&inspected.stdout).unwrap();
    let foreign = ForeignResource {
        endpoint: endpoint.into(),
        engine: compose["engine"].as_str().unwrap().into(),
        kind: "container",
        id,
        created: inspected[0]["Created"].clone(),
        token: token.into(),
    };
    runtime.wait(|s| s["state"] == "degraded" || s["state"] == "recovery_required");
    let refused = runtime.stop();
    assert_eq!(refused["state"], "recovery_required");
    assert!(
        !refused["runtime"]["ports_released"]
            .as_bool()
            .unwrap_or(false)
    );
    assert!(
        docker(endpoint, &["container", "inspect", &foreign.id])
            .status
            .success()
    );
    assert!(runtime.body("").ends_with("ready\n"));
    // Removing the foreign member clears the blocker; the next ordinary
    // mutating command settles the generation's own objects.
    drop(foreign);
    let settled = runtime.settle_blocked();
    assert_eq!(settled["runtime"]["ports_released"], true, "{settled}");
}

#[test]
#[ignore = "requires the explicitly selected desktop-linux Docker engine and image acquisition"]
fn compose_lost_up_response_reconciles_real_effects_after_manager_loss() {
    let mut runtime = ComposeRuntime::new();
    let directory = runtime
        .manager
        .project
        .parent()
        .unwrap()
        .join("tool-fixture");
    fs::create_dir(&directory).unwrap();
    let marker = directory.join("response-held");
    let installed = Command::new("which").arg("docker").output().unwrap();
    assert!(installed.status.success());
    let installed = String::from_utf8(installed.stdout).unwrap();
    let quote = |text: &str| format!("'{}'", text.replace('\'', "'\\''"));
    let real = quote(installed.trim());
    let script = format!(
        "#!/bin/sh\ncase \" $* \" in\n *\" up \"*)\n {real} \"$@\"\n result=$?\n if [ \"$result\" = 0 ]; then printf held > {}; sleep 60; fi\n exit \"$result\";;\n *) exec {real} \"$@\";;\nesac\n",
        quote(marker.to_str().unwrap())
    );
    let shim = directory.join("docker");
    fs::write(&shim, script).unwrap();
    fs::set_permissions(&shim, fs::Permissions::from_mode(0o700)).unwrap();
    let path = format!("{}:{}", directory.display(), std::env::var("PATH").unwrap());
    let output = command(&runtime.manager.root)
        .env("PATH", path)
        .args([
            "process",
            "run",
            "client",
            "--workspace",
            "acme",
            "--detach",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    let started: Value = serde_json::from_slice(&output.stdout).unwrap();
    let started = &started["data"];
    *runtime.1.lock().unwrap() = Some(started.clone());
    let deadline = Instant::now() + Duration::from_secs(30);
    while !marker.exists() {
        assert!(
            Instant::now() < deadline,
            "real up did not reach the lost-response window: {}",
            runtime.receipt_status()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let before = runtime.receipt_status();
    assert!(
        before["runtime"]["services"]["infrastructure"]["report"]["compose"]["containers"]
            .as_object()
            .is_none_or(serde_json::Map::is_empty)
    );
    runtime.0.manager.kill();
    // The next manager settles the unacknowledged creation by itself: it
    // removes every object labeled for the generation and keeps named volumes.
    runtime.0.manager.start();
    let after = runtime.wait_settled(Duration::from_secs(90));
    assert_eq!(after["executions"][0]["reason"], "interrupted", "{after}");
    let operation = runtime.call(&["operation", "show", node_id(started, "infrastructure")]);
    assert_ne!(
        operation["operation"]["phase"], "recovery_required",
        "{operation}"
    );
    assert!(
        after["runtime"]["services"]["infrastructure"]["report"]["compose"]["volumes"]
            .as_object()
            .is_some_and(|v| v.len() == 1)
    );
    assert_eq!(after["runtime"]["ports_released"], true);
}

/// A client Docker configuration at `config` with the Compose plugin and a
/// `fixture` context on the desktop-linux engine; returns that engine's endpoint.
fn fixture_docker_context(config: &Path) -> String {
    let plugins = Command::new("docker")
        .args(["info", "--format", "{{json .ClientInfo.Plugins}} "])
        .output()
        .unwrap();
    assert!(plugins.status.success());
    let plugins: Value = serde_json::from_slice(&plugins.stdout).unwrap();
    let plugin = plugins
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["Name"] == "compose")
        .unwrap()["Path"]
        .as_str()
        .unwrap();
    fs::create_dir_all(config.join("cli-plugins")).unwrap();
    symlink(plugin, config.join("cli-plugins/docker-compose")).unwrap();
    let inspected = Command::new("docker")
        .args(["context", "inspect", "desktop-linux"])
        .output()
        .unwrap();
    assert!(inspected.status.success());
    let inspected: Value = serde_json::from_slice(&inspected.stdout).unwrap();
    let endpoint = inspected[0]["Endpoints"]["docker"]["Host"]
        .as_str()
        .unwrap()
        .to_owned();
    let setting = format!("host={endpoint}");
    assert!(
        Command::new("docker")
            .args([
                "--config",
                config.to_str().unwrap(),
                "context",
                "create",
                "fixture",
                "--docker",
                &setting
            ])
            .output()
            .unwrap()
            .status
            .success()
    );
    endpoint
}

#[test]
#[ignore = "requires the explicitly selected desktop-linux Docker engine and image acquisition"]
fn compose_context_edits_cannot_redirect_cleanup_to_another_endpoint() {
    let runtime = ComposeRuntime::new();
    let home = runtime
        .manager
        .project
        .parent()
        .unwrap()
        .join("client-home");
    fs::create_dir(&home).unwrap();
    let config = home.join(".docker");
    let endpoint = fixture_docker_context(&config);
    let endpoint = endpoint.as_str();
    let recipe_path = runtime.manager.checkout.join("hub.yml");
    let mut recipe: Value = serde_json::from_slice(&fs::read(&recipe_path).unwrap()).unwrap();
    recipe["services"]["infrastructure"]["docker_context"] = json!("fixture");
    fs::write(&recipe_path, serde_json::to_vec(&recipe).unwrap()).unwrap();
    let output = command(&runtime.manager.root)
        .env("HOME", &home)
        .args([
            "process",
            "run",
            "client",
            "--workspace",
            "acme",
            "--detach",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    let accepted: Value = serde_json::from_slice(&output.stdout).unwrap();
    let started = runtime.settle(accepted["data"].clone());
    assert_eq!(started["operation"]["phase"], "succeeded", "{started}");
    let changed = format!("host=unix://{}", home.join("missing-engine.sock").display());
    assert!(
        Command::new("docker")
            .args([
                "--config",
                config.to_str().unwrap(),
                "context",
                "update",
                "fixture",
                "--docker",
                &changed
            ])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert_eq!(runtime.stop()["state"], "stopped");
    let plan = runtime.plan();
    assert_eq!(
        plan["services"]["infrastructure"]["compose"]["endpoint"],
        endpoint
    );
    let filter = format!(
        "label=io.canonic.hub.owner={}",
        plan["services"]["infrastructure"]["compose"]["owner"]
            .as_str()
            .unwrap()
    );
    let objects = docker(
        endpoint,
        &["container", "ls", "--all", "--filter", &filter, "--quiet"],
    );
    assert!(objects.status.success());
    assert_eq!(objects.stdout, [] as [u8; 0]);
}

#[test]
#[ignore = "requires the explicitly selected desktop-linux Docker engine and local image building"]
fn compose_ordered_files_profiles_local_builds_and_relative_binds_are_resolved() {
    let runtime = ComposeRuntime::new();
    let nested = runtime.manager.checkout.join("nested");
    fs::create_dir(&nested).unwrap();
    fs::create_dir(nested.join("build")).unwrap();
    fs::write(
        nested.join("build/Dockerfile"),
        "FROM busybox:1.37.0\nVOLUME /state /fixture-tmpfs\n",
    )
    .unwrap();
    fs::write(nested.join("config.txt"), "owned checkout input").unwrap();
    let mut model: Value = serde_saphyr::from_str(SOURCE).unwrap();
    model["services"]["database"]
        .as_object_mut()
        .unwrap()
        .remove("image");
    model["services"]["database"]["build"] = json!({"context":"./build","dockerfile":"Dockerfile"});
    model["services"]["database"]["tmpfs"] = json!(["/fixture-tmpfs:mode=700,size=1m"]);
    model["services"]["database"]["profiles"] = json!(["dev"]);
    model["services"]["database"]["volumes"].as_array_mut().unwrap().push(json!({"type":"bind","source":"./config.txt","target":"/fixture-config","read_only":true,"bind":{"create_host_path":false}}));
    model["services"]["optional"] =
        json!({"image":"busybox:1.37.0","profiles":["optional"],"command":["false"]});
    fs::write(
        nested.join("compose.yaml"),
        serde_json::to_vec(&model).unwrap(),
    )
    .unwrap();
    fs::write(
        nested.join("override.yaml"),
        "services:\n  database:\n    environment:\n      MERGED: from-override\n",
    )
    .unwrap();
    let recipe_path = runtime.manager.checkout.join("hub.yml");
    let mut recipe: Value = serde_json::from_slice(&fs::read(&recipe_path).unwrap()).unwrap();
    recipe["services"]["infrastructure"]["files"] =
        json!(["nested/compose.yaml", "nested/override.yaml"]);
    recipe["services"]["infrastructure"]["profiles"] = json!(["dev"]);
    fs::write(&recipe_path, serde_json::to_vec(&recipe).unwrap()).unwrap();
    let started = runtime.settled();
    assert_eq!(started["operation"]["phase"], "succeeded", "{started}");
    let mounts = runtime.exec(&["cat", "/proc/mounts"]);
    assert!(
        mounts.lines().any(|line| line
            .split_ascii_whitespace()
            .skip(1)
            .take(2)
            .eq(["/fixture-tmpfs", "tmpfs"])),
        "{mounts}"
    );
    assert_eq!(
        runtime.exec(&["cat", "/fixture-config"]),
        "owned checkout input"
    );
    assert_eq!(
        runtime.exec(&["printenv", "MERGED"]).trim(),
        "from-override"
    );
    assert_eq!(runtime.stop()["state"], "stopped");
    fs::write(
        nested.join("build/Dockerfile"),
        "THIS IS NOT A DOCKERFILE\n",
    )
    .unwrap();
    let failed = runtime.settled();
    assert_eq!(failed["operation"]["phase"], "failed", "{failed}");
    assert!(
        runtime.receipt_status()["runtime"]["failure"]
            .as_str()
            .unwrap()
            .contains("compose_build_failed")
    );
    assert_eq!(runtime.receipt_status()["runtime"]["ports_released"], true);
}

#[test]
#[ignore = "requires the explicitly selected desktop-linux Docker engine"]
fn compose_pull_failure_has_a_clean_scoped_outcome() {
    let runtime = ComposeRuntime::new();
    fs::write(
        runtime.manager.checkout.join("compose.yaml"),
        SOURCE.replace("busybox:1.37.0", "127.0.0.1:1/acme/hub-fixture:unavailable"),
    )
    .unwrap();
    let failed = runtime.settled();
    assert_eq!(failed["operation"]["phase"], "failed", "{failed}");
    let status = runtime.receipt_status();
    assert_eq!(status["state"], "stopped");
    assert_eq!(status["runtime"]["ports_released"], true);
    assert!(
        status["runtime"]["failure"]
            .as_str()
            .unwrap()
            .contains("compose_pull_failed")
    );
    let logs = runtime.call(&[
        "process",
        "logs",
        "-w",
        "acme",
        "--service",
        "infrastructure",
        "--stream",
        "stderr",
    ]);
    assert_ne!(logs["text"].as_str().unwrap(), "");
}

struct GitComposeRuntime(Runtime);
impl Drop for GitComposeRuntime {
    fn drop(&mut self) {
        let workspaces = self.0.call(&["workspace", "list"]);
        for workspace in workspaces["workspaces"].as_array().unwrap() {
            cleanup_runtime(&self.0, workspace["id"].as_str().unwrap());
        }
    }
}

fn fixture_git(root: &Path, args: &[&str]) {
    let output = Command::new("git")
        .current_dir(root)
        .args([
            "-c",
            "user.name=Acme",
            "-c",
            "user.email=dev@example.com",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
#[ignore = "requires the explicitly selected desktop-linux Docker engine and image acquisition"]
fn compose_managed_git_workspaces_share_committed_recipe_and_preserve_dirty_source() {
    let fixture = GitComposeRuntime(Runtime {
        manager: Manager::new(),
        roots: vec!["client".into()],
        owners: std::sync::Mutex::default(),
        requests: std::sync::atomic::AtomicUsize::new(10000),
    });
    let runtime = &fixture.0;
    let source = &runtime.manager.project;
    fs::write(
        source.join("hub.yml"),
        serde_json::to_vec(&recipe()).unwrap(),
    )
    .unwrap();
    fs::write(source.join("compose.yaml"), SOURCE).unwrap();
    fs::write(source.join("tracked"), "committed").unwrap();
    fs::write(source.join(".gitignore"), ".env\n").unwrap();
    fixture_git(source, &["init", "-b", "main"]);
    fixture_git(source, &["add", "."]);
    fixture_git(source, &["commit", "-m", "fixture"]);
    fs::write(source.join("tracked"), "staged source").unwrap();
    fixture_git(source, &["add", "tracked"]);
    fs::write(source.join("tracked"), "unstaged source").unwrap();
    fs::write(source.join(".env"), "SOURCE_SECRET=fixture-only\n").unwrap();
    fs::write(source.join("notes"), "untracked source").unwrap();
    let index = fs::read(source.join(".git/index")).unwrap();
    let mut statuses = Vec::new();
    for name in ["alpha", "beta"] {
        let checkout = runtime.manager.project.parent().unwrap().join(name);
        let created = settle(
            runtime,
            runtime.call(&[
                "--project",
                source.to_str().unwrap(),
                "workspace",
                "create",
                name,
                "--from",
                "HEAD",
                "--path",
                checkout.to_str().unwrap(),
                "--branch",
                name,
                "--no-wait",
            ]),
        );
        assert_eq!(created["operation"]["phase"], "succeeded", "{created}");
        assert!(!checkout.join(".env").exists());
        let started = settle(
            runtime,
            runtime.admit(
                name,
                &["client".into()],
                true,
                &std::collections::BTreeMap::new(),
            ),
        );
        assert_eq!(started["operation"]["phase"], "succeeded", "{started}");
        let status = runtime.call(&["workspace", "show", "-w", name]);
        assert_eq!(status["provider"], "git");
        let port = status["runtime"]["ports"]["DB_PORT"]["port"]
            .as_u64()
            .unwrap()
            .to_string();
        let deadline = Instant::now() + Duration::from_secs(5);
        while fs::read_to_string(checkout.join("client-port")).unwrap_or_default() != port {
            assert!(
                Instant::now() < deadline,
                "native client did not receive its container endpoint"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        statuses.push(status);
    }
    assert_eq!(statuses[0]["project_id"], statuses[1]["project_id"]);
    assert_ne!(
        statuses[0]["runtime"]["ports"]["DB_PORT"]["port"],
        statuses[1]["runtime"]["ports"]["DB_PORT"]["port"]
    );
    assert_ne!(
        statuses[0]["runtime"]["services"]["infrastructure"]["report"]["compose"]["volumes"],
        statuses[1]["runtime"]["services"]["infrastructure"]["report"]["compose"]["volumes"]
    );
    assert_eq!(fs::read(source.join(".git/index")).unwrap(), index);
    assert_eq!(
        fs::read_to_string(source.join("tracked")).unwrap(),
        "unstaged source"
    );
    assert_eq!(
        fs::read_to_string(source.join("notes")).unwrap(),
        "untracked source"
    );
    assert_eq!(
        fs::read_to_string(source.join(".env")).unwrap(),
        "SOURCE_SECRET=fixture-only\n"
    );
}

fn paused_client(runtime: &ComposeRuntime, operation: &str) -> (Child, PathBuf) {
    let directory = runtime
        .manager
        .project
        .parent()
        .unwrap()
        .join("planning-tool");
    fs::create_dir(&directory).unwrap();
    let marker = directory.join("waiting");
    let release = directory.join("release");
    let installed = Command::new("which").arg("docker").output().unwrap();
    assert!(installed.status.success());
    let installed = String::from_utf8(installed.stdout).unwrap();
    let quote = |text: &str| format!("'{}'", text.replace('\'', "'\\''"));
    let script = format!(
        "#!/bin/sh\ncase \" $* \" in\n *\" {operation} \"*) printf waiting > {}; while [ ! -f {} ]; do sleep 0.02; done;;\nesac\nexec {} \"$@\"\n",
        quote(marker.to_str().unwrap()),
        quote(release.to_str().unwrap()),
        quote(installed.trim())
    );
    let shim = directory.join("docker");
    fs::write(&shim, script).unwrap();
    fs::set_permissions(&shim, fs::Permissions::from_mode(0o700)).unwrap();
    let path = format!("{}:{}", directory.display(), std::env::var("PATH").unwrap());
    let mut client = command(&runtime.manager.root);
    client
        .env("PATH", path)
        .args(["process", "run", "client", "--workspace", "acme"]);
    if operation != "config" {
        client.arg("--detach");
    }
    let client = client.stdout(Stdio::piped()).spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while !marker.exists() {
        assert!(
            Instant::now() < deadline,
            "configuration did not reach the owned pause: {}",
            runtime.receipt_status()
        );
        std::thread::sleep(Duration::from_millis(30));
    }
    (client, release)
}

fn pause_tool(runtime: &ComposeRuntime, operation: &str) -> (Value, PathBuf) {
    let (client, release) = paused_client(runtime, operation);
    let output = client.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    let result = result["data"].clone();
    *runtime.1.lock().unwrap() = Some(result.clone());
    (result, release)
}

#[test]
#[ignore = "requires the explicitly selected desktop-linux Docker engine and image acquisition"]
fn compose_planning_freezes_source_and_disconnect_cancels_before_admission() {
    let runtime = ComposeRuntime::new();
    let (client, release) = paused_client(&runtime, "config");
    fs::write(runtime.manager.checkout.join("compose.yaml"), "invalid: [").unwrap();
    fs::write(release, "continue").unwrap();
    let running = runtime.wait(|s| s["state"] == "running");
    let execution = running["executions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["roots"]["client"].is_string())
        .unwrap()
        .clone();
    *runtime.1.lock().unwrap() = Some(runtime.call(&[
        "operation",
        "show",
        execution["operation_id"].as_str().unwrap(),
    ]));
    assert_eq!(runtime.stop()["state"], "stopped");
    let output = client.wait_with_output().unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap()["data"]["execution"]["phase"],
        "cancelled"
    );
    let cancelled = ComposeRuntime::new();
    let (mut client, release) = paused_client(&cancelled, "config");
    client.kill().unwrap();
    client.wait().unwrap();
    fs::write(release, "continue").unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let identity = raw_control(&cancelled.manager.root, "details", Value::Null, None);
        if identity["data"]["active_requests"]
            .as_u64()
            .is_some_and(|n| n <= 1)
        {
            break;
        }
        assert!(Instant::now() < deadline, "{identity}");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(cancelled.status()["state"], "stopped");
    assert!(
        cancelled.status()["executions"]
            .as_array()
            .is_none_or(Vec::is_empty)
    );
    assert!(!cancelled.manager.checkout.join("client-port").exists());
}

#[test]
#[ignore = "requires the explicitly selected desktop-linux Docker engine"]
fn compose_same_name_foreign_resources_are_never_adopted_by_project_labels() {
    for kind in ["volume", "network"] {
        let runtime = ComposeRuntime::new();
        let (accepted, release) = pause_tool(&runtime, "network ls");
        let plan = runtime.plan();
        let compose = &plan["services"]["infrastructure"]["compose"];
        let endpoint = compose["endpoint"].as_str().unwrap();
        let name = compose["model"][if kind == "volume" {
            "volumes"
        } else {
            "networks"
        }]
        .as_object()
        .unwrap()
        .values()
        .next()
        .unwrap()["name"]
            .as_str()
            .unwrap();
        let token = node_id(&accepted, "infrastructure");
        let label = format!("io.canonic.hub.fixture={token}");
        let created = docker(endpoint, &[kind, "create", "--label", &label, name]);
        assert!(created.status.success());
        let inspected = docker(endpoint, &[kind, "inspect", name]);
        assert!(inspected.status.success());
        let inspected: Value = serde_json::from_slice(&inspected.stdout).unwrap();
        let foreign = ForeignResource {
            endpoint: endpoint.into(),
            engine: compose["engine"].as_str().unwrap().into(),
            kind,
            id: inspected[0][if kind == "volume" { "Name" } else { "Id" }]
                .as_str()
                .unwrap()
                .into(),
            created: inspected[0][if kind == "volume" {
                "CreatedAt"
            } else {
                "Created"
            }]
            .clone(),
            token: token.into(),
        };
        fs::write(release, "continue").unwrap();
        let result = runtime.settle(accepted);
        assert_eq!(result["operation"]["phase"], "failed", "{result}");
        let status = runtime.receipt_status();
        assert_eq!(status["state"], "stopped");
        assert_eq!(status["runtime"]["ports_released"], true);
        assert!(
            docker(endpoint, &[kind, "inspect", &foreign.id])
                .status
                .success()
        );
        let filter = format!(
            "label=io.canonic.hub.owner={}",
            compose["owner"].as_str().unwrap()
        );
        let containers = docker(
            endpoint,
            &["container", "ls", "--all", "--filter", &filter, "--quiet"],
        );
        assert!(containers.status.success());
        assert_eq!(containers.stdout, [] as [u8; 0]);
        drop(foreign);
    }
}

#[test]
#[ignore = "requires the explicitly selected desktop-linux Docker engine and image acquisition"]
fn compose_replaced_service_storage_preserves_foreign_files_until_restored() {
    let runtime = ComposeRuntime::new();
    assert_eq!(runtime.settled()["operation"]["phase"], "succeeded");
    let before = runtime.receipt_status();
    let plan = runtime.plan();
    let directory = Path::new(before["runtime"]["plan_path"].as_str().unwrap())
        .parent()
        .unwrap()
        .join("infrastructure");
    let saved = runtime
        .manager
        .project
        .parent()
        .unwrap()
        .join("saved-service");
    fs::rename(&directory, &saved).unwrap();
    let replacement = runtime
        .manager
        .root
        .parent()
        .unwrap()
        .join("foreign-service");
    let mut swapped = ServiceSwap {
        directory: directory.clone(),
        saved,
        replacement: replacement.clone(),
        restored: false,
    };
    fs::create_dir(&directory).unwrap();
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
    let foreign = directory.join("report.json");
    fs::write(&foreign, "foreign private file").unwrap();
    fs::set_permissions(&foreign, fs::Permissions::from_mode(0o600)).unwrap();
    // The driver may observe the replaced directory before this stop arrives;
    // then stop is refused as recovery_required. Both orderings must preserve
    // the foreign file and stay blocked until the storage is restored.
    let stop = command(&runtime.manager.root)
        .args(["process", "stop", "-w", "acme"])
        .output()
        .unwrap();
    let stop: Value = serde_json::from_slice(&stop.stdout).unwrap();
    assert!(
        stop["ok"] == true || stop["error"]["code"] == "recovery_required",
        "{stop}"
    );
    runtime.wait(|s| s["state"] == "recovery_required");
    let guard = &before["runtime"]["services"]["infrastructure"]["guard"];
    let deadline = Instant::now() + Duration::from_secs(20);
    while libproc::proc_pid::pidinfo::<libproc::bsd_info::BSDInfo>(
        i32::try_from(guard["pid"].as_u64().unwrap()).unwrap(),
        0,
    )
    .is_ok_and(|p| {
        p.pbi_status != 5
            && Some(p.pbi_start_tvsec) == guard["birth_seconds"].as_u64()
            && Some(p.pbi_start_tvusec) == guard["birth_micros"].as_u64()
    }) {
        assert!(
            Instant::now() < deadline,
            "guard did not refuse replaced storage"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(
        fs::read_to_string(&foreign).unwrap(),
        "foreign private file"
    );
    // An ordinary mutating command while the storage is replaced stays blocked.
    let _ = command(&runtime.manager.root)
        .args(["process", "stop", "-w", "acme"])
        .output()
        .unwrap();
    assert_eq!(runtime.receipt_status()["state"], "recovery_required");
    assert_eq!(
        fs::read_to_string(&foreign).unwrap(),
        "foreign private file"
    );
    swapped.restore();
    runtime.settle_blocked();
    assert_eq!(
        fs::read_to_string(replacement.join("report.json")).unwrap(),
        "foreign private file"
    );
    assert_eq!(
        runtime.plan()["services"]["infrastructure"]["compose"]["engine"],
        plan["services"]["infrastructure"]["compose"]["engine"]
    );
}
