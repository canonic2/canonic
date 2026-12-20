//! Durable admission, recovery, cancellation and retained evidence without activation.
use super::*;
use crate::review::preparation_tasks::TTL_MS;
use std::time::{Duration, Instant};

fn fixture() -> (assert_fs::TempDir, Context, Runtime) {
    let (root, context) = crate::review::tests::enrolled();
    let runtime = Runtime::new(&context);
    (root, context, runtime)
}
pub(super) fn input(key: &str) -> Value {
    let mut value = serde_json::to_value(crate::review::tests::input(key)).unwrap();
    value
        .as_object_mut()
        .unwrap()
        .retain(|_, value| !value.is_null());
    value
}

#[test]
fn wrong_rule_layer_is_refused_before_creating_a_preparation_record() {
    use assert_fs::prelude::*;
    let (root, context, runtime) = fixture();
    root.child(".shield/config.local.yml")
        .write_str("schema_version: 1\nrules: rules.local.yml\n")
        .unwrap();
    root.child(".shield/rules.local.yml").write_str(&crate::policy::rules::document(&[
        json!({"id":"acme-personal","decision":"allow","conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"any"}}})
    ]).unwrap().to_string()).unwrap();
    let mut arguments = input("wrong-layer");
    arguments["change"] = json!({"kind":"rule_remove","rule_id":"acme-personal","layer":"project"});
    let result = runtime.start(
        &context,
        &arguments,
        &|| Ok(()),
        Box::new(|_, value| Ok(value)),
    );
    let error = result.err().expect("synchronous refusal");
    assert!(matches!(error, Error::RuleLayer { .. }), "{error}");
    for text in ["acme-personal", "project", "local"] {
        assert!(error.to_string().contains(text), "{error}");
    }
    assert_eq!(
        runtime.observation_store().entries().unwrap(),
        Vec::<String>::new()
    );
    let mut batch = arguments.clone();
    batch.as_object_mut().unwrap().remove("change");
    batch["changes"] = json!([
        {"kind":"rule_add","rule":{"id":"unrelated","decision":"ask","conditions":{"domain":"argv","executable":"unrelated","arguments":{"kind":"any"}}}},
        arguments["change"]
    ]);
    assert!(matches!(
        runtime.start(&context, &batch, &|| Ok(()), Box::new(|_, value| Ok(value))),
        Err(Error::RuleLayer { .. })
    ));
    assert_eq!(
        runtime.observation_store().entries().unwrap(),
        Vec::<String>::new()
    );
    // A valid layer reaches admission; no prepared record grants application.
    arguments["change"]["layer"] = json!("local");
    assert!(
        runtime
            .start(
                &context,
                &arguments,
                &|| Ok(()),
                Box::new(|_, value| Ok(value))
            )
            .unwrap()
            .is_some()
    );
    runtime.join();
}

#[test]
fn preparation_progress_survives_a_snapshot_reader_holding_the_lease() {
    use std::{sync::mpsc, thread};

    let (_root, _, runtime) = fixture();
    let store = runtime.store().unwrap();
    let (record, _owner) = store
        .reserve(&input("acme-progress"), &|| Ok(()))
        .unwrap()
        .unwrap();
    let reader = storage::objects::read_lease(&store.root, None).unwrap();
    thread::scope(|scope| {
        let (started, waiting) = mpsc::channel();
        let (sent, done) = mpsc::channel();
        let store = &store;
        let id = &record.id;
        scope.spawn(move || {
            started.send(()).unwrap();
            sent.send(store.stage(id, "Checking Acme policy")).unwrap();
        });
        waiting.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(matches!(
            done.recv_timeout(Duration::from_millis(600)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        drop(reader);
        done.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
    });
    assert_eq!(
        store.get(&record.id).unwrap().message,
        "Checking Acme policy"
    );
}

#[test]
fn retained_preparation_key_replays_after_its_rule_target_is_removed() {
    use assert_fs::prelude::*;
    let (root, _, runtime) = fixture();
    root.child(".shield/config.local.yml")
        .write_str("schema_version: 1\nrules: rules.local.yml\n")
        .unwrap();
    let row = json!({"id":"acme-personal","decision":"allow","conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"any"}}});
    root.child(".shield/rules.local.yml")
        .write_str(&crate::policy::rules::document(&[row]).unwrap().to_string())
        .unwrap();
    let mut arguments = input("retained-target");
    arguments["idempotency_key"] = json!("acme-retained-target");
    arguments["change"] = json!({"kind":"rule_remove","rule_id":"acme-personal","layer":"local"});
    let store = runtime.store().unwrap();
    let (record, owner) = store.reserve(&arguments, &|| Ok(())).unwrap().unwrap();
    root.child(".shield/rules.local.yml")
        .write_str(&crate::policy::rules::document(&[]).unwrap().to_string())
        .unwrap();
    let (replayed, replacement) = store.reserve(&arguments, &|| Ok(())).unwrap().unwrap();
    assert_eq!(replayed.id, record.id);
    assert!(replacement.is_none());
    drop(owner);
}

#[test]
fn preparation_tasks_admission_ignores_unknown_neighbors_and_reclaims_partial_records() {
    let (_root, _, runtime) = fixture();
    let store = runtime.store().unwrap();
    files::directory(&store.root, true).unwrap();
    std::fs::write(store.root.join(".DS_Store"), b"Acme unknown bytes").unwrap();
    let orphan = store.directory(&"a".repeat(64)).unwrap();
    files::directory(&orphan, true).unwrap();
    files::write(&orphan.join("input.json"), &input("acme-partial"), 524_288).unwrap();
    let (_record, _owner) = store
        .reserve(&input("acme-new"), &|| Ok(()))
        .unwrap()
        .unwrap();
    assert!(!orphan.exists());
    assert_eq!(store.entries().unwrap().len(), 1);
    assert_eq!(
        std::fs::read(store.root.join(".DS_Store")).unwrap(),
        b"Acme unknown bytes"
    );
}

#[test]
fn preparation_tasks_concurrent_admission_never_exceeds_reserved_execution_slots() {
    let (_root, _, runtime) = fixture();
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
    let (sent, received) = std::sync::mpsc::channel();
    let mut releases = Vec::new();
    let workers: Vec<_> = (0..3)
        .map(|index| {
            let store = runtime.store().unwrap().clone();
            let barrier = barrier.clone();
            let sent = sent.clone();
            let (release, waiting) = std::sync::mpsc::sync_channel(1);
            releases.push(release);
            std::thread::spawn(move || {
                barrier.wait();
                let reserved =
                    store.reserve(&input(&format!("acme-concurrent-{index}")), &|| Ok(()));
                // Every successful contender retains its lease until all attempts finish.
                sent.send(
                    reserved
                        .as_ref()
                        .map(Option::is_some)
                        .map_err(ToString::to_string),
                )
                .unwrap();
                waiting.recv_timeout(Duration::from_secs(5)).unwrap();
            })
        })
        .collect();
    barrier.wait();
    let results = (0..3)
        .map(|_| received.recv_timeout(Duration::from_secs(5)))
        .collect::<Vec<_>>();
    for release in releases {
        let _ = release.try_send(());
    }
    let joined = workers
        .into_iter()
        .map(std::thread::JoinHandle::join)
        .collect::<Vec<_>>();
    assert!(joined.into_iter().all(|result| result.is_ok()));
    let admitted = results
        .into_iter()
        .map(|result| usize::from(result.unwrap().unwrap()))
        .sum::<usize>();
    assert_eq!(admitted, 2);
}

#[test]
fn preparation_tasks_clock_regression_and_partial_publication_never_erase_live_results() {
    let (_root, context, runtime) = fixture();
    let store = runtime.store().unwrap();
    let (mut record, owner) = store
        .reserve(&input("acme-clock"), &|| Ok(()))
        .unwrap()
        .unwrap();
    drop(owner);
    record.created = clock::now_ms().unwrap() + 60_000;
    record.updated = record.created;
    store.save(&record).unwrap();
    assert!(store.get(&record.id).is_err());
    assert!(
        store
            .reserve(&input("acme-clock-next"), &|| Ok(()))
            .is_err()
    );
    assert!(store.directory(&record.id).unwrap().exists());
    let orphan = store.directory(&"a".repeat(64)).unwrap();
    files::directory(&orphan, true).unwrap();
    files::write(
        &orphan.join("input.json"),
        &input("acme-undispatched"),
        524_288,
    )
    .unwrap();
    let reopened = Runtime::new(&context);
    assert!(reopened.store().is_ok());
    assert!(!orphan.exists());
}

#[test]
fn preparation_tasks_reject_oversize_publication_and_changed_capture_without_authority() {
    let (root, context, runtime) = fixture();
    let record = runtime
        .start(
            &context,
            &input("acme-bounded"),
            &|| Ok(()),
            Box::new(|_, _| Ok(json!({"oversize":"x".repeat(RESULT_BYTES)}))),
        )
        .unwrap()
        .unwrap();
    runtime.join();
    let failed = runtime.store().unwrap().get(&record.id).unwrap();
    assert_eq!(failed.status, "failed");
    assert!(
        failed.code.is_none(),
        "the default code needs no result file"
    );
    assert!(failed.message.contains("bound"), "{}", failed.message);
    assert!(
        !runtime
            .store()
            .unwrap()
            .directory(&record.id)
            .unwrap()
            .join("result.json")
            .exists()
    );
    let good = runtime
        .start(
            &context,
            &input("acme-capture"),
            &|| Ok(()),
            Box::new(|_, data| Ok(data)),
        )
        .unwrap()
        .unwrap();
    runtime.join();
    let store = runtime.store().unwrap();
    let path = store.directory(&good.id).unwrap().join("capture.json");
    files::write(&path, &json!({"changed":true}), CAPTURE_BYTES).unwrap();
    assert!(store.capture(&good.id).is_err());
    assert!(
        storage::Store::open(root.path())
            .unwrap()
            .read_checkpoint()
            .unwrap()
            .proposals
            .is_empty()
    );
}

#[test]
fn preparation_tasks_cancellation_remains_responsive_while_a_worker_is_finishing() {
    let (_root, context, runtime) = fixture();
    let (started, reached) = std::sync::mpsc::sync_channel(1);
    let (release, waiting) = std::sync::mpsc::sync_channel(1);
    let waiting = std::sync::Mutex::new(waiting);
    let record = runtime
        .start(
            &context,
            &input("acme-finishing"),
            &|| Ok(()),
            Box::new(move |_, data| {
                started.send(()).unwrap();
                waiting
                    .lock()
                    .unwrap()
                    .recv_timeout(std::time::Duration::from_secs(5))
                    .unwrap();
                Ok(data)
            }),
        )
        .unwrap()
        .unwrap();
    reached
        .recv_timeout(std::time::Duration::from_secs(5))
        .unwrap();
    let store = runtime.store().unwrap();
    assert_eq!(store.get(&record.id).unwrap().status, "working");
    let reader = storage::objects::read_lease(&store.root, None).unwrap();
    let checks = std::cell::Cell::new(0);
    let checkpoint = || {
        checks.set(checks.get() + 1);
        if checks.get() == 3 {
            Err(crate::policy::Error::Interrupted)
        } else {
            Ok(())
        }
    };
    assert!(matches!(
        store.cancel(&record.id, &checkpoint),
        Err(Error::Policy(crate::policy::Error::Interrupted))
    ));
    assert!(!store.get(&record.id).unwrap().cancel_requested);
    drop(reader);
    store.cancel(&record.id, &|| Ok(())).unwrap();
    assert!(store.get(&record.id).unwrap().cancel_requested);
    release.send(()).unwrap();
    runtime.join();
    assert_eq!(store.get(&record.id).unwrap().status, "cancelled");
}

#[test]
fn preparation_tasks_recover_interrupted_owners_without_replaying_or_creating_proposals() {
    let (root, context, runtime) = fixture();
    let store = runtime.store().unwrap();
    let (record, owner) = store
        .reserve(&input("acme-interrupted"), &|| Ok(()))
        .unwrap()
        .unwrap();
    let observer = Runtime::new(&context);
    assert_eq!(
        Runtime::new(&context)
            .store()
            .unwrap()
            .get(&record.id)
            .unwrap()
            .status,
        "working"
    );
    drop(owner);
    let record_path = store.directory(&record.id).unwrap().join("record.json");
    let recorded = std::fs::read(&record_path).unwrap();
    let other_poll =
        storage::objects::read_lease(&store.directory(&record.id).unwrap(), None).unwrap();
    assert_eq!(
        observer
            .observation_store()
            .observe(&record.id, true, &|| Ok(()))
            .unwrap()
            .record
            .status,
        "failed"
    );
    assert_eq!(std::fs::read(&record_path).unwrap(), recorded);
    assert_eq!(store.get(&record.id).unwrap().status, "working");
    drop(other_poll);
    // Actual mutating access still persists recovery after prior observation.
    assert_eq!(
        observer.store().unwrap().get(&record.id).unwrap().status,
        "failed"
    );
    let reopened = Runtime::new(&context);
    let failed = reopened.store().unwrap().get(&record.id).unwrap();
    assert_eq!(failed.status, "failed");
    assert_eq!(failed.code.as_deref(), Some("interrupted"));
    assert_eq!(failed.id, record.id);
    assert!(
        storage::Store::open(root.path())
            .unwrap()
            .read_checkpoint()
            .unwrap()
            .proposals
            .is_empty()
    );
    let (retry, owner) = reopened
        .store()
        .unwrap()
        .reserve(&input("acme-interrupted"), &|| Ok(()))
        .unwrap()
        .unwrap();
    assert_eq!(retry.id, record.id);
    assert!(owner.is_none());
}

#[test]
fn preparation_task_observation_never_repairs_a_missing_mutex() {
    let (_root, context, runtime) = fixture();
    let store = runtime.store().unwrap();
    let (record, owner) = store
        .reserve(&input("acme-observe"), &|| Ok(()))
        .unwrap()
        .unwrap();
    drop(owner);
    let owner_mutex = store.directory(&record.id).unwrap().join(".objects.lock");
    std::fs::remove_file(&owner_mutex).unwrap();
    let record_path = store.directory(&record.id).unwrap().join("record.json");
    let recorded = std::fs::read(&record_path).unwrap();
    let reopened = Runtime::new(&context);
    let observer = reopened.observation_store();
    let recorded_status = observer
        .observe(&record.id, true, &|| Ok(()))
        .unwrap()
        .record;
    assert_eq!(recorded_status.status, "working");
    assert!(recorded_status.message.contains("unchecked"));
    assert!(!owner_mutex.exists());
    assert_eq!(std::fs::read(&record_path).unwrap(), recorded);
    assert!(observer.observe(&record.id, true, &|| Ok(())).is_ok());
    assert_eq!(std::fs::read(&record_path).unwrap(), recorded);
    assert!(!owner_mutex.exists());
}

#[test]
fn preparation_tasks_cancel_intent_wins_late_completion_and_terminal_rewrites_refuse() {
    let (root, _, runtime) = fixture();
    let store = runtime.store().unwrap();
    let (record, _owner) = store
        .reserve(&input("acme-cancel"), &|| Ok(()))
        .unwrap()
        .unwrap();
    store.cancel(&record.id, &|| Ok(())).unwrap();
    assert!(store.get(&record.id).unwrap().cancel_requested);
    store
        .settle(
            &record.id,
            "completed",
            None,
            "late completion",
            Some(("a".repeat(64), "b".repeat(64))),
        )
        .unwrap();
    let cancelled = store.get(&record.id).unwrap();
    assert_eq!(cancelled.status, "cancelled");
    assert_eq!(cancelled.code.as_deref(), Some("cancelled"));
    let path = store.directory(&record.id).unwrap().join("record.json");
    let before = std::fs::read(&path).unwrap();
    store
        .settle(&record.id, "failed", None, "late failure", None)
        .unwrap();
    store.cancel(&record.id, &|| Ok(())).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert!(
        storage::Store::open(root.path())
            .unwrap()
            .read_checkpoint()
            .unwrap()
            .proposals
            .is_empty()
    );
}

/// The schema-1 record as engines before failure codes decode it.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
#[expect(dead_code, reason = "decoding is the contract under test")]
struct SchemaOneRecord {
    schema: u8,
    tool: String,
    id: String,
    project: String,
    engine: String,
    key: String,
    request_digest: String,
    base_binding: String,
    created: u64,
    ttl_ms: u64,
    updated: u64,
    status: String,
    message: String,
    cancel_requested: bool,
    capture_digest: Option<String>,
    result_digest: Option<String>,
}

#[test]
fn preparation_tasks_failure_codes_stay_readable_by_schema_one_engines() {
    let (_root, _, runtime) = fixture();
    let store = runtime.store().unwrap();
    let (record, owner) = store
        .reserve(&input("acme-coded-failure"), &|| Ok(()))
        .unwrap()
        .unwrap();
    store
        .settle(
            &record.id,
            "failed",
            Some("invalid_input"),
            "Invalid input: acme",
            None,
        )
        .unwrap();
    let directory = store.directory(&record.id).unwrap();
    let path = directory.join("record.json");
    let stored: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let older: SchemaOneRecord = serde_json::from_value(stored.clone()).unwrap();
    assert_eq!(older.status, "failed");
    let failed = store.get(&record.id).unwrap();
    assert_eq!(failed.code.as_deref(), Some("invalid_input"));
    let observed = store.observe(&record.id, true, &|| Ok(())).unwrap();
    assert_eq!(observed.record.code.as_deref(), Some("invalid_input"));
    assert!(observed.result.is_none());

    // A record written without a code, and one from a build that kept the
    // code in record.json, both decode.
    let mut uncoded = stored;
    uncoded["result_digest"] = Value::Null;
    std::fs::write(&path, uncoded.to_string()).unwrap();
    assert_eq!(store.get(&record.id).unwrap().code, None);
    uncoded["code"] = json!("interrupted");
    std::fs::write(&path, uncoded.to_string()).unwrap();
    assert_eq!(
        store.get(&record.id).unwrap().code.as_deref(),
        Some("interrupted")
    );
    drop(owner);
    let mut expired = failed;
    expired.created = clock::now_ms().unwrap() - TTL_MS - 1;
    expired.updated = expired.created;
    store.save(&expired).unwrap();
    let stored = files::read(&path, super::super::META_BYTES).unwrap();
    assert!(serde_json::from_value::<SchemaOneRecord>(stored).is_ok());
    store
        .reserve(&input("acme-after-expiry"), &|| Ok(()))
        .unwrap();
    assert!(!directory.exists());
}

#[test]
fn preparation_failure_messages_keep_their_bound_at_a_character_boundary() {
    let message = format!("{}é tail", "a".repeat(MESSAGE_BYTES - 4));
    let cut = bounded(&message, MESSAGE_BYTES);
    assert!(cut.len() <= MESSAGE_BYTES);
    assert!(cut.ends_with('…'), "{cut}");
    assert!(message.starts_with(cut.trim_end_matches('…')));
    assert_eq!(bounded("short", MESSAGE_BYTES), "short");
}

#[test]
fn preparation_failure_keeps_the_cause_and_recovery_for_long_diagnostics() {
    let (_root, context, _) = fixture();
    let variables = (0..64)
        .map(|number| format!("{}_{number:02}", "acme".repeat(15)))
        .collect();
    let reason = "invalid transport URL";
    let error = crate::policy::Error::mcp_defaults("acme", &variables, reason);
    assert!(error.to_string().len() > MESSAGE_BYTES);
    let (code, message) = preparation_failure(&context, &error.into());
    assert_eq!(code, "invalid_input");
    assert!(message.len() <= MESSAGE_BYTES);
    assert!(message.contains(reason), "{message}");
    assert!(
        message.ends_with(&format!("… {TASK_RECOVERY}")),
        "{message}"
    );
}

#[test]
fn preparation_tasks_reserve_execution_and_record_capacity_before_acceptance() {
    let (_root, _, runtime) = fixture();
    let store = runtime.store().unwrap();
    let (first, one) = store
        .reserve(&input("acme-one"), &|| Ok(()))
        .unwrap()
        .unwrap();
    let (second, two) = store
        .reserve(&input("acme-two"), &|| Ok(()))
        .unwrap()
        .unwrap();
    assert!(
        store
            .reserve(&input("acme-third"), &|| Ok(()))
            .unwrap()
            .is_none()
    );
    assert_eq!(store.entries().unwrap().len(), 2);
    store
        .settle(&first.id, "failed", None, "fixture completion", None)
        .unwrap();
    store
        .settle(&second.id, "failed", None, "fixture completion", None)
        .unwrap();
    drop((one, two));
    for index in 2..MAX_RECORDS {
        let (record, owner) = store
            .reserve(&input(&format!("acme-{index}")), &|| Ok(()))
            .unwrap()
            .unwrap();
        store
            .settle(&record.id, "failed", None, "fixture completion", None)
            .unwrap();
        drop(owner);
    }
    assert!(
        store
            .reserve(&input("acme-full"), &|| Ok(()))
            .unwrap()
            .is_none()
    );
    assert_eq!(store.entries().unwrap().len(), MAX_RECORDS);
}

#[test]
fn preparation_tasks_idempotency_expiry_and_cancelled_creation_keep_exact_records() {
    let (_root, _, runtime) = fixture();
    let store = runtime.store().unwrap();
    assert!(
        store
            .reserve(&input("acme-no-commit"), &|| Err(
                crate::policy::Error::Interrupted
            ))
            .is_err()
    );
    let args = input("acme-dedup");
    let (record, owner) = store.reserve(&args, &|| Ok(())).unwrap().unwrap();
    let (same, duplicate) = store.reserve(&args, &|| Ok(())).unwrap().unwrap();
    assert_eq!(same.id, record.id);
    assert!(duplicate.is_none());
    let mut changed = args;
    changed["agent_reason"] = json!("Changed intent");
    assert!(store.reserve(&changed, &|| Ok(())).is_err());
    drop(owner);
    let mut expired = record;
    expired.status = "failed".into();
    expired.created = clock::now_ms().unwrap() - TTL_MS - 1;
    expired.updated = expired.created;
    store.save(&expired).unwrap();
    assert!(matches!(store.get(&expired.id), Err(Error::Missing)));
    store.reserve(&input("acme-next"), &|| Ok(())).unwrap();
    assert!(!store.directory(&expired.id).unwrap().exists());
}

#[test]
fn preparation_tasks_keep_an_aged_owned_worker_live_until_settlement() {
    for cancel in [false, true] {
        let (_root, context, runtime) = fixture();
        let store = runtime.store().unwrap();
        let arguments = input("acme-owned");
        let (mut record, owner) = store.reserve(&arguments, &|| Ok(())).unwrap().unwrap();
        let _owner = owner.unwrap();
        record.created = clock::now_ms().unwrap() - TTL_MS - 1;
        record.updated = record.created;
        store.save(&record).unwrap();

        let observation = store.observe(&record.id, false, &|| Ok(())).unwrap();
        assert_eq!(observation.record.status, "working");
        let (replayed, duplicate) = store.reserve(&arguments, &|| Ok(())).unwrap().unwrap();
        assert_eq!(replayed.id, record.id);
        assert!(duplicate.is_none());
        if cancel {
            store.cancel(&record.id, &|| Ok(())).unwrap();
        }
        let publish: Publish = Box::new(|_, data| Ok(data));
        store.run(&record.id, &context, &arguments, &publish);
        let outcome = store.observe(&record.id, true, &|| Ok(())).unwrap();
        assert_eq!(
            outcome.record.status,
            if cancel { "cancelled" } else { "completed" }
        );
        assert_eq!(outcome.result.is_some(), !cancel);
    }
}

#[test]
fn preparation_tasks_completed_worker_keeps_its_result_while_settlement_waits() {
    use clap::Parser as _;
    use std::{sync::mpsc, thread};

    let (_root, context, runtime) = fixture();
    let store = runtime.store().unwrap();
    let arguments = input("acme-settlement");
    let (record, owner) = store.reserve(&arguments, &|| Ok(())).unwrap().unwrap();
    let logs = assert_fs::TempDir::new().unwrap();
    let cli = crate::cli::Cli::parse_from([
        "shield",
        "--debug-log-dir",
        logs.path().to_str().unwrap(),
        "status",
    ]);
    let log = std::sync::Arc::new(crate::diagnostics::Log::open(&cli));
    let trace = log
        .request("mcp", "preparation_settlement", None, None)
        .unwrap();
    thread::scope(|scope| {
        let (publishing, ready) = mpsc::channel();
        let (release, proceed) = mpsc::channel();
        let worker_store = &store;
        let id = record.id.as_str();
        let request = trace.clone();
        let worker = scope.spawn(move || {
            let _scope = request.enter();
            let _owner = owner.unwrap();
            let publish: Publish = Box::new(move |_, data| {
                publishing.send(()).unwrap();
                proceed.recv_timeout(Duration::from_secs(5)).unwrap();
                Ok(data)
            });
            worker_store.run(id, &context, &arguments, &publish);
        });
        ready.recv_timeout(Duration::from_secs(5)).unwrap();
        let writer = Directory::enter(&store.root).unwrap();
        let checks = std::cell::Cell::new(0);
        assert!(matches!(
            store.observe(id, true, &|| {
                checks.set(checks.get() + 1);
                if checks.get() == 3 {
                    Err(crate::policy::Error::Interrupted)
                } else {
                    Ok(())
                }
            }),
            Err(Error::Policy(crate::policy::Error::Interrupted))
        ));
        release.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while trace.recorded_count("state.object_lease_waits") == 0 {
            assert!(
                !worker.is_finished(),
                "worker exited without waiting to settle"
            );
            assert!(Instant::now() < deadline, "worker never reached settlement");
            thread::sleep(Duration::from_millis(5));
        }
        assert!(store.directory(id).unwrap().join("result.json").is_file());
        assert_eq!(store.get(id).unwrap().status, "working");
        drop(writer);
        worker.join().unwrap();
    });
    trace.finish("success");
    let observed = store.observe(&record.id, true, &|| Ok(())).unwrap();
    assert_eq!(observed.record.status, "completed");
    assert_eq!(
        observed.result.unwrap()["data"]["preparation_task_id"],
        record.id
    );
    assert!(store.capture(&record.id).is_ok());
}

#[test]
fn preparation_tasks_worker_finishes_private_capture_without_creating_live_authority() {
    let (root, context, runtime) = fixture();
    let before = storage::Store::open(root.path())
        .unwrap()
        .read_checkpoint()
        .unwrap()
        .policy_revision;
    let record = runtime
        .start(
            &context,
            &input("acme-worker"),
            &|| Ok(()),
            Box::new(|_, value| Ok(value)),
        )
        .unwrap()
        .unwrap();
    runtime.join();
    let store = runtime.store().unwrap();
    let completed = store.observe(&record.id, true, &|| Ok(())).unwrap();
    assert_eq!(
        completed.record.status, "completed",
        "{}",
        completed.record.message
    );
    assert_eq!(
        completed.result.unwrap()["data"]["preparation_task_id"],
        record.id
    );
    assert!(store.capture(&record.id).is_ok());
    let state = storage::Store::open(root.path())
        .unwrap()
        .read_checkpoint()
        .unwrap();
    assert_eq!(state.policy_revision, before);
    assert!(state.proposals.is_empty());
    let reopened = Runtime::new(&context);
    let checkpoint_path = root.path().join(".shield/state/state.json");
    let checkpoint = std::fs::read(&checkpoint_path).unwrap();
    let record_path = store.directory(&record.id).unwrap().join("record.json");
    let recorded = std::fs::read(&record_path).unwrap();
    let observed = reopened
        .observation_store()
        .observe(&record.id, true, &|| Ok(()))
        .unwrap();
    assert!(observed.result.is_some());
    assert_eq!(std::fs::read(&checkpoint_path).unwrap(), checkpoint);
    assert_eq!(std::fs::read(&record_path).unwrap(), recorded);
    assert_eq!(
        reopened.store().unwrap().get(&record.id).unwrap().status,
        "completed"
    );
}

#[cfg(unix)]
#[test]
fn copied_task_directories_are_repaired_only_by_owned_writers() {
    use std::os::unix::fs::{PermissionsExt as _, symlink};
    fn copy(from: &Path, to: &Path) {
        std::fs::create_dir(to).unwrap();
        for entry in std::fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            let target = to.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                copy(&entry.path(), &target);
            } else {
                std::fs::copy(entry.path(), target).unwrap();
            }
        }
    }
    let (_original, _, original) = fixture();
    let source = original.store().unwrap();
    let (old, owner) = source
        .reserve(&input("acme-before-copy"), &|| Ok(()))
        .unwrap()
        .unwrap();
    drop(owner);
    let (_copied, current, runtime) = fixture();
    let target = runtime.observation_store();
    copy(&source.root, &target.root);
    let old_directory = target.directory(&old.id).unwrap();
    let neighbor = target.root.join("acme-user-neighbor");
    std::fs::create_dir(&neighbor).unwrap();
    std::fs::write(neighbor.join("keep.txt"), b"Acme untouched").unwrap();
    let outside = assert_fs::TempDir::new().unwrap();
    std::fs::set_permissions(outside.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
    let link = target.root.join("e".repeat(64));
    symlink(outside.path(), &link).unwrap();
    let record_path = old_directory.join("record.json");
    let recorded = std::fs::read(&record_path).unwrap();
    for path in [&target.root, &old_directory, &neighbor] {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    assert!(target.observe(&old.id, true, &|| Ok(())).is_err());
    assert_eq!(std::fs::read(&record_path).unwrap(), recorded);
    for path in [&target.root, &old_directory, &neighbor] {
        assert_eq!(
            std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o755
        );
    }
    let writer = runtime.store().unwrap();
    assert_eq!(
        std::fs::metadata(&writer.root)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert_eq!(
        std::fs::metadata(&old_directory)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    let (fresh, _owner) = writer
        .reserve(&input("acme-after-copy"), &|| Ok(()))
        .unwrap()
        .unwrap();
    assert_eq!(fresh.project, current.project_id);
    assert!(writer.observe(&old.id, true, &|| Ok(())).is_err());
    assert!(!old_directory.exists());
    assert_eq!(
        std::fs::metadata(&neighbor).unwrap().permissions().mode() & 0o777,
        0o755
    );
    assert_eq!(
        std::fs::read(neighbor.join("keep.txt")).unwrap(),
        b"Acme untouched"
    );
    assert!(
        std::fs::symlink_metadata(link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        std::fs::metadata(outside.path())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o755
    );
}

#[cfg(unix)]
#[test]
fn preparation_tasks_refuse_linked_records_without_touching_foreign_data() {
    let (_root, _, runtime) = fixture();
    let store = runtime.store().unwrap();
    let (record, owner) = store
        .reserve(&input("acme-link"), &|| Ok(()))
        .unwrap()
        .unwrap();
    drop(owner);
    let foreign = assert_fs::TempDir::new().unwrap();
    let target = foreign.path().join("foreign.json");
    std::fs::write(&target, b"Acme private bytes").unwrap();
    let path = store.directory(&record.id).unwrap().join("record.json");
    std::fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink(&target, &path).unwrap();
    assert!(store.get(&record.id).is_err());
    assert_eq!(std::fs::read(&target).unwrap(), b"Acme private bytes");
}
