//! Explicit target admission, bounded recovery and private storage refusals.

use super::*;
use crate::execution::graph::{ExecutionPhase, InstancePhase};
use crate::execution::process;
use crate::execution::routing::ports;
use crate::workspaces::manager::control;
use crate::workspaces::model::{Action, id};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

struct Fixture {
    _temp: assert_fs::TempDir,
    root: PathBuf,
    checkout: PathBuf,
    engine: Arc<Engine>,
}

#[test]
fn checked_stop_reports_a_renamed_compose_dependency() {
    let f = Fixture::new();
    let configuration = |dependency: &str| {
        serde_json::json!({"version":2,"services":{
            "worker":{"kind":"process","command":["/usr/bin/true"],"depends_on":{(dependency):"ready"}},
            (dependency):{"kind":"process","command":["/usr/bin/true"],"ready":{"exec":{"command":["/usr/bin/true"]}}}
        }})
        .to_string()
    };
    let file = f.checkout.join("hub.yml");
    fs::write(&file, configuration("db")).unwrap();
    let (execution, _) = f.failed_node();

    // Record a frozen Compose dependency without starting a Docker engine.
    fs::write(
        f.checkout.join("compose.yaml"),
        "services: {db: {image: fixture}}\n",
    )
    .unwrap();
    let service = serde_json::from_value(serde_json::json!({
        "kind":"compose","docker_context":"fixture","files":["compose.yaml"]
    }))
    .unwrap();
    {
        let mut store = lock(&f.engine.store).unwrap();
        let mut state = store.state.clone();
        let generation = state.executions.executions[&execution]
            .service_references
            .iter()
            .find(|id| state.executions.instances[*id].target == "db")
            .unwrap()
            .clone();
        let plan = Arc::make_mut(state.node_plans.get_mut(&generation).unwrap());
        let dependency = plan.services.get_mut("db").unwrap();
        dependency.compose = Some(
            crate::execution::compose::freeze(
                &dependency.command,
                &service,
                (&plan.root_id, &plan.workspace_id, &generation, "db"),
                None,
            )
            .unwrap(),
        );
        state.runs.get_mut(&generation).unwrap().plan_digest = process::digest(plan).unwrap();
        store.commit(state).unwrap();
    }

    fs::write(&file, configuration("postgres")).unwrap();
    let error = f
        .engine
        .dispatch(Action::CheckReplacement {
            execution: execution.clone(),
            environment: Some(BTreeMap::new()),
            config: None,
        })
        .unwrap_err();
    assert_eq!(error.code, "compose_selection", "{error}");
    assert_eq!(error.context["reason"], "missing_compose_target");
    assert_eq!(error.context["missing_targets"], serde_json::json!(["db"]));
    assert_eq!(error.context["next"]["tool"], "process_stop");
    assert_eq!(error.context["next"]["arguments"]["execution"], execution);
    assert!(
        error.context["next"]["arguments"]
            .get("check_replacement")
            .is_none()
    );
}

#[test]
fn reviewed_workspace_start_refuses_configuration_changed_before_admission() {
    let f = Fixture::new();
    let reviewed_startup = crate::features::configuration::load(&f.checkout, &BTreeMap::new())
        .unwrap()
        .target_fingerprint("worker")
        .unwrap();
    let pause = Arc::new(std::sync::Barrier::new(2));
    *lock(&f.engine.runtime_admission_pause).unwrap() = Some(Arc::clone(&pause));
    let request = id().unwrap();
    let action = Action::RunTargets {
        workspace: "acme".into(),
        targets: vec!["worker".into()],
        request_id: request.clone(),
        detach: true,
        show_private: false,
        environment: BTreeMap::new(),
        overrides: BTreeMap::new(),
        config: None,
        reviewed_startup: Some(reviewed_startup),
    };
    let error = std::thread::scope(|scope| {
        let admission = scope.spawn(|| f.engine.dispatch(action));
        pause.wait();
        let file = f.checkout.join("hub.yml");
        let original = fs::read_to_string(&file).unwrap();
        fs::write(file, format!("{original}\n# configuration changed\n")).unwrap();
        pause.wait();
        admission.join().unwrap().unwrap_err()
    });
    assert_eq!(error.code, "startup_configuration_changed");
    assert!(
        !lock(&f.engine.store)
            .unwrap()
            .state
            .executions
            .executions
            .contains_key(&request)
    );
}

#[test]
fn exact_ad_hoc_refuses_closed_pending_owner() {
    let f = Fixture::new();
    let workspace = f.engine.runtime_workspace("acme").unwrap();
    let request = id().unwrap();
    let (stream, client) = std::os::unix::net::UnixStream::pair().unwrap();
    lock(&f.engine.execution_owners).unwrap().insert(
        request.clone(),
        crate::workspaces::engine::ExecutionOwner {
            token: id().unwrap(),
            stream,
            process: None,
            connection: None,
            ready: false,
            handover: true,
        },
    );
    let input = crate::workspaces::model::AdHoc {
        codex_hook_review: false,
        agent_kind: None,
        secret_profile: None,
        compose: None,
        workspace: crate::workspaces::model::exact_selector(&workspace.id),
        request_id: request,
        kind: "exec".into(),
        argv: vec!["/usr/bin/true".into()],
        cwd: None,
        timeout_ms: None,
        execution: None,
        environment: BTreeMap::new(),
        terminal: None,
        config: None,
    };
    let pause = Arc::new(std::sync::Barrier::new(2));
    *lock(&f.engine.runtime_admission_pause).unwrap() = Some(Arc::clone(&pause));
    let command = std::thread::scope(|scope| {
        let admission = scope.spawn(|| f.engine.start_ad_hoc(&input));
        pause.wait();
        // Leave the owner registered, as it can be until the EOF watcher runs.
        drop(client);
        let stop = f.engine.stop_execution(&input.request_id, "interrupt");
        pause.wait();
        assert_eq!(stop.unwrap_err().code, "execution_missing");
        admission.join().unwrap()
    });
    assert_eq!(command.unwrap_err().code, "execution_owner_lost");
    let saved = storage::Store::snapshot(&f.root).unwrap();
    assert!(saved.executions.executions.is_empty() && saved.runs.is_empty());
}

#[test]
fn durable_closure_wins_over_waiting_target_and_ad_hoc_admission() {
    let f = Fixture::new();
    let workspace = f.engine.runtime_workspace("acme").unwrap();
    let pause = Arc::new(std::sync::Barrier::new(3));
    *lock(&f.engine.runtime_admission_pause).unwrap() = Some(Arc::clone(&pause));
    let input = crate::workspaces::model::AdHoc {
        codex_hook_review: false,
        agent_kind: None,
        secret_profile: None,
        compose: None,
        workspace: "acme".into(),
        request_id: id().unwrap(),
        kind: "exec".into(),
        argv: vec!["/usr/bin/true".into()],
        cwd: None,
        timeout_ms: None,
        execution: None,
        environment: BTreeMap::new(),
        terminal: None,
        config: None,
    };
    let request = id().unwrap();
    let root = id().unwrap();
    let (target, command) = std::thread::scope(|scope| {
        let target = scope.spawn(|| f.admit(&id().unwrap(), "worker"));
        let command = scope.spawn(|| f.engine.start_ad_hoc(&input));
        pause.wait();
        let mut store = lock(&f.engine.store).unwrap();
        let mut state = store.state.clone();
        state.closures.insert(
            workspace.id.clone(),
            crate::workspaces::closure::Record {
                discard_changes: false,
                id: request.clone(),
                workspace_id: workspace.id.clone(),
                manager_id: f.engine.manager_id.clone(),
                removal_request: id().unwrap(),
                root_execution: root.clone(),
                family: vec![root],
                delete_checkout: false,
                selection: None,
                confirm: None,
                allow_self_stop: false,
                phase: crate::workspaces::closure::Phase::Blocked,
                failure: Some(Error::new("recovery_required", "fixture uncertainty")),
            },
        );
        store.commit(state).unwrap();
        drop(store);
        pause.wait();
        (target.join().unwrap(), command.join().unwrap())
    });
    assert_eq!(target.unwrap_err().code, "cleanup_pending");
    assert_eq!(command.unwrap_err().code, "cleanup_pending");
    let saved = storage::Store::snapshot(&f.root).unwrap();
    assert!(saved.runs.is_empty());
    assert_eq!(
        saved.closures[&workspace.id].failure.as_ref().unwrap().code,
        "recovery_required"
    );
    assert_eq!(
        f.engine
            .cancel_closure(&request, &id().unwrap())
            .unwrap_err()
            .code,
        "stale_generation"
    );
    assert_eq!(
        f.engine
            .cancel_closure(&request, &request)
            .unwrap()
            .unwrap()["state"],
        "cancelled"
    );
    crate::workspaces::closure::admit(&lock(&f.engine.store).unwrap().state, &workspace.id)
        .unwrap();
}

#[test]
fn execution_capacity_refusals_name_every_holder_and_how_to_end_it() {
    let f = Fixture::new();
    let workspace = f.engine.runtime_workspace("acme").unwrap();
    // Admission reads the manager's in-memory book; the holders are never
    // committed, so the refusals below must leave saved state untouched.
    let before = storage::Store::snapshot(&f.root).unwrap();
    let mut store = lock(&f.engine.store).unwrap();
    let state = &mut store.state;
    // One more than the bound: the refusal lists only the first eight.
    for number in 0..=crate::execution::graph::MAX_EXECUTIONS {
        let execution = format!("{number:032x}");
        state.executions.executions.insert(
            execution.clone(),
            crate::execution::graph::Execution {
                id: execution.clone(),
                operation_id: execution,
                workspace_id: if number == 2 {
                    "missing".into()
                } else {
                    workspace.id.clone()
                },
                manager_id: f.engine.manager_id.clone(),
                request_digest: "fixture".into(),
                detached: number == 1,
                phase: ExecutionPhase::Accepted,
                roots: BTreeMap::new(),
                nodes: BTreeSet::new(),
                service_references: BTreeSet::new(),
                references_released: false,
                reason: None,
                failure: None,
                configuration_digest: None,
                command_kind: (number == 0).then(|| "shell".into()),
                timeout_ms: None,
                binding: None,
                agent_kind: None,
                finished: None,
            },
        );
    }
    let held = store.state.clone();
    drop(store);
    let command = crate::workspaces::model::AdHoc {
        codex_hook_review: false,
        agent_kind: None,
        secret_profile: None,
        compose: None,
        workspace: "acme".into(),
        request_id: id().unwrap(),
        kind: "exec".into(),
        argv: vec!["/usr/bin/true".into()],
        cwd: None,
        timeout_ms: None,
        execution: None,
        environment: BTreeMap::new(),
        terminal: None,
        config: None,
    };
    for refused in [
        f.admit(&id().unwrap(), "worker").unwrap_err(),
        f.engine.start_ad_hoc(&command).unwrap_err(),
    ] {
        assert_eq!(refused.code, "execution_capacity", "{refused:?}");
        let holders = refused.context["executions"].as_array().unwrap();
        assert_eq!(holders.len(), crate::execution::graph::MAX_EXECUTIONS);
        let shell = &holders[0];
        let id = shell["execution_id"].as_str().unwrap();
        assert_eq!(shell["workspace"], "acme");
        assert_eq!(shell["workspace_id"], json!(workspace.id));
        assert_eq!(shell["kind"], "shell");
        assert_eq!(shell["phase"], "accepted");
        assert!(
            shell["stop_command"]
                .as_str()
                .unwrap()
                .ends_with(&format!("process stop --execution {id}"))
        );
        assert!(
            shell["attach_command"]
                .as_str()
                .unwrap()
                .ends_with(&format!("agent attach {id}"))
        );
        // MCP calls resolve their own project, so the stop route names it.
        let project_root = crate::workspaces::project::root_of(&f.root)
            .to_string_lossy()
            .into_owned();
        assert_eq!(shell["stop_tool"]["tool"], "process_stop");
        assert_eq!(shell["stop_tool"]["arguments"]["execution"], id);
        assert_eq!(shell["stop_tool"]["arguments"]["project"], project_root);
        assert!(refused.message.contains(&project_root));
        assert_eq!(holders[1]["kind"], "run");
        assert_eq!(holders[1]["detached"], true);
        assert!(holders[1].get("attach_command").is_none());
        assert_eq!(holders[2]["workspace"], Value::Null);
        assert!(refused.message.contains(&format!("{id} (acme, shell)")));
        assert!(refused.message.contains("(unknown workspace, run)"));
        // Human output shows only the message, so it carries the stop command.
        assert!(refused.message.contains("process stop --execution ID"));
        assert!(refused.message.contains("process_stop"));
    }
    assert_eq!(lock(&f.engine.store).unwrap().state, held);
    assert_eq!(storage::Store::snapshot(&f.root).unwrap(), before);
}

#[test]
fn target_inputs_return_only_selected_environment_keys_and_preserve_refusals() {
    let f = Fixture::new();
    fs::write(f.checkout.join("hub.yml"), serde_json::to_vec(&serde_json::json!({
        "version":2, "inherit_env":["GLOBAL_TOKEN"], "commands":{
            "root":{"command":["true"],"inherit_env":["ROOT_TOKEN"],"depends_on":{"init":"completed"}},
            "init":{"command":["true"],"inherit_env":["INIT_TOKEN"]},
            "unused":{"command":["true"],"inherit_env":["UNUSED_TOKEN"]}
        }
    })).unwrap()).unwrap();
    let response = f
        .engine
        .target_inputs("acme", &["root".into()], None)
        .unwrap();
    assert_eq!(response.as_object().unwrap().len(), 1);
    let keys = response["keys"].as_array().unwrap();
    for key in ["PATH", "GLOBAL_TOKEN", "ROOT_TOKEN", "INIT_TOKEN"] {
        assert!(keys.iter().any(|value| value == key));
    }
    assert!(!keys.iter().any(|value| value == "UNUSED_TOKEN"));
    for roots in [
        vec![],
        vec!["missing".into()],
        vec!["root".into(), "root".into()],
    ] {
        assert_eq!(
            f.engine
                .target_inputs("acme", &roots, None)
                .unwrap_err()
                .code,
            "target_graph"
        );
    }
}

#[test]
fn the_manager_reads_the_configuration_the_client_selected() {
    let f = Fixture::new();
    let keys = |file: Option<&Path>| -> Vec<String> {
        let response = f
            .engine
            .target_inputs("acme", &["root".into()], file)
            .unwrap();
        serde_json::from_value(response["keys"].clone()).unwrap()
    };
    let recipe = |key: &str| {
        serde_json::to_vec(&serde_json::json!({
            "version":2, "commands":{"root":{"command":["true"],"inherit_env":[key]}}
        }))
        .unwrap()
    };
    // The fixture's root configuration would shadow the grouped one.
    fs::remove_file(f.checkout.join("hub.yml")).unwrap();
    fs::create_dir(f.checkout.join(".config")).unwrap();
    fs::write(f.checkout.join(".config/hub.yml"), recipe("GROUPED_TOKEN")).unwrap();
    // The grouped overlay applies; a root-level one beside no root base does not.
    fs::write(
        f.checkout.join(".config/hub.local.yml"),
        "version: 2\ninherit_env: [GROUPED_LOCAL]\n",
    )
    .unwrap();
    fs::write(
        f.checkout.join("hub.local.yml"),
        "version: 2\ninherit_env: [STRAY_LOCAL]\n",
    )
    .unwrap();
    let grouped = keys(None);
    assert!(grouped.contains(&"GROUPED_TOKEN".into()), "{grouped:?}");
    assert!(grouped.contains(&"GROUPED_LOCAL".into()), "{grouped:?}");
    assert!(!grouped.contains(&"STRAY_LOCAL".into()), "{grouped:?}");
    fs::write(f.checkout.join("hub.yml"), recipe("ROOT_TOKEN")).unwrap();
    let root = keys(None);
    assert!(root.contains(&"ROOT_TOKEN".into()) && root.contains(&"STRAY_LOCAL".into()));
    assert!(!root.contains(&"GROUPED_TOKEN".into()), "{root:?}");
    let explicit = f.checkout.join("selected.yml");
    fs::write(&explicit, recipe("SELECTED_TOKEN")).unwrap();
    assert!(keys(Some(&explicit)).contains(&"SELECTED_TOKEN".into()));
    // An invalid root file wins over a valid grouped one, and an invalid or
    // missing explicit file refuses without trying a default.
    fs::write(f.checkout.join("hub.yml"), "version: 9\n").unwrap();
    let error = f
        .engine
        .target_inputs("acme", &["root".into()], None)
        .unwrap_err();
    assert!(error.message.starts_with("hub.yml:"), "{}", error.message);
    let missing = f.checkout.join("missing.yml");
    let error = f
        .engine
        .target_inputs("acme", &["root".into()], Some(&missing))
        .unwrap_err();
    assert_eq!(error.code, "runtime_configuration");
    assert!(error.message.contains("missing.yml"), "{}", error.message);
}

#[test]
#[ignore = "bounded target-input handshake measurement; no launched targets"]
fn target_inputs_measurement() {
    let f = Fixture::new();
    let commands: BTreeMap<_, _> = (0..64).map(|n| {
        let dependencies: BTreeMap<_, _> = (0..n).map(|before| (format!("step-{before:03}"), "completed")).collect();
        (format!("step-{n:03}"), serde_json::json!({
            "command":["/usr/bin/true"], "inherit_env":[format!("TOKEN_{n:03}")], "depends_on":dependencies
        }))
    }).collect();
    fs::write(
        f.checkout.join("hub.yml"),
        serde_json::to_vec(&serde_json::json!({"version":2,"commands":commands})).unwrap(),
    )
    .unwrap();
    for sample in 0..3 {
        let started = Instant::now();
        let response = f
            .engine
            .target_inputs("acme", &["step-063".into()], None)
            .unwrap();
        let encoded = storage::encode(&response).unwrap();
        let elapsed = started.elapsed();
        assert!(
            response["keys"]
                .as_array()
                .unwrap()
                .iter()
                .any(|key| key == "TOKEN_000")
        );
        println!(
            "target-inputs sample={sample} targets=64 bytes={} total_ms={:.3}",
            encoded.len(),
            elapsed.as_secs_f64() * 1000.0
        );
    }
}

#[test]
fn interrupted_restart_settles_failed_when_cleanup_requires_recovery() {
    let f = Fixture::new();
    let (_, generation) = f.failed_node();
    let mut state = lock(&f.engine.store).unwrap().state.clone();
    let request = id().unwrap();
    let mut operation = state.operations[&generation].clone();
    operation.id.clone_from(&request);
    operation.runtime_command = Some("restart_target".into());
    operation.phase = Phase::Accepted;
    state.operations.insert(request.clone(), operation);

    let mut observed = state.runs[&generation].clone();
    observed.restart = Some(request.clone());
    observed.state = RuntimeState::RecoveryRequired;
    observed.failure = Some("process_cleanup_unverified".into());
    state.runs.insert(generation.clone(), observed.clone());
    super::restart::publish(&mut state, &observed, Some(Phase::RecoveryRequired), None);

    assert_eq!(state.operations[&request].phase, Phase::Failed);
    assert_eq!(
        state.operations[&request].detail.as_deref(),
        Some("process_cleanup_unverified")
    );
    assert!(state.runs[&generation].restart.is_none());
    assert_eq!(
        state.runs[&generation].state,
        RuntimeState::RecoveryRequired
    );
}

#[test]
fn historical_command_receipts_keep_bound_cleanup_uncertainty_until_verified_completion() {
    let f = Fixture::new();
    let (_, generation) = f.failed_node();
    let (mut command, mut operation) = {
        let store = lock(&f.engine.store).unwrap();
        (
            store.state.runs[&generation].clone(),
            store.state.operations[&generation].clone(),
        )
    };
    let command_id = id().unwrap();
    command.id.clone_from(&command_id);
    command.operation_id.clone_from(&command_id);
    command.plan_path = command
        .plan_path
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join(&command_id)
        .join("plan.json");
    command.services = BTreeMap::from([("command".into(), process::model::Observation::default())]);
    command.consumer = Some(process::model::Consumer {
        kind: "exec".into(),
        named_command: None,
        binding: Some(generation.clone()),
        terminal: None,
        timeout_ms: 1000,
    });
    command.state = RuntimeState::Running;
    command.stop_requested = false;
    operation.id.clone_from(&command_id);
    operation.generation_id.clone_from(&command_id);
    operation.runtime_id = Some(command_id.clone());
    operation.runtime_command = Some("exec".into());
    operation.phase = Phase::EffectPending;
    {
        let mut store = lock(&f.engine.store).unwrap();
        let mut state = store.state.clone();
        state.runs.insert(command_id.clone(), command.clone());
        state.operations.insert(command_id.clone(), operation);
        state
            .requests
            .insert(command_id.clone(), command_id.clone());
        store.commit(state).unwrap();
    }
    assert_eq!(f.engine.bound_commands(&generation).unwrap(), (1, false));
    f.engine.stop_bound_commands(&generation).unwrap();
    assert!(lock(&f.engine.store).unwrap().state.runs[&command_id].stop_requested);
    command.state = RuntimeState::RecoveryRequired;
    command.failure = Some("cleanup_unverified".into());
    {
        let mut store = lock(&f.engine.store).unwrap();
        let mut state = store.state.clone();
        state.runs.insert(command_id.clone(), command);
        state.operations.get_mut(&command_id).unwrap().phase = Phase::RecoveryRequired;
        store.commit(state).unwrap();
    }
    assert_eq!(f.engine.bound_commands(&generation).unwrap(), (0, true));
    f.engine
        .recover_runtime(&command_id, &command_id, false)
        .unwrap();
    assert_eq!(f.engine.bound_commands(&generation).unwrap(), (0, false));
    let state = storage::Store::snapshot(&f.root).unwrap();
    assert_eq!(state.runs[&command_id].state, RuntimeState::Stopped);
    assert_eq!(state.operations[&command_id].phase, Phase::Failed);
    f.engine
        .recover_runtime(&command_id, &command_id, false)
        .unwrap();
    assert_eq!(f.engine.bound_commands(&generation).unwrap(), (0, false));
}

#[test]
fn frozen_controls_validate_versions_ids_pagination_and_exact_generations() {
    let f = Fixture::new();
    let (execution, generation) = f.failed_node();
    let request = |action| control::Request {
        control_version: control::VERSION,
        request_id: id().unwrap(),
        action,
    };
    let mut invalid = request(control::Action::Identity);
    invalid.control_version += 1;
    assert_eq!(
        f.engine.control(&invalid).unwrap_err().code,
        "control_version"
    );
    invalid.control_version = control::VERSION;
    invalid.request_id = "invalid".into();
    assert_eq!(f.engine.control(&invalid).unwrap_err().code, "request_id");
    for limit in [0, 129] {
        assert_eq!(
            f.engine
                .control(&request(control::Action::Blockers {
                    cursor: None,
                    limit
                }))
                .unwrap_err()
                .code,
            "control_limit"
        );
    }
    assert_eq!(
        f.engine
            .control(&request(control::Action::RecoveryInspect {
                generation: Some(id().unwrap()),
                cursor: None,
                limit: 64
            }))
            .unwrap_err()
            .code,
        "runtime_missing"
    );
    let exact = f
        .engine
        .control(&request(control::Action::RecoveryInspect {
            generation: Some(generation.clone()),
            cursor: None,
            limit: 64,
        }))
        .unwrap();
    assert_eq!(exact["items"][0]["id"], generation);
    assert_eq!(exact["items"][0]["ports_released"], true);
    assert_eq!(
        f.engine.control_operation(&id().unwrap()).unwrap_err().code,
        "operation_missing"
    );
    // Retirement is the runtime's exact-incarnation control, not Hub's.
    assert_eq!(
        f.engine
            .control(&request(control::Action::RetireIfEmpty {
                manager_id: f.engine.manager_id.clone(),
            }))
            .unwrap_err()
            .code,
        "control_action"
    );
    let stop = request(control::Action::StopExecution {
        execution,
        manager_id: f.engine.manager_id.clone(),
    });
    f.engine.control(&stop).unwrap();
    let conflicting = control::Request {
        action: control::Action::RecoverGeneration {
            generation: generation.clone(),
            operation: generation,
        },
        ..stop
    };
    assert_eq!(
        f.engine.control(&conflicting).unwrap_err().code,
        "request_conflict"
    );
    let defaults: control::Request = serde_json::from_value(json!({"control_version":control::VERSION,"request_id":id().unwrap(),"action":{"command":"blockers","cursor":null}})).unwrap();
    assert_eq!(f.engine.control(&defaults).unwrap()["items"], json!([]));
}

#[test]
fn offline_controls_derive_cleanup_outcomes_without_restarting_or_repairing_state() {
    use crate::workspaces::inspection;
    let f = Fixture::new();
    let (execution, generation) = f.failed_node();
    let stop = control::Request {
        control_version: control::VERSION,
        request_id: id().unwrap(),
        action: control::Action::StopExecution {
            execution: execution.clone(),
            manager_id: f.engine.manager_id.clone(),
        },
    };
    f.engine.control(&stop).unwrap();
    let stopped = inspection::inspect(
        &f.root,
        &Action::Operation {
            operation: stop.request_id.clone(),
        },
    )
    .unwrap();
    assert_eq!(stopped["phase"], "succeeded");
    assert_eq!(stopped["live"], false);
    let saved = inspection::inspect(
        &f.root,
        &Action::Execution {
            execution: execution.clone(),
        },
    )
    .unwrap();
    assert_eq!(saved["execution"]["phase"], "failed");
    assert!(saved["execution"].get("request_digest").is_none());
    assert_eq!(
        inspection::inspect(
            &f.root,
            &Action::Execution {
                execution: id().unwrap()
            }
        )
        .unwrap_err()
        .code,
        "execution_missing"
    );
    f.retain_uncertainty(&execution, &generation);
    let pending = inspection::inspect(
        &f.root,
        &Action::Operation {
            operation: stop.request_id,
        },
    )
    .unwrap();
    assert_eq!(pending["phase"], "recovery_required");
    let recovery = inspection::inspect(&f.root, &Action::Recovery).unwrap();
    assert_eq!(recovery["runtimes"][0]["id"], generation);
    assert_eq!(
        inspection::inspect(&f.root, &Action::Ping)
            .unwrap_err()
            .code,
        "manager_unavailable"
    );
    let request = control::Request {
        control_version: control::VERSION,
        request_id: id().unwrap(),
        action: control::Action::RecoverGeneration {
            operation: generation.clone(),
            generation,
        },
    };
    f.engine.control(&request).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !lock(&f.engine.runtime_recoveries).unwrap().is_empty() {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert_eq!(
        inspection::inspect(
            &f.root,
            &Action::Operation {
                operation: request.request_id
            }
        )
        .unwrap()["phase"],
        "succeeded"
    );
}

impl Fixture {
    fn new() -> Self {
        // Keep the fixture folder short so the manager's Unix socket path
        // fits whatever TMPDIR is.
        let temp = assert_fs::TempDir::new_in("/private/tmp").expect("runtime fixture invariant");
        let root = temp.path().join("state");
        let checkout = temp.path().join("checkout");
        fs::create_dir(&checkout).expect("runtime fixture invariant");
        fs::write(
            checkout.join("hub.yml"),
            "version: 2\nservices:\n  worker:\n    kind: process\n    command: [/usr/bin/true]\n",
        )
        .expect("runtime fixture invariant");
        let engine = Arc::new(Engine::open(&root).expect("runtime fixture invariant"));
        let operation = engine
            .reserve(
                "acme".into(),
                &checkout,
                &checkout,
                &id().expect("runtime fixture invariant"),
            )
            .expect("runtime fixture invariant")
            .0;
        engine
            .work(&operation.id, &operation.generation_id, false)
            .expect("runtime fixture invariant");
        // A real file blocks generation-directory creation before a guard can launch.
        fs::write(
            root.join("workspaces")
                .join(&operation.workspace_id)
                .join("generations"),
            "preserve this foreign file",
        )
        .expect("runtime fixture invariant");
        Self {
            _temp: temp,
            root,
            checkout,
            engine,
        }
    }

    fn admit(&self, request: &str, target: &str) -> Result<Value> {
        self.admit_with(request, target, &BTreeMap::new())
    }

    fn admit_with(
        &self,
        request: &str,
        target: &str,
        overrides: &BTreeMap<String, String>,
    ) -> Result<Value> {
        self.engine.run_targets(
            "acme",
            &[target.into()],
            request,
            true,
            false,
            &BTreeMap::new(),
            overrides,
            None,
            None,
        )
    }

    fn failed_node(&self) -> (String, String) {
        let request = id().expect("runtime fixture invariant");
        let admitted = self
            .admit(&request, "worker")
            .expect("runtime fixture invariant");
        let generation = admitted["execution"]["roots"]["worker"]
            .as_str()
            .expect("runtime fixture invariant")
            .to_owned();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let store = lock(&self.engine.store).expect("runtime fixture invariant");
            let settled = store.state.executions.executions[&request].phase.terminal()
                && lock(&self.engine.execution_workers)
                    .expect("runtime fixture invariant")
                    .is_empty();
            drop(store);
            if settled {
                return (request, generation);
            }
            assert!(Instant::now() < deadline, "failed admission did not settle");
            std::thread::yield_now();
        }
    }

    fn retain_uncertainty(&self, execution: &str, generation: &str) {
        let mut store = lock(&self.engine.store).expect("runtime fixture invariant");
        let mut state = store.state.clone();
        state
            .runs
            .get_mut(generation)
            .expect("runtime fixture invariant")
            .state = RuntimeState::RecoveryRequired;
        state
            .executions
            .instances
            .get_mut(generation)
            .expect("runtime fixture invariant")
            .phase = InstancePhase::RecoveryRequired;
        let operation = state.executions.executions[execution].operation_id.clone();
        state
            .operations
            .get_mut(&operation)
            .expect("runtime fixture invariant")
            .phase = Phase::RecoveryRequired;
        state
            .executions
            .executions
            .get_mut(execution)
            .expect("runtime fixture invariant")
            .phase = ExecutionPhase::RecoveryRequired;
        store.commit(state).expect("runtime fixture invariant");
    }

    fn pending_port_claim(
        &self,
    ) -> (
        String,
        String,
        crate::workspaces::model::Registry,
        ports::Selection,
    ) {
        let (execution, generation) = self.failed_node();
        let store = lock(&self.engine.store).expect("runtime fixture invariant");
        let mut state = store.state.clone();
        let run = state
            .runs
            .get_mut(&generation)
            .expect("runtime fixture invariant");
        let recipe = crate::features::configuration::Configuration::parse(
            "version: 2\nservices:\n  worker:\n    kind: process\n    command: [/usr/bin/true]\n    ports: {PORT: {protocol: tcp}}\n",
            None,
            &BTreeMap::new(),
        )
        .expect("runtime fixture invariant")
        .recipe;
        let selection = ports::Selection::at(
            &self.root.join("test-leases"),
            &recipe,
            &store.root_id,
            &run.workspace_id,
            &generation,
            &std::collections::BTreeSet::default(),
        )
        .expect("runtime fixture invariant");
        run.state = RuntimeState::Starting;
        run.failure = None;
        run.stop_requested = false;
        run.ports = selection.leases.clone();
        run.ports_released = false;
        let plan = state
            .node_plans
            .get_mut(&generation)
            .expect("runtime fixture invariant");
        let plan = Arc::make_mut(plan);
        plan.ports = run.ports.clone();
        plan.services
            .get_mut("worker")
            .expect("runtime fixture invariant")
            .ports = vec!["PORT".into()];
        run.plan_digest = process::digest(plan).expect("runtime fixture invariant");
        let instance = state
            .executions
            .instances
            .get_mut(&generation)
            .expect("runtime fixture invariant");
        instance.phase = InstancePhase::Preparing;
        instance.failure = None;
        let saved = state
            .executions
            .executions
            .get_mut(&execution)
            .expect("runtime fixture invariant");
        saved.phase = ExecutionPhase::Waiting;
        saved.failure = None;
        saved.reason = None;
        saved.references_released = false;
        state
            .operations
            .get_mut(&saved.operation_id)
            .expect("runtime fixture invariant")
            .phase = Phase::Accepted;
        state
            .operations
            .get_mut(&generation)
            .expect("runtime fixture invariant")
            .phase = Phase::Accepted;
        (execution, generation, state, selection)
    }
}

#[test]
fn retirement_records_nothing_and_old_records_are_pruned() {
    let f = Fixture::new();
    let make_request = || control::Request {
        control_version: control::VERSION,
        request_id: id().expect("runtime fixture invariant"),
        action: control::Action::RetireIfEmpty {
            manager_id: f.engine.manager_id.clone(),
        },
    };
    // The runtime's retirement control retires a manager; Hub's own copy of
    // the action refuses without consuming retained-operation capacity.
    let admission = f.engine.pins.admission();
    let request = admission.enter(false).expect("runtime fixture invariant");
    for _ in 0..20 {
        assert_eq!(
            f.engine.control(&make_request()).unwrap_err().code,
            "control_action"
        );
    }
    // An admitted request keeps retirement busy without creating work.
    assert!(!admission.retire_if_empty());
    drop(request);
    assert!(admission.retire_if_empty());
    assert!(
        lock(&f.engine.store)
            .expect("runtime fixture invariant")
            .state
            .controls
            .is_empty()
    );
    {
        let mut store = lock(&f.engine.store).expect("runtime fixture invariant");
        let mut state = store.state.clone();
        let request = make_request();
        state.controls.insert(
            request.request_id.clone(),
            control::Record {
                request_id: request.request_id,
                manager_id: f.engine.manager_id.clone(),
                action: request.action,
                phase: Phase::Failed,
                error: None,
            },
        );
        store.commit(state).expect("runtime fixture invariant");
    }
    let root = f.root.clone();
    drop(f.engine);
    let restarted = Engine::open(&root).expect("runtime fixture invariant");
    assert!(
        lock(&restarted.store)
            .expect("runtime fixture invariant")
            .state
            .controls
            .is_empty()
    );
    assert!(
        storage::Store::snapshot(&root)
            .expect("runtime fixture invariant")
            .controls
            .is_empty()
    );
}

#[test]
fn retirement_wins_over_waiting_target_and_ad_hoc_admission() {
    for forget in [false, true] {
        let f = Fixture::new();
        let workspace = f
            .engine
            .runtime_workspace("acme")
            .expect("runtime fixture invariant");
        // A workspace ID is also legal as another workspace's name. Revalidation must
        // use the identity map even after forgetting the selected registration.
        let replacement_name = if forget {
            workspace.id.clone()
        } else {
            "acme".into()
        };
        fs::remove_file(
            f.root
                .join("workspaces")
                .join(&workspace.id)
                .join("generations"),
        )
        .expect("runtime fixture invariant");
        let pause = Arc::new(std::sync::Barrier::new(3));
        *lock(&f.engine.runtime_admission_pause).expect("runtime fixture invariant") =
            Some(Arc::clone(&pause));
        let input = crate::workspaces::model::AdHoc {
            codex_hook_review: false,
            agent_kind: None,
            secret_profile: None,
            compose: None,
            workspace: "acme".into(),
            request_id: id().expect("runtime fixture invariant"),
            kind: "exec".into(),
            argv: vec!["/usr/bin/true".into()],
            cwd: None,
            timeout_ms: None,
            execution: None,
            environment: BTreeMap::new(),
            terminal: None,
            config: None,
        };
        let (target, command, replacement) = std::thread::scope(|scope| {
            let target =
                scope.spawn(|| f.admit(&id().expect("runtime fixture invariant"), "worker"));
            let command = scope.spawn(|| f.engine.start_ad_hoc(&input));
            // Both requests selected the old registration, but neither owns
            // the admission lock. Let real retirement and name reuse win it.
            pause.wait();
            let replacement = f
                .engine
                .dispatch(Action::Remove {
                    workspace: workspace.id.clone(),
                    delete_checkout: false,
                    discard_changes: false,
                    confirm: None,
                    request_id: id().expect("runtime fixture invariant"),
                })
                .and_then(|_| {
                    if forget {
                        f.engine.forget_workspace(&workspace.id)?;
                    }
                    let operation = f
                        .engine
                        .reserve(replacement_name.clone(), &f.checkout, &f.checkout, &id()?)?
                        .0;
                    f.engine
                        .work(&operation.id, &operation.generation_id, false)?;
                    Ok(operation.workspace_id)
                });
            *lock(&f.engine.runtime_admission_pause).expect("runtime fixture invariant") = None;
            pause.wait();
            (
                target.join().expect("runtime fixture invariant"),
                command.join().expect("runtime fixture invariant"),
                replacement,
            )
        });
        let replacement = replacement.expect("runtime fixture invariant");
        assert_ne!(replacement, workspace.id);
        assert_eq!(target.unwrap_err().code, "workspace_removed");
        assert_eq!(command.unwrap_err().code, "workspace_removed");
        let saved = storage::Store::snapshot(&f.root).expect("runtime fixture invariant");
        assert!(saved.runs.is_empty());
        assert!(saved.executions.executions.is_empty());
        assert_eq!(
            f.engine
                .runtime_workspace(&replacement_name)
                .expect("runtime fixture invariant")
                .id,
            replacement
        );
    }
}

#[test]
fn port_claim_blocks_cleanup_and_cancellation_until_probes_close() {
    let f = Fixture::new();
    let (execution, generation, mut state, selection) = f.pending_port_claim();
    // An owner can disappear during admission. Even cancelled Preparing nodes
    // must not release a missing marker before the delayed claim creates it.
    state
        .executions
        .cancel(&execution, "client_disconnected")
        .expect("runtime fixture invariant");
    let leases = selection.leases.clone();
    let port = leases["PORT"].port;
    let workspace = state.runs[&generation].workspace_id.clone();
    let allocator = fs::File::open(f.root.join("test-leases/allocator.lock"))
        .expect("runtime fixture invariant");
    allocator.lock().expect("runtime fixture invariant");
    std::thread::scope(|scope| {
        let (published, publication) = std::sync::mpsc::channel();
        let engine = &f.engine;
        let execution = &execution;
        let admission = scope.spawn(move || {
            let mut store = lock(&engine.store).expect("runtime fixture invariant");
            store.commit(state).expect("runtime fixture invariant");
            published.send(()).expect("runtime fixture invariant");
            super::executions::claim_admission(store, execution, vec![selection])
        });
        publication
            .recv_timeout(Duration::from_secs(5))
            .expect("runtime fixture invariant");
        f.engine
            .start_execution_worker(&workspace)
            .expect("runtime fixture invariant");
        let (cancelled, cancellation) = std::sync::mpsc::channel();
        let cancel = scope.spawn(move || {
            let result = engine.stop_execution(execution, "test_cancel");
            cancelled.send(result).expect("runtime fixture invariant");
        });
        let blocked = matches!(
            cancellation.recv_timeout(Duration::from_millis(100)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        );
        let probe_held = std::net::TcpListener::bind(("127.0.0.1", port)).is_err();
        drop(allocator);
        admission
            .join()
            .expect("runtime fixture invariant")
            .expect("runtime fixture invariant");
        cancel.join().expect("runtime fixture invariant");
        assert!(blocked, "cancellation crossed an unfinished port claim");
        assert!(probe_held, "selection lost its bind probe before claim");
        cancellation
            .recv_timeout(Duration::from_secs(5))
            .expect("runtime fixture invariant")
            .expect("runtime fixture invariant");
    });
    f.wait_for_port_cleanup(&execution, &generation, &leases);
}

#[test]
fn failed_port_claim_is_cancelled_before_the_scheduler_can_launch() {
    let f = Fixture::new();
    let (execution, generation, state, selection) = f.pending_port_claim();
    let leases = selection.leases.clone();
    let workspace = state.runs[&generation].workspace_id.clone();
    let allocator = fs::File::open(f.root.join("test-leases/allocator.lock"))
        .expect("runtime fixture invariant");
    allocator.lock().expect("runtime fixture invariant");
    std::thread::scope(|scope| {
        let (published, publication) = std::sync::mpsc::channel();
        let engine = &f.engine;
        let execution = &execution;
        let admission = scope.spawn(move || {
            let mut store = lock(&engine.store).expect("runtime fixture invariant");
            store.commit(state).expect("runtime fixture invariant");
            published.send(()).expect("runtime fixture invariant");
            super::executions::claim_admission(store, execution, vec![selection])
        });
        publication
            .recv_timeout(Duration::from_secs(5))
            .expect("runtime fixture invariant");
        f.engine
            .start_execution_worker(&workspace)
            .expect("runtime fixture invariant");
        assert_eq!(
            admission
                .join()
                .expect("runtime fixture invariant")
                .unwrap_err()
                .code,
            "port_lease_busy"
        );
        drop(allocator);
    });
    f.wait_for_port_cleanup(&execution, &generation, &leases);
    let store = lock(&f.engine.store).expect("runtime fixture invariant");
    assert_eq!(
        store.state.executions.executions[&execution]
            .reason
            .as_deref(),
        Some("port_claim_failed")
    );
    assert!(
        store.state.runs[&generation].storage.is_none(),
        "failed claim launched a node"
    );
    assert_eq!(
        store.state.executions.executions[&execution].phase,
        ExecutionPhase::Failed
    );
    assert_eq!(
        store.state.executions.executions[&execution]
            .failure
            .as_deref(),
        Some("port_lease_busy")
    );
}

impl Fixture {
    fn wait_for_port_cleanup(
        &self,
        execution: &str,
        generation: &str,
        leases: &BTreeMap<String, process::model::PortLease>,
    ) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let store = lock(&self.engine.store).expect("runtime fixture invariant");
            let settled = store.state.executions.executions[execution]
                .phase
                .terminal()
                && lock(&self.engine.execution_workers)
                    .expect("runtime fixture invariant")
                    .is_empty();
            if settled {
                assert_eq!(store.state.runs[generation].state, RuntimeState::Stopped);
                assert!(store.state.runs[generation].ports_released);
                assert!(ports::released(leases).expect("runtime fixture invariant"));
                return;
            }
            drop(store);
            assert!(
                Instant::now() < deadline,
                "port claim cleanup did not settle"
            );
            std::thread::yield_now();
        }
    }
}

#[test]
fn stopped_nodes_do_not_authorize_removal_before_execution_release_settles() {
    let f = Fixture::new();
    let (execution, _) = f.failed_node();
    {
        let mut store = lock(&f.engine.store).expect("runtime fixture invariant");
        let mut state = store.state.clone();
        let execution = state
            .executions
            .executions
            .get_mut(&execution)
            .expect("runtime fixture invariant");
        execution.phase = ExecutionPhase::Stopping;
        execution.references_released = false;
        store.commit(state).expect("runtime fixture invariant");
    }
    for action in [
        Action::Remove {
            workspace: "acme".into(),
            delete_checkout: false,
            discard_changes: false,
            confirm: None,
            request_id: id().expect("runtime fixture invariant"),
        },
        Action::DataReset {
            workspace: "acme".into(),
            confirm: None,
            request_id: id().expect("runtime fixture invariant"),
        },
    ] {
        assert_eq!(
            f.engine.dispatch(action).unwrap_err().code,
            "runtime_active"
        );
    }
    {
        let mut store = lock(&f.engine.store).expect("runtime fixture invariant");
        let mut state = store.state.clone();
        state.executions.advance();
        assert!(state.executions.executions[&execution].references_released);
        store.commit(state).expect("runtime fixture invariant");
    }
    assert!(
        f.engine
            .dispatch(Action::DataReset {
                workspace: "acme".into(),
                confirm: None,
                request_id: id().expect("runtime fixture invariant")
            })
            .is_ok()
    );
}

#[test]
fn an_accepted_scheduler_failure_is_durable_and_requires_exact_cleanup_without_replay() {
    let f = Fixture::new();
    let (execution, generation) = f.failed_node();
    let workspace = {
        let mut store = lock(&f.engine.store).expect("runtime fixture invariant");
        let mut state = store.state.clone();
        let execution = state
            .executions
            .executions
            .get_mut(&execution)
            .expect("runtime fixture invariant");
        execution.phase = ExecutionPhase::Waiting;
        execution.failure = None;
        execution.reason = None;
        execution.references_released = false;
        state
            .operations
            .get_mut(&execution.operation_id)
            .expect("runtime fixture invariant")
            .phase = Phase::EffectPending;
        let instance = state
            .executions
            .instances
            .get_mut(&generation)
            .expect("runtime fixture invariant");
        instance.phase = InstancePhase::Preparing;
        instance.failure = None;
        let run = state
            .runs
            .get_mut(&generation)
            .expect("runtime fixture invariant");
        run.state = RuntimeState::Starting;
        run.failure = None;
        run.stop_requested = false;
        let workspace = run.workspace_id.clone();
        state
            .operations
            .get_mut(&generation)
            .expect("runtime fixture invariant")
            .phase = Phase::Accepted;
        store.commit(state).expect("runtime fixture invariant");
        workspace
    };
    let failed = f.engine.check_initial_launch(
        &workspace,
        Err(Error::new("scheduler_fixture", "injected after acceptance")),
    );
    assert_eq!(failed.unwrap_err().code, "scheduler_fixture");
    assert!(f.engine.pins.busy());
    {
        let state = storage::Store::snapshot(&f.root).expect("runtime fixture invariant");
        assert_eq!(
            state.executions.executions[&execution].phase,
            ExecutionPhase::RecoveryRequired
        );
        assert_eq!(
            state.executions.executions[&execution].reason.as_deref(),
            Some("scheduler_failed")
        );
        assert_eq!(
            state.runs[&generation].state,
            RuntimeState::RecoveryRequired
        );
        assert!(state.runs[&generation].stop_requested);
        assert!(
            state.runs[&generation]
                .services
                .values()
                .all(|service| service.guard.is_none())
        );
    }
    f.engine
        .recover_runtime(&generation, &generation, false)
        .expect("runtime fixture invariant");
    assert!(!f.engine.pins.busy());
    assert_eq!(
        f.engine
            .execution_view(&execution)
            .expect("runtime fixture invariant")["execution"]["phase"],
        "failed"
    );
}

#[test]
fn admission_requires_exact_identity_state_and_private_storage() {
    let f = Fixture::new();
    assert_eq!(f.admit("invalid", "worker").unwrap_err().code, "request_id");
    assert_eq!(
        f.admit(&id().expect("runtime fixture invariant"), "missing")
            .unwrap_err()
            .code,
        "target_graph"
    );
    assert_eq!(
        f.engine
            .runtime_logs("acme", "unknown", "stdout")
            .unwrap_err()
            .code,
        "runtime_log"
    );
    let workspace = f
        .engine
        .runtime_workspace("acme")
        .expect("runtime fixture invariant");
    let data = f.root.join("workspaces").join(&workspace.id);
    fs::rename(&data, f.root.join("saved-data")).expect("runtime fixture invariant");
    fs::create_dir(&data).expect("runtime fixture invariant");
    // A folder is its path: an empty replacement lacks the managed folders.
    assert_eq!(
        f.admit(&id().expect("runtime fixture invariant"), "worker")
            .unwrap_err()
            .code,
        "io_error"
    );
    assert!(
        lock(&f.engine.store)
            .expect("runtime fixture invariant")
            .state
            .runs
            .is_empty()
    );
    fs::remove_dir(&data).expect("runtime fixture invariant");
    fs::rename(f.root.join("saved-data"), &data).expect("runtime fixture invariant");
    {
        let mut store = lock(&f.engine.store).expect("runtime fixture invariant");
        let mut state = store.state.clone();
        state
            .workspaces
            .get_mut(&workspace.id)
            .expect("runtime fixture invariant")
            .state = RuntimeState::Preparing;
        store.commit(state).expect("runtime fixture invariant");
    }
    assert_eq!(
        f.admit(&id().expect("runtime fixture invariant"), "worker")
            .unwrap_err()
            .code,
        "workspace_unavailable"
    );
    assert_eq!(
        fs::read_to_string(data.join("generations")).expect("runtime fixture invariant"),
        "preserve this foreign file"
    );
}

#[test]
fn target_preflight_refuses_replaced_git_registration_before_any_effect() {
    let git = canonic_hub_checkout::test_support::Fixture::new();
    let engine = Arc::new(Engine::open(&git.path("state")).expect("runtime fixture invariant"));
    let destination = git.path("managed");
    let operation = engine
        .reserve_git(
            "managed".into(),
            &git.source,
            &destination,
            "managed",
            true,
            None,
            &id().expect("runtime fixture invariant"),
        )
        .expect("runtime fixture invariant")
        .0;
    engine
        .work(&operation.id, &operation.generation_id, false)
        .expect("runtime fixture invariant");
    fs::write(
        destination.join("hub.yml"),
        "version: 2\ncommands:\n  check:\n    command: [/usr/bin/touch, should-not-exist]\n",
    )
    .expect("runtime fixture invariant");
    fs::write(destination.join(".git"), "gitdir: /missing-acme-metadata\n")
        .expect("runtime fixture invariant");
    assert!(
        engine
            .target_inputs("managed", &["check".into()], None)
            .is_err()
    );
    assert!(
        engine
            .run_targets(
                "managed",
                &["check".into()],
                &id().expect("runtime fixture invariant"),
                false,
                false,
                &BTreeMap::new(),
                &BTreeMap::new(),
                None,
                None,
            )
            .is_err()
    );
    assert!(!destination.join("should-not-exist").exists());
    assert!(
        lock(&engine.store)
            .expect("runtime fixture invariant")
            .state
            .runs
            .is_empty()
    );
}

#[test]
fn stop_of_a_previous_execution_distinguishes_pending_exit_from_blocked_cleanup() {
    let f = Fixture::new();
    let (execution, generation) = f.failed_node();
    f.retain_uncertainty(&execution, &generation);
    crate::workspaces::engine::release(f.engine);
    let engine = Arc::new(Engine::open(&f.root).unwrap());
    let request = control::Request {
        control_version: control::VERSION,
        request_id: id().unwrap(),
        action: control::Action::StopExecution {
            execution: execution.clone(),
            manager_id: engine.manager_id.clone(),
        },
    };
    // Hold each observation in the registry to exercise the reply while the
    // cleanup pass has yet to publish its next observation.
    for (errors, phase) in [
        (&[][..], "stopping"),
        (&["process_cleanup_pending"][..], "stopping"),
        (
            &["process_cleanup_pending", "port_lease_mismatch"][..],
            "recovery_required",
        ),
    ] {
        lock(&engine.store)
            .unwrap()
            .update(|state| {
                let run = state.runs.get_mut(&generation).unwrap();
                run.cleanup_errors = errors.iter().map(ToString::to_string).collect();
                Ok(())
            })
            .unwrap();
        let stopped = engine.control(&request).unwrap();
        assert_eq!(stopped["execution"]["phase"], phase, "{stopped}");
        assert_eq!(
            engine.execution_view(&execution).unwrap()["execution"]["phase"],
            phase
        );
    }
}

#[test]
fn recovery_admission_is_bounded_and_current_manager_cleanup_settles_its_execution() {
    let f = Fixture::new();
    assert_eq!(
        f.engine
            .request_runtime_recovery(
                &id().expect("runtime fixture invariant"),
                &id().expect("runtime fixture invariant"),
                false
            )
            .unwrap_err()
            .code,
        "operation_missing"
    );
    let (execution, generation) = f.failed_node();
    f.retain_uncertainty(&execution, &generation);
    let blocked = f
        .engine
        .recover_execution_record(&execution, &execution)
        .unwrap_err();
    assert_eq!(blocked.code, "generations_pending");
    let steps = &blocked.context["plan"]["steps"];
    assert_eq!(steps[0]["operation"], json!(generation));
    assert_eq!(steps[0]["generation"], json!(generation));
    assert_eq!(steps[1]["depends_on"], json!([generation]));
    for pending in [
        f.engine.dispatch(Action::Recovery).unwrap(),
        crate::workspaces::inspection::inspect(&f.root, &Action::Recovery).unwrap(),
    ] {
        let steps = pending["recovery_plan"]["steps"].as_array().unwrap();
        assert!(
            steps
                .iter()
                .any(|step| step["operation"] == execution
                    && step["depends_on"] == json!([generation])),
            "{pending}"
        );
    }
    assert_eq!(
        f.engine
            .request_runtime_recovery(
                &generation,
                &id().expect("runtime fixture invariant"),
                false
            )
            .unwrap_err()
            .code,
        "stale_generation"
    );
    lock(&f.engine.runtime_recoveries)
        .expect("runtime fixture invariant")
        .extend((0..8).map(|_| {
            (
                id().unwrap(),
                CleanupAttempt::new("reconciliation", "checking_receipts").unwrap(),
            )
        }));
    assert_eq!(
        f.engine
            .request_runtime_recovery(&generation, &generation, false)
            .unwrap_err()
            .code,
        "runtime_capacity"
    );
    assert_eq!(f.engine.blockers().unwrap()["owned_work"], true);
    lock(&f.engine.runtime_recoveries)
        .expect("runtime fixture invariant")
        .clear();
    let blockers = f.engine.blockers().unwrap();
    assert_eq!(blockers["owned_work"], true);
    assert!(
        crate::workspaces::engine::busy_error(&blockers)
            .message
            .contains(&generation)
    );
    f.engine
        .recover_runtime(&generation, &generation, false)
        .expect("runtime fixture invariant");
    let store = lock(&f.engine.store).expect("runtime fixture invariant");
    assert_eq!(store.state.runs[&generation].state, RuntimeState::Stopped);
    assert_eq!(
        store.state.executions.executions[&execution].phase,
        ExecutionPhase::Failed
    );
    assert!(store.state.executions.executions[&execution].references_released);
    assert_eq!(
        fs::read_to_string(
            f.root
                .join("workspaces")
                .join(&store.state.runs[&generation].workspace_id)
                .join("generations")
        )
        .expect("runtime fixture invariant"),
        "preserve this foreign file"
    );
}

#[test]
fn admission_retry_and_exact_recovery_continue_beyond_4096_records() {
    let f = Fixture::new();
    let (execution, generation) = f.failed_node();
    f.retain_uncertainty(&execution, &generation);
    {
        let mut store = lock(&f.engine.store).expect("runtime fixture invariant");
        let mut state = store.state.clone();
        while state.operations.len() + state.controls.len() < 4095 {
            let request = id().expect("runtime fixture invariant");
            state.controls.insert(
                request.clone(),
                control::Record {
                    request_id: request,
                    manager_id: f.engine.manager_id.clone(),
                    action: control::Action::RetireIfEmpty {
                        manager_id: f.engine.manager_id.clone(),
                    },
                    phase: Phase::Failed,
                    error: Some(Error::new("manager_busy", "fixture retained refusal")),
                },
            );
        }
        store.commit(state).expect("runtime fixture invariant");
    }
    assert_eq!(
        f.admit(&execution, "worker")
            .expect("runtime fixture invariant")["execution"]["id"],
        execution
    );
    fs::write(
        f.checkout.join("hub.yml"),
        "version: 2\nservices:\n  other:\n    kind: process\n    command: [/usr/bin/true]\n",
    )
    .expect("runtime fixture invariant");
    let other = id().expect("runtime fixture invariant");
    assert_eq!(
        f.admit(&other, "other")
            .expect("admission past 4096 records")["execution"]["id"],
        other
    );
    let control = id().expect("runtime fixture invariant");
    f.engine
        .control(&control::Request {
            control_version: control::VERSION,
            request_id: control.clone(),
            action: control::Action::RecoverGeneration {
                generation: generation.clone(),
                operation: generation.clone(),
            },
        })
        .expect("runtime fixture invariant");
    let deadline = Instant::now() + Duration::from_secs(5);
    while !lock(&f.engine.runtime_recoveries)
        .expect("runtime fixture invariant")
        .is_empty()
    {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert_eq!(
        f.engine
            .control_operation(&control)
            .expect("runtime fixture invariant")["phase"],
        "succeeded"
    );
    let store = lock(&f.engine.store).expect("runtime fixture invariant");
    assert!(store.state.controls.len() + store.state.operations.len() > 4096);
}

#[test]
fn retained_compose_cleanup_revalidates_replaced_docker_and_the_recorded_engine() {
    use std::os::unix::fs::PermissionsExt;

    let f = Fixture::new();
    let (execution, generation, mut state, selection) = f.pending_port_claim();
    let leases = selection.leases.clone();
    let installation = f.checkout.parent().unwrap();
    let docker = installation.join("docker");
    let engine_id = installation.join("engine-id");
    fs::write(
        &docker,
        r#"#!/bin/sh
if [ "$1" = context ] && [ "$2" = inspect ] && [ "$3" = fixture ]; then
    printf '[{"Endpoints":{"docker":{"Host":"unix:///fixture.sock"}}}]\n'
    exit 0
fi
[ "$1" = --host ] && [ "$2" = unix:///fixture.sock ] || exit 99
shift 2
case "$1 $2" in
  'info --format')
    printf x >> "${0%/*}/engine-probes"
    /bin/cat "${0%/*}/engine-id" ;;
  'container ls'|'network ls'|'volume ls') exit 0 ;;
  *) exit 99 ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&docker, fs::Permissions::from_mode(0o700)).unwrap();
    let plan = Arc::make_mut(state.node_plans.get_mut(&generation).unwrap());
    let worker = plan.services.get_mut("worker").unwrap();
    worker.command.executable = process::plan::executable_receipt(&docker).unwrap();
    worker.command.program = Some("docker".into());
    worker
        .command
        .environment
        .insert("PATH".into(), installation.to_string_lossy().into_owned());
    worker.compose = Some(
        serde_json::from_value(json!({
            "engine":"recorded-engine", "endpoint":"unix:///fixture.sock", "context":"fixture",
            "directory":f.checkout, "project":"fixture", "owner":"fixture", "generation":generation,
            "model":{"services":{"worker":{"image":"fixture"}}}, "inputs":[], "volumes":{}
        }))
        .unwrap(),
    );
    let mut run = state.runs[&generation].clone();
    run.plan_digest =
        process::plan::digest(plan, &process::plan::project_of(&run.plan_path).unwrap()).unwrap();
    fs::remove_file(run.plan_path.parent().unwrap().parent().unwrap()).unwrap();
    f.engine.prepare_storage(&mut run, plan).unwrap();
    let failure = "original Docker verification timed out";
    let report: process::model::Report = serde_json::from_value(json!({
        "generation_id":generation, "service":"worker", "phase":"recovery_required",
        "guard":{"pid":2_147_483_647,"birth_seconds":1,"birth_micros":0},
        "members":[], "cleaned":false, "issues":[failure],
        "compose":{"engine":"recorded-engine","creation_settled":true,"sealed":false,
                   "containers":{},"networks":{},"volumes":{}}
    }))
    .unwrap();
    storage::atomic(
        &run.plan_path.parent().unwrap().join("worker/report.json"),
        &storage::encode(&report).unwrap(),
    )
    .unwrap();
    let worker = run.services.get_mut("worker").unwrap();
    worker.guard = Some(report.guard.clone());
    worker.report = Some(report);
    run.failure = Some(failure.into());
    run.cleanup_errors = vec!["compose_engine_unavailable".into()];
    state.runs.insert(generation.clone(), run);
    lock(&f.engine.store).unwrap().commit(state).unwrap();
    selection.claim().unwrap();
    f.retain_uncertainty(&execution, &generation);
    crate::workspaces::engine::release(f.engine);
    let engine = Arc::new(Engine::open(&f.root).unwrap());

    let replaced = installation.join("previous-docker");
    fs::rename(&docker, &replaced).unwrap();
    fs::copy(&replaced, &docker).unwrap();
    fs::write(&engine_id, r#"{"ID":"different-engine"}"#).unwrap();
    engine.settle_interrupted_within(Duration::from_secs(5));
    let blocked = engine.operation(&generation).unwrap();
    assert_eq!(
        blocked["generation"]["cleanup_errors"],
        json!(["compose_engine_changed"])
    );
    assert_eq!(blocked["generation"]["failure"], failure);
    assert_eq!(blocked["generation"]["ports_released"], false);
    assert_eq!(blocked["recovery_pending"], false);
    assert_eq!(blocked["cleanup_in_progress"], false);
    assert!(blocked["recovery"]["attempt"]["id"].is_string());
    assert!(blocked["next_retry_at"].is_number());
    let verification = blocked["recovery"]["targets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|target| target["status"] == "compose_cleanup_blocked")
        .unwrap();
    assert_eq!(
        verification["cleanup_error"]["code"],
        "compose_engine_changed"
    );
    assert!(verification["next_action"].is_string());

    let sequence = lock(&engine.store).unwrap().state.sequence;
    let probes = installation.join("engine-probes");
    let count = fs::metadata(&probes).unwrap().len();
    engine.settle_interrupted_within(Duration::from_secs(5));
    assert!(fs::metadata(probes).unwrap().len() > count);
    assert_eq!(lock(&engine.store).unwrap().state.sequence, sequence);
    assert_eq!(
        engine.operation(&generation).unwrap()["recovery"],
        blocked["recovery"]
    );

    fs::write(&engine_id, r#"{"ID":"recorded-engine"}"#).unwrap();
    engine.settle_interrupted_within(Duration::from_secs(5));
    let settled = engine.operation(&generation).unwrap();
    assert_eq!(settled["generation"]["state"], "stopped", "{settled}");
    assert_eq!(settled["generation"]["ports_released"], true);
    assert_eq!(settled["generation"]["failure"], failure);
    assert!(settled["next_retry_at"].is_null());
    assert!(ports::released(&leases).unwrap());
    assert_eq!(
        engine.forget_execution(&execution, None).unwrap_err().code,
        "cleanup_settled"
    );
}

/// A Docker CLI in `installation` that resolves its context while the engine
/// behind it does not answer.
fn unreachable_docker(installation: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let docker = installation.join("docker");
    fs::write(
        &docker,
        r#"#!/bin/sh
if [ "$1" = context ] && [ "$2" = inspect ] && [ "$3" = fixture ]; then
    printf '[{"Endpoints":{"docker":{"Host":"unix:///fixture.sock"}}}]\n'
    exit 0
fi
echo 'Cannot connect to the Docker daemon' >&2
exit 1
"#,
    )
    .expect("write the fixture Docker CLI");
    fs::set_permissions(&docker, fs::Permissions::from_mode(0o700))
        .expect("make the fixture Docker CLI executable");
    docker
}

#[test]
fn workspace_removal_keeps_volumes_it_cannot_observe_for_a_repeated_removal() {
    let f = Fixture::new();
    let (_, generation) = f.failed_node();
    let docker = unreachable_docker(f.checkout.parent().unwrap());
    let mut state = lock(&f.engine.store).unwrap().state.clone();
    let plan = Arc::make_mut(state.node_plans.get_mut(&generation).unwrap());
    let worker = plan.services.get_mut("worker").unwrap();
    worker.command.executable = process::plan::executable_receipt(&docker).unwrap();
    worker.command.program = Some("docker".into());
    worker.compose = Some(
        serde_json::from_value(json!({
            "engine":"recorded-engine", "endpoint":"unix:///fixture.sock", "context":"fixture",
            "directory":f.checkout, "project":"fixture", "owner":"fixture", "generation":generation,
            "model":{"services":{"worker":{"image":"fixture"}}}, "inputs":[], "volumes":{}
        }))
        .unwrap(),
    );
    let mut run = state.runs[&generation].clone();
    run.plan_digest =
        process::plan::digest(plan, &process::plan::project_of(&run.plan_path).unwrap()).unwrap();
    fs::remove_file(run.plan_path.parent().unwrap().parent().unwrap()).unwrap();
    f.engine.prepare_storage(&mut run, plan).unwrap();
    process::plan::write(&run.plan_path, plan, &run.plan_digest).unwrap();
    let report: process::model::Report = serde_json::from_value(json!({
        "generation_id":generation, "service":"worker", "phase":"cleaned",
        "guard":{"pid":2_147_483_647,"birth_seconds":1,"birth_micros":0},
        "members":[], "cleaned":true, "issues":[],
        "compose":{"engine":"recorded-engine","creation_settled":true,"sealed":true,
            "containers":{},"networks":{},"volumes":{"fixture_data":{
                "id":"fixture_data","name":"fixture_data","created":"original",
                "labels":{"com.docker.compose.project":"fixture","io.canonic.hub.owner":"fixture"}}}}
    }))
    .unwrap();
    let worker = run.services.get_mut("worker").unwrap();
    worker.guard = Some(report.guard.clone());
    worker.report = Some(report);
    state.runs.insert(generation.clone(), run);
    lock(&f.engine.store).unwrap().commit(state).unwrap();

    // A data reset deletes only volumes it observed, so it refuses.
    let reset = f.engine.dispatch(Action::DataReset {
        workspace: "acme".into(),
        confirm: None,
        request_id: id().unwrap(),
    });
    assert_eq!(reset.unwrap_err().code, "compose_engine_unavailable");
    // A removal still goes ahead and lists the volume as unobserved.
    let cleanup = |confirm: Option<&str>| {
        f.engine.dispatch(Action::Cleanup {
            workspace: "acme".into(),
            selection: crate::workspaces::model::CleanupSelection {
                data: true,
                ..Default::default()
            },
            confirm: confirm.map(str::to_owned),
            request_id: id().unwrap(),
        })
    };
    let plan = cleanup(None).unwrap();
    assert_eq!(
        plan["targets"]["volumes"],
        json!([{"name":"fixture_data","engine":"recorded-engine","state":"unobserved"}]),
        "{plan}"
    );
    let admitted = cleanup(plan["digest"].as_str()).unwrap();
    let operation = admitted["operation"]["id"].as_str().unwrap().to_owned();
    let deadline = Instant::now() + Duration::from_secs(10);
    let done = loop {
        let done = f.engine.operation(&operation).unwrap();
        if !matches!(
            done["operation"]["phase"].as_str(),
            Some("accepted" | "effect_pending")
        ) {
            break done;
        }
        assert!(Instant::now() < deadline, "removal did not settle: {done}");
        std::thread::sleep(Duration::from_millis(20));
    };
    // The registration closes; the volume is kept with Docker's own error,
    // not a missing plan after its generation's temporary folder was deleted.
    assert_eq!(done["operation"]["phase"], "succeeded", "{done}");
    assert_eq!(done["operation"]["detail"], "cleanup_partial", "{done}");
    assert_eq!(
        done["operation"]["cleanup"]["results"]["temporary"]["deleted"], 1,
        "{done}"
    );
    let failure = done["operation"]["cleanup"]["results"]["volume/fixture_data"]["failed"][0]
        .as_str()
        .unwrap();
    assert!(
        failure.starts_with("compose_engine_unavailable: "),
        "{failure}"
    );
    assert!(done["workspace"]["removal"].is_object(), "{done}");
}

#[test]
fn confirmed_forget_releases_a_blocked_execution_and_keeps_its_receipts() {
    let f = Fixture::new();
    let (execution, generation, state, selection) = f.pending_port_claim();
    let leases = selection.leases.clone();
    lock(&f.engine.store).unwrap().commit(state).unwrap();
    selection.claim().unwrap();
    f.retain_uncertainty(&execution, &generation);
    let preview = crate::workspaces::inspection::inspect(
        &f.root,
        &Action::ForgetExecution {
            execution: execution.clone(),
            confirm: None,
        },
    )
    .unwrap();
    assert_eq!(preview["leftovers"][0]["generation"], generation);
    assert_eq!(
        f.engine
            .forget_execution(&execution, Some("different"))
            .unwrap_err()
            .code,
        "review_changed"
    );
    let digest = preview["digest"].as_str().unwrap();
    lock(&f.engine.execution_node_workers)
        .unwrap()
        .insert(generation.clone());
    let blocked = f.engine.operation(&generation).unwrap();
    assert_eq!(blocked["recovery_pending"], false);
    assert_eq!(blocked["cleanup_in_progress"], true);
    assert_eq!(blocked["cleanup_worker"], "runtime_worker");
    let error = f
        .engine
        .forget_execution(&execution, Some(digest))
        .unwrap_err();
    assert_eq!(error.code, "runtime_active");
    assert_eq!(error.context["generation_id"], generation);
    assert!(error.message.contains("runtime worker"));
    lock(&f.engine.execution_node_workers)
        .unwrap()
        .remove(&generation);
    let attempt = CleanupAttempt::new("reconciliation", "checking_compose").unwrap();
    lock(&f.engine.runtime_recoveries)
        .unwrap()
        .insert(generation.clone(), attempt);
    let blocked = f.engine.operation(&generation).unwrap();
    let error = f
        .engine
        .forget_execution(&execution, Some(digest))
        .unwrap_err();
    assert_eq!(blocked["recovery_pending"], true);
    assert_eq!(blocked["cleanup_in_progress"], true);
    assert_eq!(error.code, "runtime_active");
    assert_eq!(error.context["cleanup_attempt"], blocked["cleanup_attempt"]);
    assert!(!ports::released(&leases).unwrap());
    lock(&f.engine.runtime_recoveries)
        .unwrap()
        .remove(&generation);
    assert_eq!(
        f.engine.forget_execution(&execution, Some(digest)).unwrap()["forgotten"],
        true
    );
    assert_eq!(
        f.engine.forget_execution(&execution, Some(digest)).unwrap()["forgotten"],
        true
    );
    let store = lock(&f.engine.store).unwrap();
    assert!(store.state.executions.executions[&execution].references_released);
    assert!(store.state.runs[&generation].ports_released);
    assert_eq!(store.state.runs[&generation].ports, leases);
    assert!(ports::released(&leases).unwrap());
    assert_eq!(
        store.state.operations[preview["operation_id"].as_str().unwrap()].failure_context["manual_release"]
            ["released"],
        true
    );
}

#[test]
fn confirmed_forget_finishes_when_a_port_released_by_an_earlier_attempt_is_reused() {
    let f = Fixture::new();
    let (execution, generation, state, selection) = f.pending_port_claim();
    let leases = selection.leases.clone();
    lock(&f.engine.store).unwrap().commit(state).unwrap();
    selection.claim().unwrap();
    f.retain_uncertainty(&execution, &generation);
    let preview = f.engine.forget_execution(&execution, None).unwrap();

    // A release removed the marker before the execution registry was committed.
    assert_eq!(ports::release(&leases), [] as [String; 0]);
    let port = leases["PORT"].port;
    let recipe = crate::features::configuration::Configuration::parse(
        &format!("version: 2\nservices:\n  worker:\n    command: [/usr/bin/true]\n    ports: {{PORT: {{fixed: {port}}}}}\n"),
        None,
        &BTreeMap::new(),
    )
    .unwrap()
    .recipe;
    let replacement = ports::Selection::at(
        &leases["PORT"].directory.path,
        &recipe,
        &id().unwrap(),
        &id().unwrap(),
        &id().unwrap(),
        &BTreeSet::new(),
    )
    .unwrap();
    let replacement_leases = replacement.leases.clone();
    replacement.claim().unwrap();

    let digest = preview["digest"].as_str().unwrap();
    assert_eq!(
        f.engine.forget_execution(&execution, Some(digest)).unwrap()["forgotten"],
        true
    );
    let store = lock(&f.engine.store).unwrap();
    assert!(store.state.executions.executions[&execution].references_released);
    assert!(store.state.runs[&generation].ports_released);
    assert!(!ports::released(&replacement_leases).unwrap());
}

#[test]
fn corrupt_frozen_plan_recovery_retains_its_primary_failure_and_reports_cleanup_errors() {
    let f = Fixture::new();
    let (execution, generation) = f.failed_node();
    f.retain_uncertainty(&execution, &generation);
    let (mut run, plan) = {
        let store = lock(&f.engine.store).expect("runtime fixture invariant");
        (
            store.state.runs[&generation].clone(),
            store.state.node_plans[&generation].clone(),
        )
    };
    fs::remove_file(
        run.plan_path
            .parent()
            .expect("runtime fixture invariant")
            .parent()
            .expect("runtime fixture invariant"),
    )
    .expect("runtime fixture invariant");
    f.engine
        .prepare_storage(&mut run, &plan)
        .expect("runtime fixture invariant");
    f.engine
        .publish_run(&run, None, None)
        .expect("runtime fixture invariant");
    let failure = run.failure.clone();
    fs::write(&run.plan_path, "invalid plan").expect("runtime fixture invariant");
    f.engine
        .request_runtime_recovery(&generation, &generation, false)
        .expect("runtime fixture invariant");
    let deadline = Instant::now() + Duration::from_secs(5);
    while !lock(&f.engine.runtime_recoveries)
        .expect("runtime fixture invariant")
        .is_empty()
    {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    let store = lock(&f.engine.store).expect("runtime fixture invariant");
    let run = &store.state.runs[&generation];
    assert_eq!(run.failure, failure);
    assert_eq!(run.state, RuntimeState::RecoveryRequired);
    assert_ne!(run.cleanup_errors, Vec::<String>::new());
}

#[cfg(target_os = "macos")]
#[test]
fn interrupted_preparation_retires_the_link_only_after_owned_settlement() {
    let f = Fixture::new();
    let (execution, generation) = f.failed_node();
    f.retain_uncertainty(&execution, &generation);
    let (mut run, plan) = {
        let store = lock(&f.engine.store).unwrap();
        (
            store.state.runs[&generation].clone(),
            store.state.node_plans[&generation].clone(),
        )
    };
    fs::remove_file(run.plan_path.parent().unwrap().parent().unwrap()).unwrap();
    f.engine.prepare_storage(&mut run, &plan).unwrap();
    let directory = run.plan_path.parent().unwrap();
    let alias = process::temporary::path(directory);
    assert_eq!(
        fs::read_link(&alias).unwrap(),
        process::temporary::storage(directory)
    );

    // Storage and guard receipts were never committed, and a different manager
    // owns the record. Refusing the old owner's observation leaves the link alone.
    lock(&f.engine.store)
        .unwrap()
        .update(|state| {
            let saved = state.runs.get_mut(&generation).unwrap();
            assert!(saved.storage.is_none());
            assert!(
                saved
                    .services
                    .values()
                    .all(|service| service.guard.is_none())
            );
            saved.manager_id = id()?;
            Ok(())
        })
        .unwrap();
    run.state = RuntimeState::Stopped;
    assert_eq!(
        f.engine
            .publish_run(&run, Some(Phase::Succeeded), None)
            .unwrap_err()
            .code,
        "stale_generation"
    );
    assert!(fs::symlink_metadata(&alias).unwrap().is_symlink());

    f.engine
        .recover_runtime(&generation, &generation, false)
        .unwrap();
    assert_eq!(
        lock(&f.engine.store).unwrap().state.runs[&generation].state,
        RuntimeState::Stopped
    );
    assert!(!alias.parent().unwrap().exists());
}

#[test]
fn run_overrides_reach_the_frozen_plan_and_the_retry_identity() {
    let f = Fixture::new();
    let request = id().expect("runtime fixture invariant");
    let overrides = BTreeMap::from([("NODE_ENV".to_owned(), "test".to_owned())]);
    let admitted = f
        .admit_with(&request, "worker", &overrides)
        .expect("runtime fixture invariant");
    let generation = admitted["execution"]["roots"]["worker"]
        .as_str()
        .expect("runtime fixture invariant")
        .to_owned();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !lock(&f.engine.store)
        .expect("runtime fixture invariant")
        .state
        .executions
        .executions[&request]
        .phase
        .terminal()
        || !lock(&f.engine.execution_workers)
            .expect("runtime fixture invariant")
            .is_empty()
    {
        assert!(Instant::now() < deadline, "admission did not settle");
        std::thread::yield_now();
    }
    let environment = lock(&f.engine.store)
        .expect("runtime fixture invariant")
        .state
        .node_plans[&generation]
        .services["worker"]
        .command
        .environment
        .clone();
    assert_eq!(environment["NODE_ENV"], "test");
    // The same overrides retry the execution; changed or missing ones refuse.
    assert_eq!(
        f.admit_with(&request, "worker", &overrides)
            .expect("runtime fixture invariant")["execution"]["id"],
        request
    );
    let changed = BTreeMap::from([("NODE_ENV".to_owned(), "production".to_owned())]);
    for different in [&changed, &BTreeMap::new()] {
        assert_eq!(
            f.admit_with(&request, "worker", different)
                .unwrap_err()
                .code,
            "request_conflict"
        );
    }
    assert_eq!(
        crate::workspaces::run_overrides(&["NODE_ENV".into()])
            .unwrap_err()
            .code,
        "invocation"
    );
    assert_eq!(
        crate::workspaces::run_overrides(&["A=1".into(), "A=2".into()])
            .unwrap_err()
            .code,
        "invocation"
    );
}

#[test]
fn a_service_that_stops_during_planning_is_replaced_by_a_new_generation() {
    let f = Fixture::new();
    let (_, ended) = f.failed_node();
    let stopped = {
        let mut store = lock(&f.engine.store).unwrap();
        let stopped = store.state.clone();
        let mut stopping = stopped.clone();
        stopping.executions.instances.get_mut(&ended).unwrap().phase = InstancePhase::Stopping;
        store.commit(stopping).unwrap();
        stopped.executions.instances[&ended].clone()
    };
    let pause = Arc::new(std::sync::Barrier::new(2));
    *lock(&f.engine.runtime_commit_pause).unwrap() = Some(Arc::clone(&pause));
    let request = id().unwrap();
    let admitted = std::thread::scope(|scope| {
        let admission = scope.spawn(|| f.admit(&request, "worker"));
        pause.wait();
        let settled = {
            let mut store = lock(&f.engine.store).unwrap();
            let mut state = store.state.clone();
            state.executions.instances.insert(ended.clone(), stopped);
            store.commit(state)
        };
        pause.wait();
        settled.unwrap();
        admission.join().unwrap().unwrap()
    });
    assert_eq!(admitted["execution"]["id"], request);
    assert_ne!(admitted["execution"]["roots"]["worker"], ended);
}
