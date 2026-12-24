//! Real cross-project port coordination, environment isolation and bind conflicts.

use super::*;
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;

fn web(script: &str) -> Value {
    json!({"kind":"process","command":[node(),"-e",script],"ports":{"HTTP_PORT":{"protocol":"tcp"}},"ready":{"tcp":{"port":"HTTP_PORT"},"timeout_ms":3000}})
}

#[test]
fn dynamic_services_leave_later_selected_fixed_ports_available() {
    let probe = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let fixed = probe.local_addr().unwrap().port();
    drop(probe);
    let runtime = Runtime::new(json!({"version":2,"services":{
        "a-dynamic":{"kind":"process","command":[node(),"-e",
            "require('net').createServer().listen(Number(process.env.DYNAMIC_PORT),'127.0.0.1')"],
            "ports":{"DYNAMIC_PORT":{"protocol":"tcp"}},"ready":{"tcp":{"port":"DYNAMIC_PORT"}}},
        "z-fixed":{"kind":"process","command":[node(),"-e",
            "require('net').createServer().listen(Number(process.env.FIXED_PORT),'127.0.0.1')"],
            "ports":{"FIXED_PORT":{"protocol":"tcp","fixed":fixed}},"ready":{"tcp":{"port":"FIXED_PORT"}}}
    }}));
    assert_eq!(runtime.start()["operation"]["phase"], "succeeded");
    let status = runtime.status();
    assert_eq!(status["runtime"]["ports"]["FIXED_PORT"]["port"], fixed);
    assert_ne!(status["runtime"]["ports"]["DYNAMIC_PORT"]["port"], fixed);
    assert_eq!(runtime.stop()["state"], "stopped");
}

fn recipe() -> Value {
    let script = r"const fs=require('fs'),p=require('path'),e=process.env;
for(const key of ['HUB_CONFIG_DIR','HUB_DATA_DIR','HUB_CACHE_DIR','TMPDIR']) {
 const file=p.join(e[key],'counter');fs.writeFileSync(file,String(Number(fs.existsSync(file)?fs.readFileSync(file):0)+1));
}
fs.writeFileSync('effective.json',JSON.stringify(e));
require('http').createServer((q,r)=>r.end(e.HUB_WORKSPACE_ID)).listen(Number(e.HTTP_PORT),'127.0.0.1');";
    json!({"version":2,"env":{"PRIVATE_VALUE":"acme-secret","CONFIG_REFERENCE":"${hub.paths.config}","XDG_DATA_HOME":"${hub.paths.data}"},"services":{"web":web(script)},"commands":{"client":{"depends_on":{"web":"ready"},"command":[node(),"-e","require('fs').writeFileSync('client.json',JSON.stringify(process.env));"]}}})
}

#[test]
fn two_projects_have_independent_endpoints_state_and_restart_environments() {
    let a = Runtime::new(recipe());
    let b = Runtime::new(recipe());
    for runtime in [&a, &b] {
        let started = runtime.start();
        assert_eq!(started["operation"]["phase"], "succeeded", "{started}");
    }
    let read = |r: &Runtime, name: &str| -> Value {
        serde_json::from_slice(&fs::read(r.manager.checkout.join(name)).unwrap()).unwrap()
    };
    let ae = read(&a, "effective.json");
    let be = read(&b, "effective.json");
    assert_ne!(ae["HTTP_PORT"], be["HTTP_PORT"]);
    assert_eq!(ae["HOME"], std::env::var("HOME").unwrap());
    assert_eq!(ae["CONFIG_REFERENCE"], ae["HUB_CONFIG_DIR"]);
    // The caller's XDG folders are borrowed unless the recipe opts a key in.
    assert_eq!(
        ae["XDG_CONFIG_HOME"],
        std::env::var("XDG_CONFIG_HOME").unwrap()
    );
    assert_eq!(ae["XDG_DATA_HOME"], ae["HUB_DATA_DIR"]);
    for key in [
        "HUB_PROJECT_ID",
        "HUB_WORKSPACE_ID",
        "HUB_GENERATION_ID",
        "HTTP_PORT",
        "HUB_DATA_DIR",
        "TMPDIR",
    ] {
        assert_ne!(ae[key], be[key]);
    }
    for env in [&ae, &be] {
        for key in ["HUB_CONFIG_DIR", "HUB_DATA_DIR", "HUB_CACHE_DIR", "TMPDIR"] {
            assert_eq!(
                fs::read_to_string(Path::new(env[key].as_str().unwrap()).join("counter")).unwrap(),
                "1"
            );
        }
        assert_eq!(env["TMPDIR"], env["TMP"]);
        assert_eq!(env["TMPDIR"], env["TEMP"]);
    }
    let client = a.call(&["process", "run", "client", "--workspace", "acme"]);
    assert_eq!(client["execution"]["phase"], "succeeded");
    let ce = read(&a, "client.json");
    for key in [
        "HUB_WORKSPACE_ID",
        "HTTP_PORT",
        "HUB_DATA_DIR",
        "XDG_DATA_HOME",
    ] {
        assert_eq!(ae[key], ce[key]);
    }
    for key in ["HUB_GENERATION_ID", "TMPDIR"] {
        assert_ne!(ae[key], ce[key]);
    }

    let first = a.status();
    assert_eq!(first["runtime"]["endpoints"]["HTTP_PORT"], "verified");
    assert!(!first.to_string().contains("acme-secret"));
    let shared = a.start();
    assert_eq!(shared["execution"]["roots"]["web"], ae["HUB_GENERATION_ID"]);
    assert_eq!(a.stop()["state"], "stopped");
    assert_eq!(a.start()["operation"]["phase"], "succeeded");
    let restarted = read(&a, "effective.json");
    for key in ["HTTP_PORT", "TMPDIR", "HUB_GENERATION_ID"] {
        assert_ne!(ae[key], restarted[key]);
    }
    for key in [
        "HUB_PROJECT_ID",
        "HUB_WORKSPACE_ID",
        "HUB_CHECKOUT",
        "HUB_CONFIG_DIR",
        "HUB_DATA_DIR",
        "HUB_CACHE_DIR",
    ] {
        assert_eq!(ae[key], restarted[key]);
    }
    assert_eq!(
        fs::read_to_string(Path::new(restarted["HUB_DATA_DIR"].as_str().unwrap()).join("counter"))
            .unwrap(),
        "2"
    );
    assert_eq!(b.status()["state"], "running");
    assert_eq!(a.stop()["state"], "stopped");
    assert_eq!(b.stop()["state"], "stopped");
}

fn racing(fixed: Option<u16>) -> Runtime {
    let mut service =
        web("require('net').createServer().listen(Number(process.env.HTTP_PORT),'127.0.0.1');");
    service["ownership"] = json!("strict");
    racing_service(service, fixed)
}

fn racing_service(mut service: Value, fixed: Option<u16>) -> Runtime {
    let setup = r"const fs=require('fs'),e=process.env,g=e.HUB_GENERATION_ID;
fs.writeFileSync('allocation-pending-'+g,JSON.stringify(e));fs.renameSync('allocation-pending-'+g,'allocation-'+g);
const t=setInterval(()=>{if(fs.existsSync('go-'+g)){clearInterval(t);}},10);";
    service["depends_on"] = json!({"setup":"completed"});
    if let Some(port) = fixed {
        service["ports"]["HTTP_PORT"]["fixed"] = json!(port);
    }
    Runtime::new(
        json!({"version":2,"commands":{"setup":{"command":[node(),"-e",setup],"timeout_ms":10000}},"services":{"web":service}}),
    )
}

#[test]
fn default_ownership_refuses_a_known_foreign_listener() {
    let runtime = racing_service(web("setInterval(() => {}, 1000)"), None);
    let (accepted, setup, environment) = pending_allocation(&runtime);
    let number = environment["HTTP_PORT"]
        .as_str()
        .unwrap()
        .parse::<u16>()
        .unwrap();
    let listener = TcpListener::bind(("127.0.0.1", number)).unwrap();
    go(&runtime, &setup);
    let started = runtime.settled(accepted);
    assert_eq!(started["operation"]["phase"], "failed", "{started}");
    assert!(
        started.to_string().contains("port_conflict:HTTP_PORT"),
        "{started}"
    );
    runtime.wait(|status| status["state"] == "stopped");
    assert!(TcpListener::bind(("127.0.0.1", number)).is_err());
    drop(listener);
}

fn allocation(runtime: &Runtime, generation: &str) -> Value {
    let file = runtime
        .manager
        .checkout
        .join(format!("allocation-{generation}"));
    let deadline = Instant::now() + Duration::from_secs(10);
    while !file.exists() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(20));
    }
    serde_json::from_slice(&fs::read(file).unwrap()).unwrap()
}

fn go(runtime: &Runtime, generation: &str) {
    fs::write(
        runtime.manager.checkout.join(format!("go-{generation}")),
        b"go",
    )
    .unwrap();
}

fn pending_allocation(runtime: &Runtime) -> (Value, String, Value) {
    let accepted = runtime.begin();
    let run = runtime.saved_node(&accepted, "web");
    let plan: Value = serde_json::from_slice(
        &fs::read(run["plan_path"].as_str().unwrap()).unwrap_or_else(|_| {
            // A prepared dependent has no on-disk guard plan until its initializer completes.
            let state = committed_state(&runtime.manager.root);
            serde_json::to_vec(
                &state["node_plans"][accepted["execution"]["roots"]["web"].as_str().unwrap()],
            )
            .unwrap()
        }),
    )
    .unwrap();
    let state = committed_state(&runtime.manager.root);
    let setup = state["executions"]["instances"]
        .as_object()
        .unwrap()
        .iter()
        .find(|(_, node)| {
            node["creator_execution"] == accepted["execution"]["id"] && node["target"] == "setup"
        })
        .unwrap()
        .0
        .clone();
    allocation(runtime, &setup);
    (
        accepted,
        setup,
        plan["services"]["web"]["command"]["environment"].clone(),
    )
}

#[test]
fn bind_race_fails_the_exact_execution_and_explicit_rerun_keeps_history() {
    let runtime = racing(None);
    let (accepted, setup, before) = pending_allocation(&runtime);
    let foreign = TcpListener::bind((
        "127.0.0.1",
        before["HTTP_PORT"]
            .as_str()
            .unwrap()
            .parse::<u16>()
            .unwrap(),
    ))
    .unwrap();
    go(&runtime, &setup);
    let failed = runtime.settled(accepted.clone());
    assert_eq!(failed["operation"]["phase"], "failed", "{failed}");
    runtime.wait(|s| s["state"] == "stopped");
    assert!(foreign.local_addr().is_ok());
    let (next, setup, after) = pending_allocation(&runtime);
    assert_ne!(before["HTTP_PORT"], after["HTTP_PORT"]);
    assert_ne!(before["TMPDIR"], after["TMPDIR"]);
    assert_eq!(before["HUB_DATA_DIR"], after["HUB_DATA_DIR"]);
    go(&runtime, &setup);
    assert_eq!(runtime.settled(next)["operation"]["phase"], "succeeded");
    assert_eq!(
        runtime.call(&[
            "operation",
            "show",
            accepted["operation"]["id"].as_str().unwrap()
        ])["operation"]["phase"],
        "failed"
    );
    assert_eq!(runtime.stop()["state"], "stopped");
}

#[test]
fn a_failed_bind_never_launches_a_replacement_without_an_explicit_request() {
    let runtime = racing(None);
    let (accepted, setup, env) = pending_allocation(&runtime);
    let foreign = TcpListener::bind((
        "127.0.0.1",
        env["HTTP_PORT"].as_str().unwrap().parse::<u16>().unwrap(),
    ))
    .unwrap();
    go(&runtime, &setup);
    assert_eq!(runtime.settled(accepted)["operation"]["phase"], "failed");
    let stopped = runtime.wait(|s| s["state"] == "stopped");
    assert_eq!(stopped["executions"].as_array().unwrap().len(), 1);
    assert_eq!(stopped["instances"].as_array().unwrap().len(), 2);
    assert!(foreign.local_addr().is_ok());
}

#[test]
fn exec_health_cannot_hide_wrong_ports_or_wildcard_exposure() {
    for address in ["127.0.0.1", "0.0.0.0"] {
        let port = if address == "127.0.0.1" {
            "0"
        } else {
            "Number(process.env.HTTP_PORT)"
        };
        let mut service = web(&format!(
            "require('net').createServer().listen({port},'{address}');"
        ));
        service["ready"] = json!({"exec":{"command":["/usr/bin/true"]},"timeout_ms":600});
        let runtime = Runtime::new(json!({"version":2,"services":{"web":service}}));
        assert_eq!(runtime.start()["operation"]["phase"], "failed");
        let stopped = runtime.status();
        assert_eq!(stopped["state"], "stopped");
        assert!(
            stopped["instances"]
                .as_array()
                .unwrap()
                .iter()
                .all(|node| node["phase"] == "stopped")
        );
    }
}

#[test]
fn fixed_conflicts_and_application_errors_do_not_retry() {
    let reserved = TcpListener::bind("127.0.0.1:0").unwrap();
    let number = reserved.local_addr().unwrap().port();
    let runtime = racing(Some(number));
    let refused = command(&runtime.manager.root)
        .args(["process", "run", "web", "--workspace", "acme", "--detach"])
        .output()
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&refused.stdout).unwrap()["error"]["code"],
        "port_unavailable"
    );
    assert!(
        runtime.status()["executions"]
            .as_array()
            .is_none_or(Vec::is_empty)
    );
    drop(reserved);
    let (accepted, setup, env) = pending_allocation(&runtime);
    assert_eq!(env["HTTP_PORT"], number.to_string());
    let foreign = TcpListener::bind(("127.0.0.1", number)).unwrap();
    go(&runtime, &setup);
    assert_eq!(runtime.settled(accepted)["operation"]["phase"], "failed");
    let stopped = runtime.wait(|s| s["state"] == "stopped");
    assert_eq!(stopped["executions"].as_array().unwrap().len(), 1);
    assert!(foreign.local_addr().is_ok());
    drop(foreign);
    let mut service = web("process.exit(7)");
    service["ports"]["HTTP_PORT"]["fixed"] = json!(number);
    let failed = Runtime::new(json!({"version":2,"services":{"web":service}}));
    assert_eq!(failed.start()["operation"]["phase"], "failed");
    assert_eq!(failed.status()["executions"].as_array().unwrap().len(), 1);
}

#[test]
fn endpoint_loss_degrades_without_retry_and_a_symlinked_data_path_refuses() {
    let runtime = Runtime::new(
        json!({"version":2,"services":{"web":web("const fs=require('fs'),s=require('net').createServer();s.listen(Number(process.env.HTTP_PORT),'127.0.0.1');const t=setInterval(()=>{if(fs.existsSync('close')){s.close();clearInterval(t);setInterval(()=>{},1000)}},20);")}}),
    );
    let start = runtime.start();
    assert_eq!(start["operation"]["phase"], "succeeded");
    let state = runtime.status();
    let data = PathBuf::from(state["paths"]["data"]["path"].as_str().unwrap());
    let generation = state["instances"][0]["id"].clone();
    fs::write(runtime.manager.checkout.join("close"), b"close").unwrap();
    // A closed listener is lost readiness: the same generation degrades and
    // keeps its process; nothing is relaunched.
    let degraded = runtime.wait(|s| s["state"] == "degraded");
    assert_eq!(degraded["instances"][0]["id"], generation, "{degraded}");
    assert_eq!(degraded["instances_total"], 1, "{degraded}");
    assert_eq!(degraded["runtime"]["services"]["web"]["phase"], "unhealthy");
    assert_eq!(runtime.stop()["state"], "stopped");
    let saved = data.with_extension("saved");
    fs::rename(&data, &saved).unwrap();
    std::os::unix::fs::symlink(&runtime.manager.checkout, &data).unwrap();
    assert_eq!(runtime.status()["state"], "recovery_required");
    let refused = command(&runtime.manager.root)
        .args(["process", "run", "web", "--workspace", "acme", "--detach"])
        .output()
        .unwrap();
    assert!(!refused.status.success());
    fs::remove_file(&data).unwrap();
    fs::rename(saved, data).unwrap();
    assert_eq!(runtime.status()["state"], "stopped");
    let data = PathBuf::from(state["paths"]["data"]["path"].as_str().unwrap());
    let saved = data.with_extension("saved");
    fs::rename(&data, &saved).unwrap();
    fs::create_dir(&data).unwrap();
    fs::set_permissions(&data, fs::Permissions::from_mode(0o700)).unwrap();
    // A directory at the data path is the data folder: Hub records folders by
    // path, not identity, so a run proceeds there.
    let admitted = command(&runtime.manager.root)
        .args(["process", "run", "web", "--workspace", "acme", "--detach"])
        .output()
        .unwrap();
    let admitted: Value = serde_json::from_slice(&admitted.stdout).unwrap();
    assert_eq!(admitted["ok"], true, "{admitted}");
    assert_eq!(runtime.stop()["state"], "stopped");
    fs::remove_dir_all(&data).unwrap();
    fs::rename(saved, data).unwrap();
}

#[test]
fn manager_loss_retains_host_leases_until_the_next_owner_settles_them() {
    let mut runtime = Runtime::new(
        json!({"version":2,"services":{"web":web("require('net').createServer().listen(Number(process.env.HTTP_PORT),'127.0.0.1');")}}),
    );
    let start = runtime.start();
    assert_eq!(start["operation"]["phase"], "succeeded");
    let lease = runtime.status()["runtime"]["ports"]["HTTP_PORT"].clone();
    let marker = PathBuf::from(lease["directory"]["path"].as_str().unwrap())
        .join(format!("tcp-127.0.0.1-{}.json", lease["port"]));
    runtime.manager.kill();
    // Inspection releases nothing: the lease stays until an owner verifies
    // the generation's absence.
    assert!(marker.exists());
    assert_ne!(runtime.status()["state"], "recovery_required");
    assert!(marker.exists());
    runtime.manager.start();
    let deadline = Instant::now() + Duration::from_secs(15);
    while marker.exists() || runtime.status()["state"] != "stopped" {
        assert!(Instant::now() < deadline, "{}", runtime.status());
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        runtime.saved_node(&start, "web")["ports_released"]
            .as_bool()
            .unwrap()
    );
}

/// Copies regular files and folders, as a user's recursive copy does.
fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    fs::set_permissions(to, fs::metadata(from).unwrap().permissions()).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let kind = entry.file_type().unwrap();
        if kind.is_dir() {
            copy_tree(&entry.path(), &to.join(entry.file_name()));
        } else if kind.is_file() {
            fs::copy(entry.path(), to.join(entry.file_name())).unwrap();
        }
    }
}

#[test]
fn settling_a_copy_leaves_the_original_running_with_its_leases() {
    settle_copy(false);
}

#[test]
fn recovery_waits_for_a_live_controller_even_when_the_new_owner_holds_the_locks() {
    settle_copy(true);
}

fn settle_copy(contested: bool) {
    let runtime = Runtime::new(
        json!({"version":2,"services":{"web":web("require('net').createServer().listen(Number(process.env.HTTP_PORT),'127.0.0.1');")}}),
    );
    let start = runtime.start();
    assert_eq!(start["operation"]["phase"], "succeeded");
    let lease = runtime.status()["runtime"]["ports"]["HTTP_PORT"].clone();
    let marker = PathBuf::from(lease["directory"]["path"].as_str().unwrap())
        .join(format!("tcp-127.0.0.1-{}.json", lease["port"]));
    let run = runtime.saved_node(&start, "web");
    let guard = run["services"]["web"]["guard"].clone();
    // Copy the project with its sibling checkout while the service runs.
    let group = runtime.manager.project.parent().unwrap();
    let copy = group.join("copy");
    for folder in [&runtime.manager.project, &runtime.manager.checkout] {
        copy_tree(folder, &copy.join(folder.file_name().unwrap()));
    }
    let copied = copy.join("project/.hub/local/state");
    if contested {
        // Keep the real controller receipt, but hold the replacement lock
        // so the second manager cannot identify a copy from the file alone.
        let plan = Path::new(run["plan_path"].as_str().unwrap());
        let relative = plan
            .strip_prefix(runtime.manager.root.canonicalize().unwrap())
            .unwrap();
        let service = copied.join(relative).with_file_name("web");
        let lock = fs::File::open(service.join("guard.lock")).unwrap();
        lock.try_lock().unwrap();
        let _ = command(&copied)
            .args(["process", "stop", "-w", "acme"])
            .output()
            .unwrap();
        let held = committed_state(&copied)["runs"][node_id(&start, "web")].clone();
        assert_eq!(held["cleanup_errors"], json!(["controller_active"]));
        assert!(held.get("ports_released").is_none());
        assert_eq!(held["ports"], run["ports"]);
        assert!(marker.exists());
        assert_eq!(runtime.status()["state"], "running");
        drop(lock);
    }
    // With the copy verified, the new owner can settle its records without
    // touching the original's guard or lease.
    let _ = command(&copied)
        .args(["process", "stop", "-w", "acme"])
        .output()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let status = call(&copied, &["workspace", "show", "-w", "acme"]);
        if !contested {
            assert_ne!(status["data"]["state"], "recovery_required", "{status}");
        }
        if status["data"]["state"] == "stopped" {
            break;
        }
        assert!(Instant::now() < deadline, "{status}");
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = command(&copied).args(["manager", "stop"]).output();
    // The original keeps its guard, its service and its host lease.
    assert!(marker.exists());
    let original = runtime.status();
    assert_eq!(original["state"], "running", "{original}");
    assert_eq!(
        runtime.saved_node(&start, "web")["services"]["web"]["guard"],
        guard
    );
    assert_eq!(runtime.stop()["state"], "stopped");
    assert!(!marker.exists());
}

#[test]
fn replaced_lease_is_preserved_until_its_matching_receipt_returns() {
    let runtime = Runtime::new(
        json!({"version":2,"services":{"web":web("require('net').createServer().listen(Number(process.env.HTTP_PORT),'127.0.0.1');")}}),
    );
    let started = runtime.start();
    assert_eq!(started["operation"]["phase"], "succeeded");
    let lease = runtime.status()["runtime"]["ports"]["HTTP_PORT"].clone();
    let marker = PathBuf::from(lease["directory"]["path"].as_str().unwrap())
        .join(format!("tcp-127.0.0.1-{}.json", lease["port"]));
    let original = fs::read(&marker).unwrap();
    let mut replacement: Value = serde_json::from_slice(&original).unwrap();
    replacement["token"] = json!("00000000000000000000000000000000");
    fs::write(&marker, replacement.to_string()).unwrap();
    let output = command(&runtime.manager.root)
        .args(["process", "stop", "-w", "acme"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stopped = runtime.wait(|s| s["state"] == "recovery_required");
    let failed = runtime.saved_node(&started, "web");
    let preserved = fs::read(&marker).unwrap();
    // A read retries nothing: the blocked record and the foreign marker stay.
    assert_eq!(runtime.status()["state"], "recovery_required");
    assert_eq!(fs::read(&marker).unwrap(), preserved);
    // Restore only this fixture's exact marker so cleanup remains possible even
    // when a following assertion fails. The product must never do this adoption.
    fs::write(&marker, &original).unwrap();
    // The next mutating command retries the blocked release, which now
    // matches its receipt.
    let next = command(&runtime.manager.root)
        .args(["process", "stop", "-w", "acme"])
        .output()
        .unwrap();
    let next: Value = serde_json::from_slice(&next.stdout).unwrap();
    assert_ne!(next["error"]["code"], "recovery_required", "{next}");
    assert_eq!(stopped["state"], "recovery_required", "{stopped}");
    assert_eq!(
        serde_json::from_slice::<Value>(&preserved).unwrap(),
        replacement
    );
    assert_eq!(failed["cleanup_errors"], json!(["port_lease_mismatch"]));
    assert_eq!(
        stopped["runtime"]["services"]["web"]["report"]["cleaned"],
        true
    );
    runtime.wait(|s| s["state"] == "stopped");
    assert_eq!(runtime.status()["state"], "stopped");
    assert!(!marker.exists());
}
