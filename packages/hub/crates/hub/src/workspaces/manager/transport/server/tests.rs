//! Hub's manager on real runtime endpoints: routing before state access,
//! reserved controls, owned-work holds and graceful exit.

use super::*;
use crate::workspaces::model::id;
use canonic_supervisor_kit::{client, frame, protocol::Reply};
use std::{fs, time::Instant};

/// A manager's lease, identity and engine for `root`, ready to serve.
fn manager(root: &Path) -> (Arc<Lease>, Identity, Arc<Engine>) {
    let root = storage::prepare(root).unwrap();
    let lease = Arc::new(Lease::acquire(&runtime_root(&root).unwrap(), Duration::ZERO).unwrap());
    let identity = identity().unwrap();
    let engine = Arc::new(
        Engine::open_manager(&root, &lease, identity.manager_id.clone(), Admission::new()).unwrap(),
    );
    (lease, identity, engine)
}

fn temp() -> assert_fs::TempDir {
    #[cfg(target_os = "macos")]
    let parent = "/private/tmp";
    #[cfg(not(target_os = "macos"))]
    let parent = "/tmp";
    assert_fs::TempDir::new_in(parent).unwrap()
}

fn ready(root: &Path) {
    let runtime = runtime_root(root).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while client::connect(&runtime, None, &client::Options::default()).is_err() {
        assert!(Instant::now() < deadline, "listener did not become ready");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn call(root: &Path, protocol: u32, action: Action) -> canonic_supervisor_kit::Result<Reply> {
    client::call(
        &runtime_root(root).unwrap(),
        &Request {
            protocol,
            request_id: id().unwrap(),
            requires: vec![super::super::state_requirement(root).unwrap()],
            payload: serde_json::to_value(Payload::Action(action)).unwrap(),
        },
        &client::Options::default(),
    )
}

/// Copies regular files and folders, as a user's recursive copy does.
fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let kind = entry.file_type().unwrap();
        if kind.is_dir() {
            copy_tree(&entry.path(), &to.join(entry.file_name()));
        } else if kind.is_file() {
            fs::copy(entry.path(), to.join(entry.file_name())).unwrap();
        }
    }
    fs::set_permissions(to, fs::metadata(from).unwrap().permissions()).unwrap();
}

#[test]
fn a_recreated_or_copied_project_cannot_use_the_moved_managers_endpoint() {
    let temp = temp();
    let project = temp.path().join("acme");
    fs::create_dir(&project).unwrap();
    let root = project.join(crate::workspaces::project::STATE);
    let (lease, identity, engine) = manager(&root);
    let work = engine.pins.admission().hold().unwrap();
    let owner = Arc::clone(&engine);
    let server = std::thread::spawn(move || serve_engine(lease, identity, &owner, EMPTY_GRACE));
    ready(&root);
    let expected_binding = storage::manager_binding(&root).unwrap().unwrap();
    let ping = super::super::request_with(&root, Action::Ping, false, true);
    let details = super::super::control(&root, &control::Action::Identity, None);
    let old_sequence = engine.store.lock().unwrap().state.sequence;
    let moved = temp.path().join("acme-moved");
    fs::rename(&project, &moved).unwrap();
    fs::create_dir(&project).unwrap();
    let mut results = Vec::new();
    for case in ["empty", "initialized", "copied"] {
        if case == "initialized" {
            let replacement = temp.path().join("replacement-state");
            drop(storage::Store::open(&replacement).unwrap());
            fs::create_dir_all(root.parent().unwrap()).unwrap();
            fs::rename(replacement, &root).unwrap();
        }
        if case == "copied" {
            // A copy of the moved state carries its capability back here.
            fs::remove_dir_all(&root).unwrap();
            copy_tree(&moved.join(crate::workspaces::project::STATE), &root);
            assert_eq!(
                storage::manager_binding(&root)
                    .unwrap()
                    .unwrap()
                    .capability(),
                expected_binding.capability()
            );
        }
        let initialized = case;
        let ordinary =
            super::super::request_with(&root, Action::List { removed: false }, false, true);
        let control = super::super::control(&root, &control::Action::Identity, None);
        let foreground = super::super::begin_execution(
            &root,
            Action::RunTargets {
                workspace: "absent".into(),
                targets: vec!["absent".into()],
                request_id: id().unwrap(),
                detach: false,
                show_private: false,
                environment: std::collections::BTreeMap::new(),
                overrides: std::collections::BTreeMap::new(),
                config: None,
                reviewed_startup: None,
            },
        )
        .map(|_| Value::Null);
        let drain = crate::workspaces::client::controls::drain(&root, None, None);
        let incorrectly_drained = drain.is_ok();
        results.push((initialized, ordinary, control, foreground, drain));
        if incorrectly_drained {
            break;
        }
    }
    let sequence = engine.store.lock().unwrap().state.sequence;
    drop(work);
    let _ = engine.pins.admission().drain();
    server.join().unwrap().unwrap();
    for identity in [ping.unwrap(), details.unwrap()] {
        assert_eq!(identity["root_id"], expected_binding.root_id);
        assert!(identity.get("state_identity").is_none());
        assert_eq!(identity["state_capability"], expected_binding.capability());
    }
    for (initialized, ordinary, control, foreground, drain) in results {
        for result in [ordinary, control, foreground, drain] {
            let error = result.unwrap_err();
            assert_eq!(
                error.code, "manager_identity_mismatch",
                "{initialized}: {error}"
            );
            assert_eq!(error.context["request_sent"], false);
        }
    }
    assert_eq!(sequence, old_sequence);
}

#[test]
fn a_manager_refuses_a_retired_shield_launch_input_before_replay() {
    use crate::execution::graph::CommandAdmission;

    let temp = temp();
    let root = temp.path().join("profile");
    let checkout = temp.path().join("checkout");
    fs::create_dir(&checkout).unwrap();
    let (_lease, _identity, engine) = manager(&root);
    let operation = engine
        .reserve("acme".into(), &checkout, &checkout, &id().unwrap())
        .unwrap()
        .0;
    engine
        .work(&operation.id, &operation.generation_id, false)
        .unwrap();
    let execution = id().unwrap();
    // A request that names a recorded execution normally reaches replay and
    // reports a conflict for different arguments. Retired input is refused
    // first, regardless of the outcome of any earlier request.
    lock(&engine.store)
        .unwrap()
        .state
        .executions
        .admit_command_into(&CommandAdmission {
            id: &execution,
            operation_id: &id().unwrap(),
            workspace: &operation.workspace_id,
            manager: &engine.manager_id,
            request_digest: "earlier-request",
            generation: &id().unwrap(),
            kind: "exec",
            timeout_ms: 86_400_000,
            binding: None,
            agent_kind: None,
        })
        .unwrap();
    let capability = super::super::state_requirement(&root).unwrap();
    let manager = Manager {
        engine: Arc::clone(&engine),
        state_capability: capability.clone(),
    };
    let (_client, stream) = UnixStream::pair().unwrap();
    engine.pins.admission().ready();
    let permit = engine.pins.admission().enter(false).unwrap();
    let context = Context {
        permit: &permit,
        stream: &stream,
    };
    for (environment, expected) in [
        (json!({}), "request_conflict"),
        (
            json!({"SHIELD_LAUNCH_TOKEN":"fixture"}),
            "shield_mode_retired",
        ),
    ] {
        let action = Action::AdHoc {
            input: serde_json::from_value(json!({
                "workspace":"acme", "request_id":execution, "kind":"exec",
                "argv":["/usr/bin/true"], "environment":environment,
            }))
            .unwrap(),
        };
        let request = Request {
            protocol: VERSION,
            request_id: execution.clone(),
            requires: vec![capability.clone()],
            payload: serde_json::to_value(Payload::Action(action)).unwrap(),
        };
        let Err(ProductError(error)) = manager.open(&request, &context) else {
            panic!("manager accepted this request");
        };
        assert_eq!(error["code"], expected, "{error}");
        assert!(lock(&engine.execution_owners).unwrap().is_empty());
    }
}

#[test]
fn a_client_lost_during_admission_releases_its_owner_before_any_reply() {
    let temp = temp();
    let root = temp.path().join("profile");
    let (_lease, _identity, engine) = manager(&root);
    let (client, admitted) = UnixStream::pair().unwrap();
    let execution = id().unwrap();
    register_owner(&engine, &admitted, &execution, true, false)
        .unwrap()
        .expect("a new execution gets an owner");
    assert_eq!(engine.pins.admission().snapshot().held, 1);
    drop(client);
    // Planning checks this owner before committing, so no service starts.
    let deadline = Instant::now() + Duration::from_secs(5);
    while lock(&engine.execution_owners)
        .unwrap()
        .contains_key(&execution)
    {
        assert!(Instant::now() < deadline, "a lost client kept its owner");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(engine.pins.admission().snapshot().held, 0);
}

#[cfg(target_os = "macos")]
#[test]
fn a_delivery_requires_the_live_foreground_owners_original_process() {
    use crate::execution::graph::CommandAdmission;
    use std::os::unix::net::UnixListener;

    let temp = temp();
    let (_lease, _identity, engine) = manager(&temp.path().join("profile"));
    let socket = temp.path().join("owner");
    let listener = UnixListener::bind(&socket).unwrap();
    let owner = UnixStream::connect(&socket).unwrap();
    let (stream, _) = listener.accept().unwrap();
    let _request = UnixStream::connect(&socket).unwrap();
    let (request, _) = listener.accept().unwrap();
    let caller = caller::Caller::peer(&request, caller::Hints::default(), false).unwrap();
    let process = caller::peer_process(&stream).unwrap().unwrap();
    let execution = id().unwrap();
    let workspace = id().unwrap();
    lock(&engine.store)
        .unwrap()
        .state
        .executions
        .admit_command_into(&CommandAdmission {
            id: &execution,
            operation_id: &id().unwrap(),
            workspace: &workspace,
            manager: &engine.manager_id,
            request_digest: "fixture",
            generation: &id().unwrap(),
            kind: "exec",
            timeout_ms: u64::MAX,
            binding: None,
            agent_kind: None,
        })
        .unwrap();
    let admits = || owns_delivery(&engine, &caller, &workspace, &execution).unwrap();
    assert!(!admits(), "a live execution alone gives no authority");
    lock(&engine.execution_owners).unwrap().insert(
        execution.clone(),
        ExecutionOwner {
            token: id().unwrap(),
            stream,
            process: None,
            connection: None,
            ready: true,
            handover: true,
        },
    );
    let set_process = |process| {
        lock(&engine.execution_owners)
            .unwrap()
            .get_mut(&execution)
            .unwrap()
            .process = process;
    };
    assert!(!admits(), "an unobserved owner gives no authority");
    set_process(Some(crate::execution::process::model::Native {
        birth_seconds: process.birth_seconds + 1,
        ..process.clone()
    }));
    assert!(!admits(), "a reused PID gives no authority");
    set_process(Some(process));
    assert!(admits(), "the owner is verified on its separate request");
    drop(owner);
    assert!(!admits(), "a closed owner channel gives no authority");
}

#[test]
fn a_busy_store_does_not_block_protocol_refusals() {
    let temp = temp();
    let root = temp.path().join("profile");
    let (lease, identity, engine) = manager(&root);
    let work = engine.pins.admission().hold().unwrap();
    let owner = Arc::clone(&engine);
    let server = std::thread::spawn(move || serve_engine(lease, identity, &owner, EMPTY_GRACE));
    ready(&root);
    let store = engine.store.lock().unwrap();
    // Protocol refusal needs no state access and must arrive even while
    // another worker retains the registry for a lifecycle publication.
    let refused = call(&root, VERSION + 1, Action::List { removed: false });
    drop(store);
    drop(work);
    assert!(engine.pins.admission().drain());
    server.join().unwrap().unwrap();
    assert!(matches!(refused, Err(RuntimeError::Incompatible)));
}

#[test]
fn a_workspace_stop_waiting_on_admission_leaves_the_control_worker_free() {
    let temp = temp();
    let root = temp.path().join("profile");
    let checkout = temp.path().join("checkout");
    fs::create_dir(&checkout).unwrap();
    let (lease, identity, engine) = manager(&root);
    let operation = engine
        .reserve("acme".into(), &checkout, &checkout, &id().unwrap())
        .unwrap()
        .0;
    engine
        .work(&operation.id, &operation.generation_id, false)
        .unwrap();
    // Stands in for run_targets planning under the workspace's admission lock.
    let admission = engine.workspace_lock(&operation.workspace_id).unwrap();
    let planning = admission.lock().unwrap();
    let owner = Arc::clone(&engine);
    let server = std::thread::spawn(move || serve_engine(lease, identity, &owner, EMPTY_GRACE));
    ready(&root);
    let stop_root = root.clone();
    let stop = std::thread::spawn(move || {
        super::super::caller_request(
            &stop_root,
            crate::workspaces::closure::caller::Request {
                caller_version: 2,
                hints: crate::workspaces::closure::caller::Hints::default(),
                allow_self_stop: false,
                action: crate::workspaces::closure::caller::Action::Workspace {
                    workspace: "acme".into(),
                    request_id: id().unwrap(),
                    reviewed_stops: None,
                },
            },
        )
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while engine.pins.admission().snapshot().work == 0 {
        assert!(Instant::now() < deadline, "workspace stop was not admitted");
        std::thread::yield_now();
    }
    // Bounded so a regression fails instead of hanging the suite.
    let (sender, receiver) = std::sync::mpsc::channel();
    let control_root = root.clone();
    std::thread::spawn(move || {
        let _ = sender.send(super::super::control(
            &control_root,
            &control::Action::Identity,
            None,
        ));
    });
    let identity = receiver.recv_timeout(Duration::from_secs(5));
    drop(planning);
    let stopped = stop.join().unwrap();
    assert!(engine.pins.admission().drain());
    server.join().unwrap().unwrap();
    let identity = identity.expect("controls waited behind a workspace stop");
    assert!(identity.unwrap()["manager_id"].is_string());
    stopped.unwrap();
}

#[test]
fn quiet_work_pins_the_manager_and_observers_cannot_keep_an_empty_manager_alive() {
    let temp = temp();
    let root = temp.path().join("profile");
    let checkout = temp.path().join("checkout");
    fs::create_dir(&checkout).unwrap();
    let (lease, identity, engine) = manager(&root);
    let operation = engine
        .reserve("acme".into(), &checkout, &checkout, &id().unwrap())
        .unwrap()
        .0;
    engine
        .work(&operation.id, &operation.generation_id, false)
        .unwrap();
    let work = engine.pins.admission().hold().unwrap();
    let owner = Arc::clone(&engine);
    let server = std::thread::spawn(move || {
        serve_engine(lease, identity, &owner, Duration::from_millis(200))
    });
    ready(&root);
    std::thread::sleep(Duration::from_millis(400));
    assert!(
        !server.is_finished(),
        "quiet owned work lost its supervisor"
    );
    drop(work);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !server.is_finished() {
        // Neither registration/history nor repeated observers renew grace.
        match call(
            &root,
            VERSION,
            Action::Status {
                workspace: "acme".into(),
            },
        ) {
            Ok(_)
            | Err(
                RuntimeError::Draining
                | RuntimeError::Absent
                | RuntimeError::Starting
                | RuntimeError::OutcomeUnknown(_),
            ) => {}
            Err(error) => panic!("{error}"),
        }
        assert!(
            Instant::now() < deadline,
            "observers prevented empty retirement"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    server.join().unwrap().unwrap();
    assert!(!root.join("control.sock").exists());
    let state = storage::Store::snapshot(&root).unwrap();
    assert_eq!(state.workspaces.len(), 1);
    assert!(state.executions.executions.is_empty());
    crate::workspaces::engine::release(engine);
    let next = Engine::open(&root).unwrap();
    assert_eq!(
        next.control_identity().unwrap()["lifecycle_events"]
            .as_array()
            .unwrap()
            .last()
            .unwrap()["reason"],
        "empty_grace"
    );
}

#[test]
fn an_empty_manager_retires_and_releases_both_endpoints_and_the_writer_lease() {
    let temp = temp();
    let root = temp.path().join("profile");
    serve_with_grace(&root, Duration::from_millis(10)).unwrap();
    assert!(!root.join("manager.sock").exists());
    assert!(!root.join("control.sock").exists());
    assert_eq!(storage::Store::snapshot(&root).unwrap().sequence, 0);
    let _next = Engine::open(&root).unwrap();
}

#[test]
fn a_helper_losing_the_lease_exits_without_serving() {
    let temp = temp();
    let root = temp.path().join("profile");
    let _owner = Engine::open(&root).unwrap();
    serve_with_grace(&root, EMPTY_GRACE).unwrap();
    assert!(!root.join("manager.sock").exists());
}

#[test]
fn inspection_reads_committed_records_while_the_manager_drains() {
    let temp = temp();
    let root = temp.path().join("profile");
    let (lease, identity, engine) = manager(&root);
    let work = engine.pins.admission().hold().unwrap();
    let owner = Arc::clone(&engine);
    let server = std::thread::spawn(move || serve_engine(lease, identity, &owner, EMPTY_GRACE));
    ready(&root);
    assert!(engine.pins.admission().drain());
    // The draining manager refuses new requests; inspection reads committed
    // records instead of failing.
    let listed = super::super::request_with(&root, Action::List { removed: false }, false, true);
    drop(work);
    server.join().unwrap().unwrap();
    assert!(listed.is_ok(), "{:?}", listed.err());
}

#[test]
fn a_busy_retirement_reports_owned_work_and_keeps_serving() {
    let temp = temp();
    let root = temp.path().join("profile");
    let checkout = temp.path().join("checkout");
    fs::create_dir(&checkout).unwrap();
    let (lease, identity, engine) = manager(&root);
    let manager_id = identity.manager_id.clone();
    // An unfinished operation this manager owns pins it.
    engine
        .reserve("acme".into(), &checkout, &checkout, &id().unwrap())
        .unwrap();
    let owner = Arc::clone(&engine);
    let server = std::thread::spawn(move || serve_engine(lease, identity, &owner, EMPTY_GRACE));
    ready(&root);
    let refused = super::super::control(
        &root,
        &control::Action::RetireIfEmpty {
            manager_id: manager_id.clone(),
        },
        None,
    )
    .unwrap_err();
    assert_eq!(refused.code, "manager_busy");
    assert!(refused.message.contains("operation"), "{}", refused.message);
    assert!(call(&root, VERSION, Action::List { removed: false }).is_ok());
    // A drain closes admission; the unfinished operation still pins the
    // manager until it settles.
    super::super::drain(&root, &manager_id).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    assert!(!server.is_finished());
    let pending = lock(&engine.store)
        .unwrap()
        .state
        .operations
        .values()
        .find(|operation| !operation.phase.terminal())
        .map(|operation| (operation.id.clone(), operation.generation_id.clone()))
        .unwrap();
    engine.work(&pending.0, &pending.1, false).unwrap();
    server.join().unwrap().unwrap();
    assert!(!root.join("manager.sock").exists());
}

#[test]
fn an_admitted_registration_completes_after_its_client_disconnects() {
    let temp = temp();
    let root = temp.path().join("profile");
    let checkout = temp.path().join("checkout");
    fs::create_dir(&checkout).unwrap();
    let (lease, identity, engine) = manager(&root);
    let owner = Arc::clone(&engine);
    let server = std::thread::spawn(move || serve_engine(lease, identity, &owner, EMPTY_GRACE));
    ready(&root);
    let request = id().unwrap();
    let mut stream = UnixStream::connect(root.join("manager.sock")).unwrap();
    frame::write_json(
        &mut stream,
        &Request {
            protocol: VERSION,
            request_id: request.clone(),
            requires: vec![super::super::state_requirement(&root).unwrap()],
            payload: serde_json::to_value(Payload::Action(Action::Attach {
                gate: false,
                initial: None,
                name: "disconnected".into(),
                project: checkout.clone(),
                checkout,
                request_id: request.clone(),
            }))
            .unwrap(),
        },
        frame::DEFAULT_LIMIT,
    )
    .unwrap();
    // Admission is acknowledged before dispatch; losing the result after
    // that does not cancel the accepted registration.
    let ack: Reply = frame::read_json(&mut stream, frame::DEFAULT_LIMIT).unwrap();
    assert_eq!(ack.accepted, Some(true));
    drop(stream);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        // Dispatch follows the acknowledgement, so registration can lag it.
        match engine.dispatch(Action::Operation {
            operation: request.clone(),
        }) {
            Ok(value) if value["operation"]["phase"] == "succeeded" => break,
            Ok(value) => assert!(Instant::now() < deadline, "{value}"),
            Err(error) if error.code == "operation_missing" => {
                assert!(Instant::now() < deadline, "registration was never admitted");
            }
            Err(error) => panic!("{error}"),
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(engine.pins.admission().drain());
    server.join().unwrap().unwrap();
}
