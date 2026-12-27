//! Behavioral coverage for strict Compose plans and receipt identity rules.
#![cfg(test)]

use super::*;

#[test]
fn changed_engine_receipts_refuse_reconciliation() {
    let saved = Receipt {
        engine: "engine-a".into(),
        ..Receipt::default()
    };
    let live = Receipt {
        engine: "engine-b".into(),
        ..Receipt::default()
    };
    assert!(resources::consistent(&saved, &live).is_err());
}

#[test]
fn older_adapter_reports_cannot_discard_sealed_manager_receipts() {
    let object = Object {
        id: "exact-id".into(),
        name: "owned-name".into(),
        created: "creation".into(),
        volume_driver: None,
        labels: BTreeMap::new(),
    };
    let receipt = Receipt {
        statuses: BTreeMap::new(),
        healthy_services: std::collections::BTreeSet::new(),
        pending: BTreeMap::new(),
        creation_settled: true,
        sealed: true,
        engine: "engine".into(),
        containers: BTreeMap::from([(object.id.clone(), object.clone())]),
        networks: BTreeMap::new(),
        volumes: BTreeMap::from([(object.id.clone(), object)]),
    };
    let previous = Report {
        #[cfg(target_os = "macos")]
        transferred: Vec::new(),
        compose: Some(receipt.clone()),
        generation_id: "generation".into(),
        service: "infra".into(),
        guard: super::super::process::model::Native {
            pid: 0,
            birth_seconds: 0,
            birth_micros: 0,
        },
        phase: "running".into(),
        application: None,
        members: Vec::new(),
        exit_code: None,
        signal: None,
        healthy: None,
        cleaned: false,
        issues: Vec::new(),
        escaped: None,
        escaped_members: Vec::new(),
        sandbox: None,
    };
    let directory = assert_fs::TempDir::new().unwrap();
    let mut current = previous.clone();
    current.compose = None;
    retain_report(&mut current, Some(&previous), directory.path()).unwrap();
    assert_eq!(current.compose, Some(receipt));
    let mut replacement = current.compose.as_ref().unwrap().containers["exact-id"].clone();
    replacement.id = "replacement-id".into();
    current
        .compose
        .as_mut()
        .unwrap()
        .containers
        .insert(replacement.id.clone(), replacement.clone());
    assert_eq!(
        retain_report(&mut current, Some(&previous), directory.path())
            .unwrap_err()
            .code,
        "compose_receipt_mismatch"
    );

    // The group's record of a recreated member names the exact container that
    // replaced the saved one, even when the guard never reported it.
    let mut members = Members::default();
    let retired = previous.compose.as_ref().unwrap().containers["exact-id"].clone();
    members.begin(
        "api",
        &serde_json::json!({}),
        &[],
        [retired].into_iter(),
        None,
    );
    members.confirm("api", &replacement);
    members.save(directory.path()).unwrap();
    let recreated = BTreeMap::from([(replacement.id.clone(), replacement)]);
    for mut report in [current, previous.clone()] {
        retain_report(&mut report, Some(&previous), directory.path()).unwrap();
        assert_eq!(report.compose.unwrap().containers, recreated);
    }

    // Cleanup found the replacement of a member that recreation never confirmed.
    let retired = previous.compose.as_ref().unwrap().containers["exact-id"].clone();
    let mut members = Members::default();
    members.begin(
        "api",
        &serde_json::json!({}),
        &[],
        [retired].into_iter(),
        None,
    );
    members.save(directory.path()).unwrap();
    let mut cleaned = previous.clone();
    cleaned.compose.as_mut().unwrap().containers = recreated.clone();
    retain_report(&mut cleaned, Some(&previous), directory.path()).unwrap();
    assert_eq!(cleaned.compose.unwrap().containers, recreated);
}

#[cfg(target_os = "macos")]
#[test]
fn engine_change_unavailability_and_remote_endpoints_refuse() {
    use std::os::unix::fs::PermissionsExt;
    let root = assert_fs::TempDir::new_in("/private/tmp").unwrap();
    let executable = root.join("docker-fixture");
    let write = |body: &str| {
        std::fs::write(&executable, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
    };
    write("printf '%s' '{\"ID\":\"replacement-engine\"}'");
    let command = Command {
        executable: crate::execution::process::plan::executable_receipt(&executable).unwrap(),
        arguments: Vec::new(),
        cwd: storage::binding(root.path()).unwrap(),
        environment: BTreeMap::from([(
            "HUB_CACHE_DIR".into(),
            root.path().to_string_lossy().into(),
        )]),
        program: None,
        sandbox: None,
    };
    let plan = Plan {
        member_health: std::collections::BTreeSet::new(),
        source: None,
        snapshots: None,
        snapshot_digests: BTreeMap::new(),
        engine: "recorded-engine".into(),
        require_health: true,
        selected_health: std::collections::BTreeSet::new(),
        adaptations: std::collections::BTreeSet::new(),
        startup_timeout_ms: None,
        endpoint: "unix:///fixture.sock".into(),
        context: "fixture".into(),
        directory: root.path().into(),
        project: "hub_fixture".into(),
        owner: "owner".into(),
        generation: "generation".into(),
        model: Value::Null,
        inputs: Vec::new(),
        deferred: std::collections::BTreeSet::new(),
        replacing: std::collections::BTreeSet::new(),
        volumes: BTreeMap::new(),
    };
    assert_eq!(
        plan.engine(&command).unwrap_err().code,
        "compose_engine_changed"
    );
    write("exit 7");
    assert_eq!(
        plan.engine(&command).unwrap_err().code,
        "compose_engine_unavailable"
    );
    write("printf invalid-json");
    assert_eq!(plan.json(&command, &[]).unwrap_err().code, "compose_output");
    write(
        "if [ \"$1\" = context ]; then printf '%s' '[{\"Endpoints\":{\"docker\":{\"Host\":\"tcp://remote:2375\"}}}]'; fi",
    );
    std::fs::write(root.join("compose.yaml"), "services: {}\n").unwrap();
    let service = serde_json::from_value(
        serde_json::json!({"kind":"compose","docker_context":"fixture","files":["compose.yaml"]}),
    )
    .unwrap();
    let prepare = |command: &Command,
                   service: &crate::features::configuration::model::Service|
     -> Result<()> {
        let mut plan = freeze(
            command,
            service,
            ("root", "workspace", "generation", "group"),
            None,
        )?;
        resolve(
            &mut plan,
            command,
            &mut BTreeMap::new(),
            &|| false,
            &mut |_| unreachable!(),
            resolve::Diagnostics::default(),
        )
    };
    assert_eq!(
        prepare(&command, &service,).unwrap_err().code,
        "compose_context"
    );
}

#[cfg(unix)]
#[test]
fn docker_observation_backs_off_only_while_a_ready_group_stays_unchanged() {
    // Starting or unhealthy groups keep the fast interval.
    assert_eq!(next_poll(POLL_FAST, false, false), POLL_FAST);
    assert_eq!(next_poll(POLL_IDLE, false, false), POLL_FAST);
    // A ready, unchanged group doubles its interval up to the cap.
    let mut interval = POLL_FAST;
    let mut steps = Vec::new();
    for _ in 0..6 {
        interval = next_poll(interval, true, false);
        steps.push(interval.as_millis());
    }
    assert_eq!(steps, [1000, 2000, 4000, 5000, 5000, 5000]);
    // Any changed observation, including the one that first reports health,
    // returns to the fast interval.
    assert_eq!(next_poll(POLL_IDLE, true, true), POLL_FAST);
    assert_eq!(next_poll(POLL_FAST, true, true), POLL_FAST);
}

#[cfg(unix)]
#[test]
fn monitoring_tolerates_transient_engine_loss_only_for_a_bounded_run() {
    let start = Instant::now();
    let timeout = Error::new("compose_timeout", "Docker call deadline exceeded");
    let unavailable = Error::new("compose_engine_unavailable", "`docker info` failed");
    let mut lost = None;
    // The first failure starts the run; failures inside it keep the group.
    assert_eq!(
        monitoring_issue(unavailable.clone(), &mut lost, start),
        None
    );
    assert_eq!(lost, Some(start));
    let later = start + Duration::from_secs(59);
    assert_eq!(monitoring_issue(timeout.clone(), &mut lost, later), None);
    assert_eq!(lost, Some(start), "a later failure keeps the run's start");
    // A run that lasts the tolerance ends the group.
    let end = start + Duration::from_secs(60);
    assert_eq!(
        monitoring_issue(unavailable, &mut lost, end),
        Some(Error::new(
            "compose_engine_unavailable",
            "`docker info` failed (Docker engine unavailable for 60 s)"
        ))
    );
    // After a successful observation clears the run, a failure starts anew.
    lost = None;
    assert_eq!(monitoring_issue(timeout, &mut lost, end), None);
    assert_eq!(lost, Some(end));
    // Changed engines, drift and other failures are never tolerated, and do
    // not start a run.
    for code in [
        "compose_engine_changed",
        "compose_foreign_resource",
        "compose_failed",
    ] {
        let mut lost = None;
        let error = Error::new(code, "fatal");
        assert_eq!(
            monitoring_issue(error.clone(), &mut lost, start),
            Some(error)
        );
        assert_eq!(lost, None, "{code}");
    }
}

#[test]
fn backed_off_pause_returns_as_soon_as_stop_is_requested() {
    let checks = std::cell::Cell::new(0);
    let started = std::time::Instant::now();
    pause(Duration::from_mins(1), &|| {
        checks.set(checks.get() + 1);
        checks.get() > 1
    });
    // The second check sees the stop: one fast slice, never the full interval.
    assert_eq!(checks.get(), 2);
    assert!(started.elapsed() < Duration::from_mins(1));
}

#[cfg(unix)]
#[test]
fn blocking_docker_calls_keep_serving_the_controller_until_they_return() {
    // The fake Docker call returns only after the guard has served its
    // controller three times while the call was still running.
    let (served, blocked) = std::sync::mpsc::channel();
    let checks = std::cell::Cell::new(0);
    let observed = serving(
        &|| {
            checks.set(checks.get() + 1);
            // The call may already have finished and dropped its receiver.
            let _ = served.send(());
            // A latched stop does not abandon the call in progress.
            true
        },
        move |cancelled| {
            for _ in 0..3 {
                blocked
                    .recv_timeout(Duration::from_secs(10))
                    .expect("controller not served during the Docker call");
            }
            assert!(cancelled());
            "observation"
        },
    );
    assert_eq!(observed, "observation");
    assert!(checks.get() >= 3);
    // A panicking call still surfaces as a panic, not a lost result.
    let panicked = std::panic::catch_unwind(|| serving(&|| false, |_| -> u8 { panic!("docker") }));
    assert!(panicked.is_err());
}
