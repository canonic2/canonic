//! Exact native crash boundaries in disposable projects, using debug-only bounded barriers.
use super::*;

pub(super) struct Barrier<'a> {
    runtime: &'a Runtime,
    attempt: String,
}

#[test]
fn handover_inventory_io_does_not_block_registry_inspection() {
    let runtime = service();
    stable(&runtime);
    let barrier = Barrier::new(&runtime, "inventory_io");
    let details = raw_control(&runtime.manager.root, "details", Value::Null, None);
    assert!(details["code"].is_null(), "{details}");
    assert!(details["data"]["manager_id"].is_string(), "{details}");
    // Status reads registry state while the native inspection barrier remains
    // held. It must not wait for that barrier to be released.
    let status = raw_control(&runtime.manager.root, "status", Value::Null, None);
    assert!(status["code"].is_null(), "{status}");
    assert!(status["data"]["blockers"].is_object(), "{status}");
    barrier.release();
    await_replacement(&runtime, &barrier.attempt);
    assert_eq!(runtime.stop()["state"], "stopped");
}

#[test]
fn handover_post_fence_retirement_error_releases_source_authority_without_external_kill() {
    let mut runtime = service();
    let before = stable(&runtime);
    let barrier = Barrier::new(&runtime, "durable_commit");
    let attempt = barrier.attempt.clone();
    fs::write(
        runtime
            .manager
            .root
            .join("handover-test-retirement-error.json"),
        json!({"attempt": barrier.attempt}).to_string(),
    )
    .unwrap();
    fs::set_permissions(
        runtime
            .manager
            .root
            .join("handover-test-retirement-error.json"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    barrier.release();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !runtime
        .manager
        .root
        .join("handover-test-retirement-hit.json")
        .exists()
    {
        assert!(
            Instant::now() < deadline,
            "retirement fault not reached: {:?}",
            progress(&runtime)
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(barrier);
    // This fixture owns the source Child. Reap it directly: Darwin may refuse
    // pidinfo for a zombie while kill(pid, 0) still reports its PID present.
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = runtime.manager.child.as_mut().unwrap().try_wait().unwrap() {
            assert!(
                !status.success(),
                "injected retirement failure was not exercised"
            );
            break;
        }
        assert!(Instant::now() < deadline, "fenced source did not exit");
        std::thread::sleep(Duration::from_millis(10));
    }
    await_replacement(&runtime, &attempt);
    assert_eq!(
        runtime.status()["runtime"]["services"]["worker"]["report"]["application"],
        before["runtime"]["services"]["worker"]["report"]["application"]
    );
    assert_eq!(runtime.stop()["state"], "stopped");
}

#[test]
fn handover_gateway_refuses_rebound_foreign_endpoint_while_inspection_is_paused() {
    use super::super::routing::{Routed, request};
    let routed = Routed::new();
    routed.start("acme");
    let runtime = &routed.runtime;
    let host = routed.host("acme", "web");
    let port = u16::try_from(
        runtime.status()["runtime"]["ports"]["WEB_PORT"]["port"]
            .as_u64()
            .unwrap(),
    )
    .unwrap();
    let barrier = Barrier::new(runtime, "exported");
    assert_eq!(
        request(port, "127.0.0.1", "/drop-listener").text(),
        "listener closed"
    );
    let foreign = std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();
    foreign.set_nonblocking(true).unwrap();
    let response = request(routed.gateway, &host, "/whoami");
    assert_eq!(response.status, 503);
    assert!(
        foreign.accept().is_err(),
        "the gateway contacted a foreign listener"
    );
    barrier.release();
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        let status = progress(runtime).unwrap();
        if status["phase"] == "deferred" {
            break;
        }
        assert!(
            Instant::now() < until,
            "foreign endpoint was adopted: {status}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(foreign);
    assert_eq!(routed.stop("acme")["state"], "stopped");
}
impl<'a> Barrier<'a> {
    pub(super) fn new(runtime: &'a Runtime, stage: &str) -> Self {
        let attempt = fresh_id();
        fs::write(
            runtime.manager.root.join("handover-test.json"),
            json!({"attempt":attempt,"stage":stage}).to_string(),
        )
        .unwrap();
        fs::set_permissions(
            runtime.manager.root.join("handover-test.json"),
            fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        let reply = prepare(runtime, Path::new(env!("CARGO_BIN_EXE_hub")), &attempt);
        assert!(reply["code"].is_null(), "{reply}");
        let barrier = Self { runtime, attempt };
        barrier.hit();
        barrier
    }
    fn hit(&self) -> Value {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Ok(bytes) = fs::read(self.runtime.manager.root.join("handover-test-hit.json")) {
                let value: Value = serde_json::from_slice(&bytes).unwrap();
                if value["attempt"] == self.attempt {
                    return value;
                }
            }
            assert!(
                Instant::now() < deadline,
                "checkpoint was not reached: {:?}",
                progress(self.runtime)
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    fn release(&self) {
        let _ = fs::remove_file(self.runtime.manager.root.join("handover-test.json"));
    }
    fn candidate(&self) -> Value {
        serde_json::from_slice::<Value>(
            &fs::read(endpoints(&self.runtime.manager.root).join("handover.json")).unwrap(),
        )
        .unwrap()["candidate"]
            .clone()
    }
}
impl Drop for Barrier<'_> {
    fn drop(&mut self) {
        self.release();
    }
}

fn kill_birth(birth: &Value) {
    let pid = i32::try_from(birth["pid"].as_u64().unwrap()).unwrap();
    let info: libproc::bsd_info::BSDInfo = libproc::proc_pid::pidinfo(pid, 0).unwrap();
    assert_eq!(
        info.pbi_start_tvsec,
        birth["birth_seconds"].as_u64().unwrap()
    );
    assert_eq!(
        info.pbi_start_tvusec,
        birth["birth_micros"].as_u64().unwrap()
    );
    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(pid),
        nix::sys::signal::Signal::SIGKILL,
    )
    .unwrap();
}

fn gone(birth: &Value) -> bool {
    let pid = i32::try_from(birth["pid"].as_u64().unwrap()).unwrap();
    libproc::proc_pid::pidinfo::<libproc::bsd_info::BSDInfo>(pid, 0).is_ok_and(|info| {
        info.pbi_status == 5
            || info.pbi_start_tvsec != birth["birth_seconds"].as_u64().unwrap()
            || info.pbi_start_tvusec != birth["birth_micros"].as_u64().unwrap()
    }) || nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None)
        == Err(nix::errno::Errno::ESRCH)
}

fn await_gone(birth: &Value) {
    await_gone_within(birth, Duration::from_secs(40));
}

/// Waits out the shortened budget of an [`expiring`] runtime. Finishing before
/// the 35-second default shows the shortened fence remainder took effect.
fn await_expired(birth: &Value) {
    await_gone_within(birth, Duration::from_secs(25));
}

fn await_gone_within(birth: &Value, bound: Duration) {
    let until = Instant::now() + bound;
    while !gone(birth) {
        assert!(
            Instant::now() < until,
            "owned native process survived its loss bound: {birth}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

struct Application(Value);
impl Drop for Application {
    fn drop(&mut self) {
        if !gone(&self.0) {
            kill_birth(&self.0);
        }
    }
}

fn service() -> Runtime {
    Runtime::new(worker())
}

/// A runtime whose managers and guards use a 10-second handover budget, for
/// tests that wait for a lost successor's budget to expire.
fn expiring(recipe: Value) -> Runtime {
    Runtime::with_manager(
        Manager::with_environment(&[("HUB_TEST_HANDOVER_BUDGET_MS", "10000")]),
        recipe,
    )
}

fn worker() -> Value {
    json!({"version":2,"services":{
        "worker":{"kind":"process","command":["/bin/sleep","300"]}
    }})
}

#[test]
fn handover_candidate_crash_after_export_preserves_source_and_allows_retry() {
    let runtime = service();
    let neighbor = service();
    let neighbor_before = stable(&neighbor);
    let before = stable(&runtime);
    let barrier = Barrier::new(&runtime, "exported");
    let candidate = barrier.candidate();
    kill_birth(&candidate);
    barrier.release();
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        let status = progress(&runtime).unwrap();
        if status["phase"] == "deferred" {
            break;
        }
        assert!(
            Instant::now() < until,
            "candidate loss did not defer: {status}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        runtime.status()["runtime"]["services"]["worker"]["report"]["application"],
        before["runtime"]["services"]["worker"]["report"]["application"]
    );
    replace(&runtime);
    assert_eq!(
        neighbor.status()["runtime"]["services"]["worker"]["report"]["application"],
        neighbor_before["runtime"]["services"]["worker"]["report"]["application"]
    );
    assert_eq!(runtime.stop()["state"], "stopped");
    assert_eq!(neighbor.stop()["state"], "stopped");
}

#[test]
fn handover_source_crash_before_export_keeps_ordinary_guard_loss_cleanup() {
    let runtime = service();
    let before = stable(&runtime);
    let barrier = Barrier::new(&runtime, "preparing");
    kill_birth(&barrier.hit()["process"]);
    await_gone(&before["runtime"]["services"]["worker"]["report"]["application"]);
    await_gone(&before["runtime"]["services"]["worker"]["report"]["guard"]);
}

#[test]
fn handover_source_crash_after_durable_commit_reconciles_lost_notice_in_candidate() {
    let runtime = service();
    let before = stable(&runtime);
    let barrier = Barrier::new(&runtime, "durable_commit");
    kill_birth(&barrier.hit()["process"]);
    barrier.release();
    await_replacement(&runtime, &barrier.attempt);
    assert_eq!(
        runtime.status()["runtime"]["services"]["worker"]["report"]["application"],
        before["runtime"]["services"]["worker"]["report"]["application"]
    );
    assert_eq!(runtime.stop()["state"], "stopped");
}

#[test]
fn handover_lost_guard_adoption_acknowledgement_is_observed_without_replay() {
    let runtime = service();
    let before = stable(&runtime);
    let barrier = Barrier::new(&runtime, "adopt_reply");
    await_replacement(&runtime, &barrier.attempt);
    assert_eq!(
        runtime.status()["runtime"]["services"]["worker"]["report"]["application"],
        before["runtime"]["services"]["worker"]["report"]["application"]
    );
    assert_eq!(runtime.stop()["state"], "stopped");
}

#[test]
fn handover_source_loss_around_fencing_and_lock_release_preserves_one_authority() {
    for stage in ["exported", "fenced", "writer_released"] {
        let runtime = service();
        let before = stable(&runtime);
        let barrier = Barrier::new(&runtime, stage);
        kill_birth(&barrier.hit()["process"]);
        barrier.release();
        if stage == "writer_released" {
            await_replacement(&runtime, &barrier.attempt);
            assert_eq!(
                runtime.status()["runtime"]["services"]["worker"]["report"]["application"],
                before["runtime"]["services"]["worker"]["report"]["application"]
            );
            assert_eq!(runtime.stop()["state"], "stopped");
        } else {
            await_gone(&before["runtime"]["services"]["worker"]["report"]["application"]);
            await_gone(&before["runtime"]["services"]["worker"]["report"]["guard"]);
        }
    }
}

#[test]
fn handover_guard_crash_after_export_defers_without_adopting_its_stale_receipt() {
    let runtime = service();
    let before = stable(&runtime);
    let execution = before["executions"][0]["id"].as_str().unwrap();
    let application =
        Application(before["runtime"]["services"]["worker"]["report"]["application"].clone());
    let barrier = Barrier::new(&runtime, "exported");
    kill_birth(&before["runtime"]["services"]["worker"]["report"]["guard"]);
    barrier.release();
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        let status = progress(&runtime).unwrap();
        if status["phase"] == "deferred" {
            break;
        }
        assert!(Instant::now() < until, "guard loss did not defer: {status}");
        std::thread::sleep(Duration::from_millis(20));
    }
    // Recovery may already be recorded when the stop arrives. Address the
    // original execution so the reply includes its blocked cleanup either way.
    let output = command(&runtime.manager.root)
        .args(["process", "stop", "--execution", execution])
        .output()
        .unwrap();
    let stopped: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        stopped["data"]["stop_outcome"], "recovery_required",
        "{stopped}"
    );
    wait_execution(&runtime, execution, |view| {
        view["execution"]["phase"] == "recovery_required"
    });
    // Observe the original application birth after releasing the fixture.
    drop(application);
    await_gone(&before["runtime"]["services"]["worker"]["report"]["application"]);
}

#[test]
fn handover_candidate_crash_after_commit_expires_fenced_resources_without_relaunch() {
    let mut runtime = expiring(worker());
    let before = stable(&runtime);
    let barrier = Barrier::new(&runtime, "durable_commit");
    kill_birth(&barrier.candidate());
    barrier.release();
    await_expired(&before["runtime"]["services"]["worker"]["report"]["application"]);
    await_expired(&before["runtime"]["services"]["worker"]["report"]["guard"]);
    // Snapshot inspection is deliberately non-launching after candidate failure.
    let saved = committed_state(&runtime.manager.root);
    assert!(saved["handover"]["phase"] != "active", "{saved}");
    let failed = barrier.attempt.clone();
    drop(barrier);
    if let Some(mut child) = runtime.manager.child.take() {
        child.wait().unwrap();
    }
    runtime.manager.start();
    let recovered = raw_control(
        &runtime.manager.root,
        "handover_status",
        json!({"id":failed}),
        None,
    );
    assert_eq!(recovered["data"]["phase"], "failed", "{recovered}");
    stable(&runtime);
    replace(&runtime);
    let retained = raw_control(
        &runtime.manager.root,
        "handover_status",
        json!({"id":failed}),
        None,
    );
    assert_eq!(retained["data"]["phase"], "failed", "{retained}");
    assert_eq!(runtime.stop()["state"], "stopped");
}

#[test]
fn handover_failure_matrix_candidate_loss_after_lease_acquisition_keeps_the_original_fence_deadline()
 {
    let runtime = expiring(worker());
    let before = stable(&runtime);
    let barrier = Barrier::new(&runtime, "lease_acquired");
    kill_birth(&barrier.hit()["process"]);
    barrier.release();
    await_expired(&before["runtime"]["services"]["worker"]["report"]["application"]);
    await_expired(&before["runtime"]["services"]["worker"]["report"]["guard"]);
}

/// A command that finds the committed successor between managers waits for
/// it instead of opening a second writer, and retries admission once it is gone.
#[test]
fn handover_in_process_command_waits_for_the_committed_successor_instead_of_opening_a_writer() {
    for lose_successor in [false, true] {
        let runtime = service();
        stable(&runtime);
        let barrier = Barrier::new(&runtime, "lease_acquired");
        let mut client = Client(Some(
            command(&runtime.manager.root)
                .args(["process", "stop", "-w", "acme"])
                .stdout(std::process::Stdio::piped())
                .spawn()
                .unwrap(),
        ));
        let child = client.0.as_mut().unwrap();
        // A second writer would finish the stop while the successor is held.
        let held = Instant::now() + Duration::from_secs(1);
        while Instant::now() < held {
            assert!(
                child.try_wait().unwrap().is_none(),
                "the command did not wait"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        if lose_successor {
            kill_birth(&barrier.hit()["process"]);
        }
        barrier.release();
        let output = client.0.take().unwrap().wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        if !lose_successor {
            await_replacement(&runtime, &barrier.attempt);
        }
        runtime.wait(|s| s["state"] == "stopped");
    }
}

#[test]
fn handover_failure_matrix_explicit_drain_preempts_preparation_but_cannot_reopen_a_fenced_source() {
    for stage in ["exported", "durable_commit"] {
        let runtime = service();
        let before = stable(&runtime);
        let old =
            raw_control(&runtime.manager.root, "details", Value::Null, None)["data"]["manager_id"]
                .clone();
        let barrier = Barrier::new(&runtime, stage);
        let reply = raw_control(&runtime.manager.root, "drain", Value::Null, old.as_str());
        if stage == "exported" {
            assert!(reply["code"].is_null(), "{reply}");
            barrier.release();
        } else {
            assert!(
                reply["code"].is_string(),
                "fenced source admitted drain: {reply}"
            );
            assert!(!gone(
                &before["runtime"]["services"]["worker"]["report"]["application"]
            ));
            barrier.release();
            await_replacement(&runtime, &barrier.attempt);
            let result = command(&runtime.manager.root)
                .args(["manager", "drain"])
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stdout)
            );
        }
        await_gone(&before["runtime"]["services"]["worker"]["report"]["application"]);
        await_gone(&before["runtime"]["services"]["worker"]["report"]["guard"]);
    }
}

fn gateway_birth(runtime: &Runtime) -> Value {
    let receipt: Value = serde_json::from_slice(
        &fs::read(endpoints(&runtime.manager.root).join("gateway.json")).unwrap(),
    )
    .unwrap();
    let mut stream = UnixStream::connect(receipt["socket"].as_str().unwrap()).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    canonic_supervisor_kit::frame::write_json(
        &mut stream,
        &json!({
            "version":1, "generation":receipt["generation"], "target":"gateway",
            "root":{"device":0,"inode":0,"volume":null}, "owner":receipt["owner"],
            "command":{"action":"status"}
        }),
        4096,
    )
    .unwrap();
    let reply: Value = canonic_supervisor_kit::frame::read_json(&mut stream, 4096).unwrap();
    assert_eq!(reply["accepted"], false);
    assert_eq!(reply["generation"], receipt["generation"]);
    let pid = i32::try_from(reply["guard"]["pid"].as_u64().unwrap()).unwrap();
    let info: libproc::bsd_info::BSDInfo = libproc::proc_pid::pidinfo(pid, 0).unwrap();
    assert_eq!(
        u64::from(info.pbi_ppid),
        receipt["owner"]["process"]["pid"].as_u64().unwrap()
    );
    assert_eq!(reply["guard"]["birth_seconds"], info.pbi_start_tvsec);
    assert_eq!(reply["guard"]["birth_micros"], info.pbi_start_tvusec);
    reply["guard"].clone()
}

#[test]
fn gateway_crash_allows_new_launch_without_replacing_the_manager() {
    let runtime = Runtime::new(json!({"version":2}));
    let port = port();
    runtime.call(&["process", "gateway", "enable", "--port", &port.to_string()]);
    let manager =
        raw_control(&runtime.manager.root, "details", Value::Null, None)["data"]["manager_id"]
            .clone();
    let old = gateway_birth(&runtime);
    kill_birth(&old);
    let root = canonic_supervisor_kit::endpoint::Root::explicit(
        endpoints(&runtime.manager.root).join("g"),
    )
    .unwrap();
    let until = Instant::now() + Duration::from_secs(5);
    while root.leased().unwrap() {
        assert!(Instant::now() < until, "dead gateway retained its lease");
        std::thread::sleep(Duration::from_millis(10));
    }
    let enabled = runtime.call(&["process", "gateway", "enable"]);
    assert_eq!(enabled["listening"], format!("127.0.0.1:{port}"));
    assert!(std::net::TcpStream::connect(("127.0.0.1", port)).is_ok());
    assert_ne!(gateway_birth(&runtime), old);
    assert_eq!(
        raw_control(&runtime.manager.root, "details", Value::Null, None)["data"]["manager_id"],
        manager
    );
    runtime.call(&["process", "gateway", "disable"]);
}

#[test]
fn handover_failure_matrix_gateway_worker_loss_before_fencing_defers_without_relaunching_applications()
 {
    use super::super::routing::Routed;
    for stage in ["preparing", "exported"] {
        let routed = Routed::new();
        routed.start("acme");
        let runtime = &routed.runtime;
        let before_urls = routed.urls("acme");
        assert_eq!(before_urls["routes"]["web"]["state"], "published");
        let before = runtime.status();
        let worker = gateway_birth(runtime);
        let barrier = Barrier::new(runtime, stage);
        kill_birth(&worker);
        barrier.release();
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            let status = progress(runtime).unwrap();
            if status["phase"] == "deferred" {
                break;
            }
            assert!(
                Instant::now() < until,
                "worker loss did not defer: {status}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            runtime.status()["runtime"]["services"]["web"]["report"]["application"],
            before["runtime"]["services"]["web"]["report"]["application"]
        );
        let urls = routed.urls("acme");
        let route = &urls["routes"]["web"];
        assert_eq!(route["state"], "suspended", "{urls}");
        assert!(route["gateway_url"].is_null(), "{urls}");
        assert_eq!(
            route["direct_url"],
            before_urls["routes"]["web"]["direct_url"]
        );
        // A failed gateway RPC cannot claim adoption or authorize a replacement
        // resource worker under the original generation.
        assert_eq!(routed.stop("acme")["state"], "stopped");
    }
}

#[test]
fn handover_failure_matrix_gateway_worker_loss_after_commit_requires_bounded_cleanup() {
    use super::super::routing::Routed;
    let routed = Routed::new();
    routed.start("acme");
    let runtime = &routed.runtime;
    let before = runtime.status();
    let worker = gateway_birth(runtime);
    let barrier = Barrier::new(runtime, "activation_resources");
    assert_eq!(barrier.hit()["handover_phase"], "adopting");
    kill_birth(&worker);
    barrier.release();
    await_gone(&before["runtime"]["services"]["web"]["report"]["application"]);
    await_gone(&before["runtime"]["services"]["web"]["report"]["guard"]);
}

#[test]
fn handover_candidate_crash_during_partial_adoption_cleans_both_authority_epochs() {
    let runtime = expiring(json!({"version":2,"services":{
        "first":{"kind":"process","command":["/bin/sleep","300"]},
        "second":{"kind":"process","command":["/bin/sleep","300"]}
    }}));
    let before = stable(&runtime);
    let barrier = Barrier::new(&runtime, "partial_adoption");
    kill_birth(&barrier.hit()["process"]);
    barrier.release();
    for service in ["first", "second"] {
        await_expired(&before["runtime"]["services"][service]["report"]["application"]);
        await_expired(&before["runtime"]["services"][service]["report"]["guard"]);
    }
}
