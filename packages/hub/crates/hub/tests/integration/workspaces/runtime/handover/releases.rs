//! Published images and independently compiled release identities in an owned installation.
use super::super::routing::{Routed, frame, request, websocket};
use super::*;

fn publish(binary: &Path, installed: &Path) -> PathBuf {
    let next = installed.with_extension("next");
    fs::copy(binary, &next).unwrap();
    fs::rename(next, installed).unwrap();
    let output = Command::new(installed)
        .arg("__mcp-installation")
        .arg(installed)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let receipt: Value =
        serde_json::from_slice(&fs::read(installed.with_extension("mcp-update.json")).unwrap())
            .unwrap();
    PathBuf::from(receipt["image"].as_str().unwrap())
}

fn install_initial_manager(runtime: &mut Runtime, binary: &Path) -> PathBuf {
    runtime.manager.stop();
    let installed = runtime.manager.temp().canonicalize().unwrap().join("hub");
    let image = publish(binary, &installed);
    runtime.manager.child = Some(
        Command::new(image)
            // The fixture holds its own ownership lease, even inside a Hub session.
            .env_remove("_HUB_SESSION_OWNER")
            .envs(scope_env(&runtime.manager.root))
            .args(project_args(&runtime.manager.root))
            .args(["manager", "start"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("initialize release fixture"),
    );
    wait_ready(&runtime.manager.root, runtime.manager.child.as_mut());
    installed
}

#[test]
fn handover_published_image_accepts_its_installed_anchor_and_preserves_work() {
    let mut runtime = Runtime::new(
        json!({"version":2,"services":{"worker":{"kind":"process","command":["/bin/sleep","300"]}}}),
    );
    let installed = install_initial_manager(&mut runtime, Path::new(env!("CARGO_BIN_EXE_hub")));
    let before = stable(&runtime);
    let attempt = fresh_id();
    let reply = prepare(&runtime, &installed, &attempt);
    assert!(reply["code"].is_null(), "{reply}");
    await_replacement(&runtime, &attempt);
    let manager = runtime.call(&["manager", "status"]);
    assert_eq!(manager["handover"]["id"], attempt);
    assert!(
        manager["blockers_total"]
            .as_u64()
            .is_some_and(|total| total >= 2),
        "{manager}"
    );
    assert_eq!(
        runtime.status()["runtime"]["services"]["worker"]["report"]["application"],
        before["runtime"]["services"]["worker"]["report"]["application"]
    );
    fs::write(&installed, b"unpublished replacement").unwrap();
    let refused = fresh_id();
    assert!(prepare(&runtime, &installed, &refused)["code"].is_null());
    await_deferral(&runtime, "installed executable differs from its receipt");
    assert_eq!(runtime.stop()["state"], "stopped");
    runtime.manager.stop();
    // The child handle belongs to the predecessor. Wait for the successor
    // to release its manager lease after acknowledging shutdown.
    let root =
        canonic_supervisor_kit::endpoint::Root::explicit(endpoints(&runtime.manager.root)).unwrap();
    let until = Instant::now() + Duration::from_secs(5);
    while root.leased().unwrap() {
        assert!(
            Instant::now() < until,
            "successor retained the manager lease"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    runtime.manager.start();
    let retained = runtime.call(&["manager", "status"]);
    assert_eq!(retained["handover"]["id"], refused);
    assert_eq!(retained["handover"]["phase"], "deferred");
    assert_eq!(retained["handover"]["current"], false);
}

fn await_deferral(runtime: &Runtime, message: &str) {
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = progress(runtime)
            && status["phase"] == "deferred"
        {
            assert_eq!(status["error"]["message"], message);
            return;
        }
        assert!(Instant::now() < until, "handover did not defer");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
#[ignore = "requires HUB_TEST_HANDOVER_PREDECESSOR pointing to a compatible historical debug build"]
fn handover_legacy_pinned_manager_serves_new_cli_shell_after_path_deferral() {
    let historical = PathBuf::from(std::env::var_os("HUB_TEST_HANDOVER_PREDECESSOR").unwrap());
    let mut runtime = Runtime::new(
        json!({"version":2,"services":{"worker":{"kind":"process","command":["/bin/sleep","300"]}}}),
    );
    let isolated = Command::new(&historical)
        .envs(scope_env(&runtime.manager.root))
        .args(project_args(&runtime.manager.root))
        .args(["--json", "manager", "status"])
        .output()
        .unwrap();
    let isolated: Value = serde_json::from_slice(&isolated.stdout).unwrap();
    let fixture = runtime.call(&["manager", "status"]);
    assert_eq!(
        isolated["data"]["manager_id"], fixture["manager_id"],
        "the historical executable must honor HUB_TEST_USER_DIR, which requires a debug build"
    );
    let installed = install_initial_manager(&mut runtime, &historical);
    publish(Path::new(env!("CARGO_BIN_EXE_hub")), &installed);
    let before = stable(&runtime);
    let manager = runtime.call(&["manager", "status"]);
    assert!(
        manager["blockers_total"]
            .as_u64()
            .is_some_and(|total| total >= 2),
        "{manager}"
    );
    // Establish the path refusal while the predecessor's only execution is
    // stable. An offer after a shell opens can independently defer while its
    // guard starts, before the historical manager checks the candidate path.
    let refusal = fresh_id();
    assert!(prepare(&runtime, &installed, &refusal)["code"].is_null());
    await_deferral(&runtime, "candidate is outside this Hub installation");
    assert_eq!(
        runtime.call(&["manager", "status"])["handover"]["id"],
        refusal
    );
    for _ in 0..2 {
        let output = Command::new(&installed)
            .envs(scope_env(&runtime.manager.root))
            .args(project_args(&runtime.manager.root))
            .args(["-w", "acme", "--", "/bin/sh", "-c", "printf shell-ready"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(output.stdout, b"shell-ready");
    }
    assert_eq!(
        runtime.call(&["manager", "status"])["manager_id"],
        manager["manager_id"]
    );
    assert_eq!(
        runtime.status()["runtime"]["services"]["worker"]["report"]["application"],
        before["runtime"]["services"]["worker"]["report"]["application"]
    );
    assert_eq!(runtime.stop()["state"], "stopped");
}

fn trigger_upgrade(routed: &Routed, installed: &Path) {
    let runtime = &routed.runtime;
    let barrier = std::sync::Barrier::new(4);
    std::thread::scope(|scope| {
        let pending: Vec<_> = (0..4)
            .map(|_| {
                scope.spawn(|| {
                    barrier.wait();
                    let output = Command::new(installed)
                        .envs(scope_env(&runtime.manager.root))
                        .args(project_args(&runtime.manager.root))
                        .args([
                            "--json",
                            "process",
                            "gateway",
                            "enable",
                            "--port",
                            &routed.gateway.to_string(),
                        ])
                        .output()
                        .expect("fixture trigger upgrade");
                    assert!(
                        output.status.success(),
                        "{} {}",
                        String::from_utf8_lossy(&output.stdout),
                        String::from_utf8_lossy(&output.stderr)
                    );
                })
            })
            .collect();
        for request in pending {
            request.join().expect("fixture trigger upgrade");
        }
    });
}

#[test]
#[ignore = "scripts/check-handover-releases.mjs builds the selected fixture binaries"]
fn handover_independent_releases_preserve_old_client_and_gateway_through_two_upgrades() {
    let binaries: Vec<PathBuf> = serde_json::from_str(
        &std::env::var("HUB_TEST_HANDOVER_BINARIES")
            .expect("use scripts/check-handover-releases.mjs"),
    )
    .unwrap();
    assert_eq!(binaries.len(), 3);
    let mut routed = Routed::new();
    let runtime = &mut routed.runtime;
    let installed = install_initial_manager(runtime, &binaries[0]);
    routed.start("acme");
    routed.start("beta");
    let runtime = &routed.runtime;
    let before = runtime.status();
    let host = routed.host("acme", "web");
    let neighbor = routed.host("beta", "web");
    let mut socket = websocket(routed.gateway, &host);
    let hello = frame(&mut socket).unwrap();
    let mut client = Client(Some(Command::new(&installed)
        .envs(scope_env(&runtime.manager.root)).args(project_args(&runtime.manager.root))
        .args(["process","exec","-w","acme","--","/bin/sh","-c",
            "printf '%s' \"$HUB_EXECUTION_ID\" > old-client; printf '\\000before\\377'; IFS= read -r input; printf '%s' \"$input\"; exit 7"])
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap()));
    let until = Instant::now() + Duration::from_secs(15);
    while !runtime.manager.checkout.join("old-client").exists() {
        assert!(Instant::now() < until, "old release client did not start");
        std::thread::sleep(Duration::from_millis(10));
    }
    let execution = fs::read_to_string(runtime.manager.checkout.join("old-client")).unwrap();
    let old_execution = wait_execution(runtime, &execution, |state| {
        state["execution"]["phase"] == "running"
    });
    let gateway: Value = serde_json::from_slice(
        &fs::read(endpoints(&runtime.manager.root).join("gateway.json")).unwrap(),
    )
    .unwrap();
    for (round, binary) in binaries[1..].iter().enumerate() {
        let old = raw_control(&runtime.manager.root, "details", Value::Null, None)["data"].clone();
        publish(binary, &installed);
        trigger_upgrade(&routed, &installed);
        let until = Instant::now() + Duration::from_secs(75);
        let new = loop {
            if let Some(status) = progress(runtime) {
                assert_ne!(status["phase"], "deferred", "{status}");
                let new = raw_control(&runtime.manager.root, "details", Value::Null, None)["data"]
                    .clone();
                if new["manager_id"].is_string() && new["manager_id"] != old["manager_id"] {
                    break new;
                }
            }
            assert!(Instant::now() < until, "successor did not become ready");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_ne!(new["manager_id"], old["manager_id"]);
        assert_ne!(new["binary_version"], old["binary_version"]);
        assert_eq!(new["handover"]["phase"], "active");
        let retained: Value = serde_json::from_slice(
            &fs::read(endpoints(&runtime.manager.root).join("gateway.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(retained["generation"], gateway["generation"]);
        assert_eq!(
            runtime.status()["runtime"]["services"]["web"]["report"]["application"],
            before["runtime"]["services"]["web"]["report"]["application"]
        );
        let update = format!("release-{round}");
        fs::write(runtime.manager.checkout.join("hmr.txt"), &update).unwrap();
        assert_eq!(frame(&mut socket).unwrap(), format!("update:{update}"));
        assert_eq!(
            request(routed.gateway, &host, "/whoami").text(),
            hello.trim_start_matches("hello:")
        );
        assert_eq!(request(routed.gateway, &neighbor, "/whoami").status, 200);
        let current = wait_execution(runtime, &execution, |state| {
            state["execution"]["phase"] == "running"
        });
        assert_eq!(
            runtime.saved_node(&current, "command")["services"]["command"]["report"]["application"],
            runtime.saved_node(&old_execution, "command")["services"]["command"]["report"]["application"]
        );
    }
    client
        .0
        .as_mut()
        .unwrap()
        .stdin
        .take()
        .unwrap()
        .write_all(b"retained\n")
        .unwrap();
    let output = client.0.take().unwrap().wait_with_output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(7),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, b"\0before\xffretained");
    assert_eq!(routed.stop("acme")["state"], "stopped");
    assert_eq!(request(routed.gateway, &neighbor, "/whoami").status, 200);
    assert_eq!(routed.stop("beta")["state"], "stopped");
}
