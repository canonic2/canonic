//! Scheduler passes over registries with and without retained finished commands.

use super::*;
use crate::execution::graph::CommandAdmission;
use crate::workspaces::model::{Operation, Records, Registry};
use std::collections::BTreeMap;

const WORKSPACE: &str = "workspace";

fn operation(id: &str, phase: Phase) -> Operation {
    Operation {
        id: id.into(),
        workspace_id: WORKSPACE.into(),
        generation_id: id.into(),
        manager_id: "manager".into(),
        arguments: None,
        phase,
        cancellation_requested: false,
        detail: None,
        message: None,
        failure_context: BTreeMap::new(),
        checkout_hooks: None,
        checkout_agent_setup: None,
        runtime_id: None,
        runtime_command: Some("exec".into()),
        root_workspace: None,
        cleanup: None,
    }
}

/// Adds one command execution with its instance in the given phases.
fn command(state: &mut Registry, id: &str, instance: InstancePhase, operation_phase: Phase) {
    let generation = format!("{id}-node");
    let book = state
        .executions
        .admit_command(&CommandAdmission {
            id,
            operation_id: &format!("{id}-operation"),
            workspace: WORKSPACE,
            manager: "manager",
            request_digest: "digest",
            generation: &generation,
            kind: "exec",
            timeout_ms: 1000,
            binding: None,
        })
        .expect("command admission");
    state.executions = book;
    let saved = state
        .executions
        .instances
        .get_mut(&generation)
        .expect("admitted instance");
    saved.phase = instance;
    if instance == InstancePhase::Stopped {
        saved.exit_code = Some(0);
    }
    state.operations.insert(
        format!("{id}-operation"),
        operation(&format!("{id}-operation"), operation_phase),
    );
}

/// A running command beside `finished` retained, settled commands.
fn registry(finished: u64) -> Registry {
    let mut state = Registry::default();
    for n in 0..finished {
        let id = format!("finished-{n}");
        command(&mut state, &id, InstancePhase::Stopped, Phase::Succeeded);
        let execution = state
            .executions
            .executions
            .get_mut(&id)
            .expect("finished execution");
        execution.phase = ExecutionPhase::Succeeded;
        execution.references_released = true;
        execution.reason = Some("completed".into());
        execution.finished = Some(n + 1);
    }
    command(
        &mut state,
        "live",
        InstancePhase::Running,
        Phase::EffectPending,
    );
    state.sequence = finished + 1;
    state
}

/// Adds `count` settled command generations spread across 1,000 other
/// workspaces, each admitted into its own book so the fixture stays linear.
fn retain(state: &mut Registry, count: u64) {
    for n in 0..count {
        let id = format!("retained-{n}");
        let generation = format!("{id}-node");
        let operation_id = format!("{id}-operation");
        let workspace = format!("retained-workspace-{}", n % 1000);
        let mut book = Book::default()
            .admit_command(&CommandAdmission {
                id: &id,
                operation_id: &operation_id,
                workspace: &workspace,
                manager: "manager",
                request_digest: "digest",
                generation: &generation,
                kind: "exec",
                timeout_ms: 1000,
                binding: None,
            })
            .expect("command admission");
        let execution = book.executions.get_mut(&id).expect("execution");
        execution.phase = ExecutionPhase::Succeeded;
        execution.references_released = true;
        execution.reason = Some("completed".into());
        execution.finished = Some(n + 1);
        let instance = book.instances.get_mut(&generation).expect("instance");
        instance.phase = InstancePhase::Stopped;
        instance.exit_code = Some(0);
        state.executions.executions.extend(book.executions);
        state.executions.instances.extend(book.instances);
        let mut operation = operation(&operation_id, Phase::Succeeded);
        operation.workspace_id = workspace;
        state.operations.insert(operation_id, operation);
    }
}

#[test]
fn commit_and_pass_reads_follow_live_work_not_retained_generations() {
    let mut observed = Vec::new();
    for retained in [0, 10_000] {
        let mut state = registry(0);
        retain(&mut state, retained);
        let scanned = crate::workspaces::model::scanned();
        // Capacity counts retained outcomes by size, which needs no scan.
        retention::full(&state, 1);
        let checks = (
            state.reserved_controls(),
            crate::workspaces::storage::promised_outcomes(&state),
            crate::workspaces::storage::owns_work(
                &state,
                "manager",
                crate::workspaces::storage::OwnerMode::Manager,
            ),
        );
        let mut live = LiveIndex::new();
        live.refresh(&state, WORKSPACE);
        let pass = schedule(&state, &live, WORKSPACE).expect("pass");
        let examined = pass.book.executions.len() + pass.book.instances.len();
        commit(&mut state, pass);
        super::super::settle_recovered_executions(&mut state, "manager");
        let root = tempfile::tempdir().expect("state folder");
        let retired = retention::retire(&mut state, root.path(), WORKSPACE);
        // A pass scans its working book, which holds only the live closure.
        let scanned = crate::workspaces::model::scanned() - scanned;
        observed.push((
            scanned,
            checks,
            live.executions,
            live.instances,
            examined,
            retired.len(),
        ));
    }
    assert_eq!(
        observed[0], observed[1],
        "records scanned and results are the same beside retained history"
    );
    assert_eq!(observed[0].1, (2, 1, true));
}

/// Resident memory of this process, in KiB.
fn resident_kib() -> u64 {
    let output = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()
        .expect("ps");
    String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse()
        .expect("resident size")
}

#[test]
#[ignore = "memory and copy measurement at the design scale; prints its results"]
fn design_scale_memory_and_version_cost() {
    const RETAINED: u64 = 100_000;
    let mut state = registry(0);
    retain(&mut state, RETAINED);
    // The same records twice, from maps already built: first as plain maps
    // of fresh copies, then as indexed families of fresh copies, so each
    // growth is that structure alone.
    let source = (
        state.executions.executions.clone().into_map(),
        state.executions.instances.clone().into_map(),
        state.operations.clone().into_map(),
    );
    let baseline = resident_kib();
    let plain = source.clone();
    let after_plain = resident_kib();
    let indexed: (Records<_>, Records<_>, Records<_>) = (
        source.0.clone().into(),
        source.1.clone().into(),
        source.2.clone().into(),
    );
    let after_indexed = resident_kib();
    let started = std::time::Instant::now();
    let versions: Vec<Registry> = (0..1000).map(|_| state.clone()).collect();
    let copy = started.elapsed() / 1000;
    let started = std::time::Instant::now();
    for n in 0..1000 {
        let version = state.clone();
        state
            .executions
            .executions
            .get_mut(&format!("retained-{n}"))
            .expect("retained")
            .reason = Some("edited".into());
        drop(version);
    }
    let edit = started.elapsed() / 1000;
    eprintln!(
        "{RETAINED} retained generations ({} records): plain maps {} KiB, indexed families \
         {} KiB, version copy {copy:?}, edit beside a published version {edit:?}",
        source.0.len() + source.1.len() + source.2.len(),
        after_plain - baseline,
        after_indexed - after_plain,
    );
    drop((versions, plain, indexed, source));
}

/// Applies a pass the way the scheduler commits it.
fn commit(state: &mut Registry, mut pass: Pass) {
    pass.apply(state);
    state.sequence += 1;
}

#[test]
fn recovery_required_commands_do_not_force_a_finishing_commit() {
    let mut state = registry(0);
    state.executions.executions.get_mut("live").unwrap().phase = ExecutionPhase::RecoveryRequired;
    state
        .executions
        .instances
        .get_mut("live-node")
        .unwrap()
        .phase = InstancePhase::RecoveryRequired;
    state.operations.get_mut("live-operation").unwrap().phase = Phase::RecoveryRequired;
    let mut live = LiveIndex::new();
    live.refresh(&state, WORKSPACE);
    let pass = schedule(&state, &live, WORKSPACE).unwrap();
    assert!(!pass.stamp);
    assert!(!pass.changed(&state));
}

#[test]
fn legacy_finished_commands_are_not_live() {
    let mut state = registry(retention::KEPT as u64 + 1);
    state
        .executions
        .executions
        .for_each_mut(|execution| execution.finished = None);
    let mut live = LiveIndex::new();
    live.refresh(&state, WORKSPACE);
    assert_eq!(live.executions, ["live"]);
}

#[test]
fn an_unchanged_pass_neither_changes_records_nor_grows_with_finished_history() {
    let mut examined = Vec::new();
    for finished in [0, 30] {
        let mut state = registry(finished);
        let mut live = LiveIndex::new();
        assert!(live.refresh(&state, WORKSPACE));
        // The first pass moves the admitted execution to running.
        let pass = schedule(&state, &live, WORKSPACE).expect("first pass");
        assert!(pass.changed(&state));
        commit(&mut state, pass);
        assert!(
            live.refresh(&state, WORKSPACE),
            "a commit rebuilds the index once"
        );
        for _ in 0..3 {
            assert!(
                !live.refresh(&state, WORKSPACE),
                "an unchanged registry is not rescanned"
            );
            let pass = schedule(&state, &live, WORKSPACE).expect("steady pass");
            assert!(!pass.changed(&state), "nothing to clone or commit");
            assert!(pass.active);
            assert!(!retires(&live, false, &pass));
            examined.push(pass.book.executions.len() + pass.book.instances.len());
        }
        assert_eq!(live.rebuilds, 2);
        assert_eq!(live.executions, ["live"]);
        assert_eq!(live.instances, ["live-node"]);
    }
    assert!(
        examined.windows(2).all(|pair| pair[0] == pair[1]),
        "work per pass is the live closure: {examined:?}"
    );
    assert_eq!(examined[0], 2);
}

#[test]
fn a_finished_command_settles_identically_beside_retained_history() {
    let mut outcomes = Vec::new();
    for finished in [0, 30] {
        let mut state = registry(finished);
        let mut live = LiveIndex::new();
        live.refresh(&state, WORKSPACE);
        let pass = schedule(&state, &live, WORKSPACE).expect("first pass");
        commit(&mut state, pass);
        state
            .executions
            .instances
            .get_mut("live-node")
            .expect("live instance")
            .phase = InstancePhase::Stopped;
        state
            .executions
            .instances
            .get_mut("live-node")
            .expect("live instance")
            .exit_code = Some(0);
        state.sequence += 1;
        live.refresh(&state, WORKSPACE);
        let pass = schedule(&state, &live, WORKSPACE).expect("finishing pass");
        assert!(pass.changed(&state));
        assert!(pass.stamp, "the finishing commit records retention order");
        assert!(!pass.active);
        commit(&mut state, pass);
        let execution = &state.executions.executions["live"];
        assert_eq!(execution.phase, ExecutionPhase::Succeeded);
        assert!(execution.references_released);
        assert_eq!(state.operations["live-operation"].phase, Phase::Succeeded);
        outcomes.push((
            execution.clone(),
            state.operations["live-operation"].clone(),
        ));
        // Once settled and stamped, the execution leaves the index.
        state
            .executions
            .executions
            .get_mut("live")
            .expect("live execution")
            .finished = Some(state.sequence);
        state.sequence += 1;
        live.refresh(&state, WORKSPACE);
        assert_eq!(live.executions, Vec::<String>::new());
        assert_eq!(live.instances, Vec::<String>::new());
        assert_eq!(live.retire, finished > retention::KEPT as u64);
    }
    assert_eq!(outcomes[0], outcomes[1]);
}

#[test]
fn cancellation_reaches_live_executions_and_unsettled_workspace_stops() {
    let mut state = registry(30);
    state
        .operations
        .get_mut("live-operation")
        .expect("live operation")
        .cancellation_requested = true;
    state
        .stop_sets
        .insert("stop".into(), vec!["live".into(), "finished-0".into()]);
    state
        .operations
        .insert("stop".into(), operation("stop", Phase::EffectPending));
    let mut live = LiveIndex::new();
    live.refresh(&state, WORKSPACE);
    assert_eq!(live.stops, ["stop"]);
    let pass = schedule(&state, &live, WORKSPACE).expect("cancelling pass");
    assert_eq!(pass.book.executions["live"].phase, ExecutionPhase::Stopping);
    assert_eq!(
        pass.book.executions["live"].reason.as_deref(),
        Some("interrupt")
    );
    assert_eq!(
        pass.book.instances["live-node"].phase,
        InstancePhase::Stopping
    );
    assert_eq!(
        pass.stops,
        ["live-node"],
        "the command's run is asked to stop"
    );
    assert_eq!(pass.withdrawn, ["live-node"]);
    assert!(pass.changed(&state));
    assert!(
        pass.operations.iter().all(|(id, _, _)| id != "stop"),
        "the stop waits for its live execution"
    );
}

#[test]
fn workspace_stops_wait_for_pending_work_and_report_blocked_cleanup() {
    const STOP: &str = "stop";
    let mut state = registry(1);
    state
        .stop_sets
        .insert(STOP.into(), vec!["live".into(), "finished-0".into()]);
    state
        .operations
        .insert(STOP.into(), operation(STOP, Phase::EffectPending));

    for (live, other, expected, detail) in [
        (
            ExecutionPhase::Running,
            ExecutionPhase::Succeeded,
            Phase::EffectPending,
            None,
        ),
        (
            ExecutionPhase::Running,
            ExecutionPhase::RecoveryRequired,
            Phase::RecoveryRequired,
            Some("execution_cleanup_unverified"),
        ),
        (
            ExecutionPhase::Cancelled,
            ExecutionPhase::Failed,
            Phase::Succeeded,
            None,
        ),
    ] {
        let mut observed = state.executions.clone();
        observed.executions.get_mut("live").unwrap().phase = live;
        observed.executions.get_mut("finished-0").unwrap().phase = other;
        let mut edits = Vec::new();
        stop_operation_edits(&state, &observed, &[STOP.into()], &mut edits);
        if expected == Phase::EffectPending {
            assert_eq!(edits.as_slice(), &[]);
        } else {
            assert_eq!(edits, [(STOP.into(), expected, detail.map(str::to_owned))]);
        }

        let mut recovered = state.clone();
        recovered.executions = observed;
        super::super::settle_stop_operations(&mut recovered);
        assert_eq!(recovered.operations[STOP].phase, expected);
        assert_eq!(recovered.operations[STOP].detail.as_deref(), detail);
    }
}
