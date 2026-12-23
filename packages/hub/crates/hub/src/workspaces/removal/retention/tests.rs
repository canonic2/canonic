//! Retention of finished commands through the manager's admission and
//! scheduling commits, with launches blocked before any process starts.
//! Admission needs the native process runtime, so those tests run on macOS.

use crate::workspaces::{
    engine::{Engine, lock},
    model::id,
    storage,
};
use std::{collections::BTreeMap, fs};
#[cfg(target_os = "macos")]
use {
    super::KEPT,
    crate::execution::graph::{ExecutionPhase, InstancePhase},
    crate::workspaces::{
        inspection,
        model::{Action, Phase, Registry, RuntimeState},
    },
    std::{
        path::PathBuf,
        sync::Arc,
        time::{Duration, Instant},
    },
};

#[cfg(target_os = "macos")]
struct Fixture {
    _temp: assert_fs::TempDir,
    root: PathBuf,
    engine: Arc<Engine>,
    workspace: String,
}

#[cfg(target_os = "macos")]
impl Fixture {
    fn new() -> Self {
        let temp = assert_fs::TempDir::new().expect("temporary directory");
        let root = temp.path().join("state");
        let checkout = temp.path().join("checkout");
        fs::create_dir(&checkout).expect("checkout");
        fs::write(
            checkout.join("hub.yml"),
            "version: 2\nservices:\n  web:\n    kind: process\n    command: [/usr/bin/true]\ncommands:\n  check:\n    command: [/usr/bin/true]\n",
        )
        .expect("recipe");
        let engine = Arc::new(Engine::open(&root).expect("engine"));
        let operation = engine
            .reserve("acme".into(), &checkout, &checkout, &id().expect("id"))
            .expect("registration")
            .0;
        engine
            .work(&operation.id, &operation.generation_id, false)
            .expect("registration work");
        // A file where generation folders go fails each launch before a
        // process starts, so every command finishes without running.
        fs::write(
            root.join("workspaces")
                .join(&operation.workspace_id)
                .join("generations"),
            "blocks generation folders",
        )
        .expect("blocking file");
        Self {
            _temp: temp,
            root,
            engine,
            workspace: operation.workspace_id,
        }
    }

    /// Runs the `check` command in the foreground and waits until it finished.
    fn command(&self) -> String {
        self.run("check")
    }

    /// Runs `target` in the foreground and waits until its execution finished.
    fn run(&self, target: &str) -> String {
        let request = id().expect("id");
        let (owner, _peer) = std::os::unix::net::UnixStream::pair().expect("owner socket");
        lock(&self.engine.execution_owners).expect("owners").insert(
            request.clone(),
            crate::workspaces::engine::ExecutionOwner {
                token: String::new(),
                stream: owner,
                process: None,
                connection: None,
                ready: true,
                handover: true,
            },
        );
        self.engine
            .run_targets(
                "acme",
                &[target.into()],
                &request,
                false,
                false,
                &BTreeMap::new(),
                &BTreeMap::new(),
                None,
                None,
            )
            .expect("admission");
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let finished = lock(&self.engine.store)
                .expect("store")
                .state
                .executions
                .executions
                .get(&request)
                .is_none_or(|execution| execution.phase.terminal());
            if finished
                && lock(&self.engine.execution_workers)
                    .expect("workers")
                    .is_empty()
            {
                return request;
            }
            assert!(Instant::now() < deadline, "command did not finish");
            std::thread::yield_now();
        }
    }

    /// Leaves a finished command's cleanup unverified, as a lost guard would.
    fn unresolve(&self, execution: &str) {
        let mut store = lock(&self.engine.store).expect("store");
        let mut state = store.state.clone();
        let saved = state.executions.executions[execution].clone();
        let generation = saved.roots["check"].clone();
        state.runs.get_mut(&generation).expect("run").state = RuntimeState::RecoveryRequired;
        state
            .executions
            .instances
            .get_mut(&generation)
            .expect("instance")
            .phase = InstancePhase::RecoveryRequired;
        state
            .operations
            .get_mut(&saved.operation_id)
            .expect("operation")
            .phase = Phase::RecoveryRequired;
        state
            .executions
            .executions
            .get_mut(execution)
            .expect("execution")
            .phase = ExecutionPhase::RecoveryRequired;
        store.commit(state).expect("commit");
    }

    fn aged_workspace(&self, state: &mut Registry, index: usize) -> String {
        if index == 0 {
            return self.workspace.clone();
        }
        let mut workspace = state.workspaces[&self.workspace].clone();
        workspace.id = id().unwrap();
        workspace.name = format!("aged-{index}");
        workspace.data_id.clone_from(&workspace.id);
        workspace.runtime_id = None;
        let mut registration = state.operations[&workspace.operation_id].clone();
        registration.id = id().unwrap();
        registration.workspace_id.clone_from(&workspace.id);
        registration.generation_id = id().unwrap();
        registration
            .arguments
            .as_mut()
            .unwrap()
            .name
            .clone_from(&workspace.name);
        workspace.operation_id.clone_from(&registration.id);
        state
            .requests
            .insert(registration.id.clone(), registration.id.clone());
        state
            .operations
            .insert(registration.id.clone(), registration);
        let workspace_id = workspace.id.clone();
        state.workspaces.insert(workspace_id.clone(), workspace);
        workspace_id
    }

    /// Ages a real completed execution's graph across many workspaces without
    /// launching thousands of processes or writing thousands of journal entries.
    fn age(&self, source: &str, workspaces: usize, copies: usize) -> Vec<String> {
        let mut store = lock(&self.engine.store).expect("store");
        let mut state = store.state.clone();
        let template = state.executions.executions[source].clone();
        assert_eq!(template.roots.len(), 1);
        let (target, node) = template.roots.iter().next().unwrap();
        let mut ids = Vec::new();
        for workspace_index in 0..workspaces {
            let workspace_id = self.aged_workspace(&mut state, workspace_index);
            for _ in 0..copies {
                let mut execution = template.clone();
                execution.id = id().unwrap();
                execution.workspace_id.clone_from(&workspace_id);
                execution.operation_id = id().unwrap();
                execution.finished = Some(ids.len() as u64 + 1);
                let generation = id().unwrap();
                execution.roots.insert(target.clone(), generation.clone());
                execution.nodes = [generation.clone()].into();
                if execution.service_references.remove(node) {
                    execution.service_references.insert(generation.clone());
                }
                let mut instance = state.executions.instances[node].clone();
                instance.id.clone_from(&generation);
                instance.workspace_id.clone_from(&workspace_id);
                instance.creator_execution.clone_from(&execution.id);
                if instance.service_references.remove(node) {
                    instance.service_references.insert(generation.clone());
                }
                let mut run = state.runs[node].clone();
                run.id.clone_from(&generation);
                run.workspace_id.clone_from(&workspace_id);
                run.operation_id.clone_from(&generation);
                assert!(
                    run.storage.is_none(),
                    "fixture failed before preparing a folder"
                );
                let mut plan = (*state.node_plans[node]).clone();
                plan.workspace_id.clone_from(&workspace_id);
                plan.generation_id.clone_from(&generation);
                for (original, operation_id, generation_id, runtime_id) in [
                    (
                        &template.operation_id,
                        &execution.operation_id,
                        &execution.id,
                        None,
                    ),
                    (
                        &state.runs[node].operation_id,
                        &generation,
                        &generation,
                        Some(generation.clone()),
                    ),
                ] {
                    let mut operation = state.operations[original].clone();
                    operation.id.clone_from(operation_id);
                    operation.workspace_id.clone_from(&workspace_id);
                    operation.generation_id.clone_from(generation_id);
                    operation.runtime_id = runtime_id;
                    state
                        .requests
                        .insert(operation.id.clone(), operation.id.clone());
                    state.operations.insert(operation.id.clone(), operation);
                }
                state
                    .requests
                    .insert(execution.id.clone(), execution.operation_id.clone());
                state
                    .executions
                    .instances
                    .insert(generation.clone(), instance);
                state.node_plans.insert(generation.clone(), Arc::new(plan));
                state.runs.insert(generation, run);
                ids.push(execution.id.clone());
                state
                    .executions
                    .executions
                    .insert(execution.id.clone(), execution);
            }
        }
        store.commit(state).expect("aged graph validates");
        ids
    }
}

#[cfg(target_os = "macos")]
#[test]
fn admission_beyond_1024_runs_retires_only_the_selected_workspace() {
    use super::RECENT;
    let f = Fixture::new();
    let unresolved = f.command();
    let copies = 31;
    let aged = f.age(&unresolved, 33, copies);
    f.unresolve(&unresolved);
    assert_eq!(storage::Store::snapshot(&f.root).unwrap().runs.len(), 1024);
    let admitted = f.command();
    let store = lock(&f.engine.store).unwrap();
    let executions = &store.state.executions.executions;
    let (selected, unrelated) = aged.split_at(copies);
    assert!(unrelated.iter().all(|id| executions.contains_key(id)));
    assert!(
        selected
            .iter()
            .filter(|id| executions.contains_key(*id))
            .count()
            <= RECENT
    );
    assert!(store.state.executions.executions.contains_key(&unresolved));
    let retained = store.retained_state();
    // The fixture's aged commands carry later finishing stamps than the
    // admitted one, which the registry may therefore not keep among its
    // recent work; history keeps it.
    assert!(retained.executions.executions.contains_key(&admitted));
    assert!(
        aged.iter()
            .all(|id| retained.executions.executions.contains_key(id)),
        "each workspace's 31 commands are within its allowance"
    );
    assert!(retained.requests.contains_key(&aged[0]));
}

#[cfg(target_os = "macos")]
#[test]
fn a_refused_retirement_keeps_every_committed_history_bundle_and_a_later_commit_compacts() {
    let f = Fixture::new();
    let source = f.command();
    let segment = f
        .root
        .join("history")
        .join(format!("{}.jsonl", f.workspace));
    let retire = |refuse: bool| {
        let mut store = lock(&f.engine.store).unwrap();
        let root = store.root.clone();
        store.update(|state| {
            super::retire(state, &root, &f.workspace);
            if refuse {
                return Err(crate::workspaces::model::Error::new("refused", "fixture"));
            }
            Ok(())
        })
    };
    // Large settled commands, finishing after `after`, so one retirement
    // grows the segment well past what it keeps.
    let settle = |ids: &[String], after: u64| {
        let mut store = lock(&f.engine.store).unwrap();
        let mut state = store.state.clone();
        for (index, id) in ids.iter().enumerate() {
            let execution = state.executions.executions.get_mut(id).unwrap();
            execution.finished = Some(after + index as u64);
            let operation = execution.operation_id.clone();
            state.operations.get_mut(&operation).unwrap().detail = Some("x".repeat(4096));
        }
        store.commit(state).expect("aged commands validate");
    };
    let first = f.age(&source, 1, 480);
    settle(&first, 1_000);
    retire(false).expect("first retirement");
    // Newer commands, so retiring them drops the first batch's bundles.
    let second = f.age(first.last().unwrap(), 1, 480);
    settle(&second, 10_000);
    retire(true).expect_err("the change refuses");
    let size = fs::metadata(&segment).unwrap().len();
    // Reopened from disk, every bundle the committed registry names is there.
    let committed = storage::Store::snapshot(&f.root).unwrap();
    let named: Vec<&String> = committed
        .history
        .iter()
        .filter(|(_, entry)| entry.kind == crate::workspaces::model::HistoryKind::Execution)
        .map(|(id, _)| id)
        .collect();
    assert_ne!(named, [] as [&String; 0]);
    let retained =
        storage::history::with_workspace_history(&committed, &f.root, &f.workspace).unwrap();
    assert!(
        named
            .iter()
            .all(|id| retained.executions.executions.contains_key(*id)),
        "a refused retirement erased committed history"
    );
    // The segment was due: the next durable retirement rewrites it to what
    // it retains.
    retire(false).expect("retirement");
    assert!(size > 1024 * 1024, "the segment ({size} bytes) is due");
    assert!(fs::metadata(&segment).unwrap().len() < size / 4);
    let store = lock(&f.engine.store).unwrap();
    let retained = store.retained_state();
    assert!(store.state.history.iter().all(|(id, entry)| {
        entry.kind != crate::workspaces::model::HistoryKind::Execution
            || retained.executions.executions.contains_key(id)
    }));
}

#[cfg(target_os = "macos")]
#[test]
fn admission_beyond_4096_controls_leaves_unrelated_work_in_the_registry() {
    use crate::workspaces::manager::control::{Action as Control, Record};
    let f = Fixture::new();
    let source = f.command();
    let copies = super::RECENT + 1;
    let aged = f.age(&source, 2, copies);
    {
        let mut store = lock(&f.engine.store).unwrap();
        let mut state = store.state.clone();
        while state.controls.len() < 4096 {
            let request = id().unwrap();
            state.controls.insert(
                request.clone(),
                Record {
                    request_id: request,
                    manager_id: f.engine.manager_id.clone(),
                    action: Control::RetireIfEmpty {
                        manager_id: f.engine.manager_id.clone(),
                    },
                    phase: Phase::Succeeded,
                    error: None,
                },
            );
        }
        store.commit(state).expect("aged outcomes validate");
    }
    let admitted = f.command();
    let store = lock(&f.engine.store).unwrap();
    let executions = &store.state.executions.executions;
    assert!(executions.contains_key(&admitted));
    assert!(aged[copies..].iter().all(|id| executions.contains_key(id)));
    let retained = store.retained_state();
    assert!(retained.executions.executions.contains_key(&admitted));
    assert!(
        aged.iter()
            .all(|id| retained.executions.executions.contains_key(id))
    );
}

#[test]
fn retirement_deletes_only_a_generation_folder_its_receipt_names() {
    let temp = assert_fs::TempDir::new().expect("temporary directory");
    let generations = temp.path().join("generations");
    storage::directory(&generations).expect("generations");
    let workspace = id().unwrap();
    let receipt = |path: &std::path::Path, generation: &str| {
        let receipt = crate::execution::process::model::GenerationReceipt {
            root_id: id().unwrap(),
            workspace_id: workspace.clone(),
            generation_id: generation.into(),
            plan_digest: String::new(),
            root: storage::binding(temp.path()).expect("root"),
            data: storage::binding(temp.path()).expect("data"),
            directory: storage::binding(path).expect("folder"),
            services: BTreeMap::new(),
            paths: BTreeMap::new(),
        };
        storage::atomic(
            &path.join("owner.json"),
            &storage::encode(&receipt).expect("receipt"),
        )
        .expect("owner");
    };
    let retired = |generation: &str| super::Retired {
        path: generations.join(generation),
        workspace_id: workspace.clone(),
        generation_id: generation.into(),
    };
    // Hub's own folder for the retired generation.
    let owned = id().unwrap();
    storage::directory(&generations.join(&owned)).unwrap();
    receipt(&generations.join(&owned), &owned);
    // Replaced before eviction by a folder Hub did not create.
    let replaced = id().unwrap();
    storage::directory(&generations.join(&replaced)).unwrap();
    receipt(&generations.join(&replaced), &replaced);
    fs::remove_dir_all(generations.join(&replaced)).unwrap();
    storage::directory(&generations.join(&replaced)).unwrap();
    fs::write(generations.join(&replaced).join("notes.txt"), "keep").unwrap();
    // Replaced by a copy of another generation's folder.
    let copied = id().unwrap();
    storage::directory(&generations.join(&copied)).unwrap();
    receipt(&generations.join(&copied), &owned);
    // A generation that never prepared storage.
    let unprepared = id().unwrap();
    storage::directory(&generations.join(&unprepared)).unwrap();
    super::delete_folders(&[
        retired(&owned),
        retired(&replaced),
        retired(&copied),
        retired(&unprepared),
    ]);
    assert!(
        !generations.join(&owned).exists(),
        "the owned folder is deleted"
    );
    assert!(generations.join(&replaced).join("notes.txt").exists());
    assert!(generations.join(&copied).exists());
    assert!(generations.join(&unprepared).exists());
}

/// Asserts that a removed workspace's finished work is history only.
#[cfg(target_os = "macos")]
fn assert_archived(state: &Registry, workspace: &str, executions: &[&String]) {
    let live = |id: &&String| state.executions.executions.contains_key(*id);
    assert_eq!(executions.iter().filter(|id| live(id)).count(), 0);
    assert!(state.runs.values().all(|run| run.workspace_id != workspace));
    assert!(
        state
            .node_plans
            .values()
            .all(|plan| plan.workspace_id != workspace)
    );
    for execution in executions {
        assert!(state.history.contains_key(*execution), "{execution} lost");
    }
}

#[cfg(target_os = "macos")]
#[test]
fn a_removal_that_keeps_or_cannot_delete_data_archives_its_finished_work() {
    use crate::workspaces::model::CleanupSelection;
    use std::os::unix::fs::PermissionsExt;

    for deletes_data in [false, true] {
        let f = Fixture::new();
        let (service, command) = (f.run("web"), f.command());
        // A folder that refuses to lose its file leaves the deletion partial.
        let stuck = f
            .root
            .join("workspaces")
            .join(&f.workspace)
            .join("data/stuck");
        fs::create_dir_all(&stuck).unwrap();
        fs::write(stuck.join("value"), "kept").unwrap();
        let allow = |mode| fs::set_permissions(&stuck, fs::Permissions::from_mode(mode)).unwrap();
        allow(0o500);
        let cleanup = |confirm| {
            f.engine
                .dispatch(Action::Cleanup {
                    workspace: f.workspace.clone(),
                    selection: CleanupSelection {
                        data: true,
                        ..CleanupSelection::default()
                    },
                    confirm,
                    request_id: id().unwrap(),
                })
                .unwrap()
        };
        let removal = if deletes_data {
            cleanup(cleanup(None)["digest"].as_str().map(str::to_owned))
        } else {
            f.engine
                .dispatch(Action::Remove {
                    workspace: f.workspace.clone(),
                    discard_changes: false,
                    delete_checkout: false,
                    confirm: None,
                    request_id: id().unwrap(),
                })
                .unwrap()
        };
        let operation = removal["operation"]["id"].as_str().unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        // The records move in the commit after the one that settles the removal.
        while !lock(&f.engine.store)
            .unwrap()
            .state
            .executions
            .executions
            .is_empty()
        {
            assert!(
                Instant::now() < deadline,
                "finished work stayed in the registry: {}",
                f.engine.operation(operation).unwrap()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        allow(0o700);
        let done = f.engine.operation(operation).unwrap();
        assert_eq!(done["operation"]["phase"], "succeeded", "{done}");
        if deletes_data {
            assert_eq!(done["operation"]["detail"], "cleanup_partial", "{done}");
        }
        assert!(stuck.join("value").exists());
        let store = lock(&f.engine.store).unwrap();
        assert_archived(&store.state, &f.workspace, &[&service, &command]);
    }
}

#[cfg(target_os = "macos")]
#[test]
fn opening_the_manager_archives_what_an_earlier_hub_left_of_a_removed_workspace() {
    use crate::workspaces::model::{Cleanup, Tombstone};

    let f = Fixture::new();
    let (service, command) = (f.run("web"), f.command());
    f.age(&command, 1, 30);
    let (root, workspace) = (f.root.clone(), f.workspace.clone());
    {
        let mut store = lock(&f.engine.store).unwrap();
        let generation = store.state.executions.executions[&service].roots["web"].clone();
        store
            .update(|state| {
                // The command borrowed the service, which can move only after it.
                state
                    .executions
                    .executions
                    .get_mut(&command)
                    .unwrap()
                    .service_references
                    .insert(generation);
                let request = id().unwrap();
                let removed = state.workspaces[&workspace].clone();
                let mut operation = super::super::cleanup_operation(
                    state,
                    &removed,
                    &request,
                    &f.engine.manager_id,
                )?;
                operation.phase = Phase::Succeeded;
                operation.cleanup = Some(Cleanup {
                    kind: "remove".into(),
                    delete_checkout: false,
                    discard_changes: false,
                    digest: None,
                    inventory: None,
                    results: BTreeMap::new(),
                });
                state.operations.insert(request.clone(), operation);
                state.requests.insert(request.clone(), request.clone());
                let removed = state.workspaces.get_mut(&workspace).unwrap();
                removed.removal = Some(Tombstone {
                    operation_id: request,
                    removed_at: 1,
                    checkout: "retained".into(),
                });
                Ok(())
            })
            .unwrap();
    }
    let Fixture { _temp, engine, .. } = f;
    drop(Arc::into_inner(engine).expect("the only engine"));
    let journal = || fs::read(root.join("journal.jsonl")).unwrap();
    let before = journal().len();

    drop(Engine::open(&root).expect("reopen"));
    let state = storage::Store::snapshot(&root).expect("state");
    assert_archived(&state, &workspace, &[&service, &command]);
    let after = journal();
    assert!(
        after.len() * 2 < before,
        "the journal still replays the archived work: {} of {before} bytes",
        after.len()
    );
    drop(Engine::open(&root).expect("reopen again"));
    assert_eq!(journal(), after, "nothing is left to archive");
}

#[test]
fn opening_the_manager_deletes_only_owned_generation_folders_no_record_names() {
    let temp = assert_fs::TempDir::new().expect("temporary directory");
    let root = temp.path().join("state");
    let checkout = temp.path().join("checkout");
    fs::create_dir(&checkout).expect("checkout");
    let engine = Engine::open(&root).expect("engine");
    let operation = engine
        .reserve("acme".into(), &checkout, &checkout, &id().expect("id"))
        .expect("registration")
        .0;
    engine
        .work(&operation.id, &operation.generation_id, false)
        .expect("registration work");
    let root_id = lock(&engine.store).expect("store").root_id.clone();
    drop(engine);
    let data = root.join("workspaces").join(
        &storage::Store::snapshot(&root).expect("state").workspaces[&operation.workspace_id]
            .data_id,
    );
    let generations = data.join("generations");
    storage::directory(&generations).expect("generations");
    // A retired generation whose folder outlived the commit that dropped it.
    let folder = |generation: &str, workspace: &str| {
        let path = generations.join(generation);
        storage::directory(&path).expect("generation folder");
        let receipt = crate::execution::process::model::GenerationReceipt {
            root_id: root_id.clone(),
            workspace_id: workspace.into(),
            generation_id: generation.into(),
            plan_digest: String::new(),
            root: storage::binding(&root).expect("root"),
            data: storage::binding(&data).expect("data"),
            directory: storage::binding(&path).expect("folder"),
            services: BTreeMap::new(),
            paths: BTreeMap::new(),
        };
        storage::atomic(
            &path.join("owner.json"),
            &storage::encode(&receipt).expect("receipt"),
        )
        .expect("owner");
        path
    };
    let retired = folder(&id().expect("id"), &operation.workspace_id);
    let foreign = folder(&id().expect("id"), &id().expect("id"));
    let unnamed = generations.join("acme");
    storage::directory(&unnamed).expect("unrelated folder");
    drop(Engine::open(&root).expect("reopen"));
    assert!(!retired.exists(), "an unrecorded owned folder is deleted");
    assert!(foreign.exists(), "another workspace's receipt is kept");
    assert!(unnamed.exists(), "a folder that is no generation is kept");
}

#[cfg(target_os = "macos")]
#[test]
fn workspace_wide_stops_retire_operations_aliases_and_sets_but_keep_unresolved_stops() {
    let f = Fixture::new();
    let command = f.command();
    let pending = id().unwrap();
    f.engine
        .stop_workspace_executions("acme", &pending)
        .unwrap();
    f.unresolve(&command);
    {
        let mut store = lock(&f.engine.store).unwrap();
        let mut state = store.state.clone();
        state.stop_sets.get_mut(&pending).unwrap().push(command);
        state.operations.get_mut(&pending).unwrap().phase = Phase::RecoveryRequired;
        state.stop_finished.remove(&pending);
        store.commit(state).unwrap();
    }
    let mut stops = Vec::new();
    for _ in 0..KEPT + 8 {
        let request = id().unwrap();
        let result = f
            .engine
            .stop_workspace_executions("acme", &request)
            .unwrap();
        assert_eq!(result["operation"]["phase"], "succeeded", "{result}");
        stops.push(request.clone());
        let mut store = lock(&f.engine.store).unwrap();
        assert!(store.state.stop_sets.len() <= KEPT + 1);
        if stops.len() == 1 {
            let mut state = store.state.clone();
            state.stop_acknowledgements.insert(request);
            store.commit(state).unwrap();
        }
    }
    // Retained stops are in the registry or its history.
    let state = lock(&f.engine.store).unwrap().retained_state();
    assert_eq!(state.stop_sets.len(), KEPT + 1);
    assert_eq!(state.stop_finished.len(), KEPT);
    assert!(state.operations.contains_key(&pending));
    assert!(state.requests.contains_key(&pending));
    for retired in &stops[..8] {
        assert!(!state.operations.contains_key(retired));
        assert!(
            !state
                .requests
                .values()
                .any(|operation| operation == retired)
        );
        assert!(!state.stop_sets.contains_key(retired));
        assert!(!state.stop_finished.contains_key(retired));
        assert!(!state.stop_acknowledgements.contains(retired));
        assert_eq!(
            inspection::inspect(
                &f.root,
                &Action::Operation {
                    operation: retired.clone()
                }
            )
            .unwrap_err()
            .code,
            "operation_missing"
        );
    }
    for kept in &stops[8..] {
        assert!(state.operations.contains_key(kept));
    }
}

#[cfg(target_os = "macos")]
#[test]
fn terminal_commits_stamp_recovered_commands_without_a_worker() {
    let f = Fixture::new();
    let command = f.command();
    let mut final_state = lock(&f.engine.store).unwrap().state.clone();
    assert!(
        final_state.executions.executions[&command]
            .finished
            .is_some()
    );
    f.unresolve(&command);
    let mut store = lock(&f.engine.store).unwrap();
    let mut recovery = store.state.clone();
    recovery
        .executions
        .executions
        .get_mut(&command)
        .unwrap()
        .finished = None;
    store.commit(recovery).unwrap();
    final_state
        .executions
        .executions
        .get_mut(&command)
        .unwrap()
        .finished = None;
    let expected = store.state.sequence + 1;
    store.commit(final_state).unwrap();
    assert_eq!(
        store.state.executions.executions[&command].finished,
        Some(expected)
    );
    assert!(lock(&f.engine.execution_workers).unwrap().is_empty());
}

#[cfg(target_os = "macos")]
#[test]
fn legacy_commands_sort_oldest_without_being_restamped() {
    let f = Fixture::new();
    let source = f.command();
    let commands = f.age(&source, 1, KEPT);
    let mut state = lock(&f.engine.store).unwrap().state.clone();
    let legacy = &commands[0];
    state
        .executions
        .executions
        .get_mut(legacy)
        .unwrap()
        .finished = None;
    super::retire(&mut state, &f.root, &f.workspace);
    let retained = |id: &String| {
        state.executions.executions.contains_key(id) || state.history.contains_key(id)
    };
    assert!(!retained(legacy));
    assert!(retained(&source));
    for command in &commands[1..] {
        assert!(retained(command));
    }
}

#[cfg(target_os = "macos")]
#[test]
fn a_workspace_keeps_its_newest_finished_commands_and_every_unresolved_one() {
    let f = Fixture::new();
    let unresolved = f.command();
    f.unresolve(&unresolved);
    let commands: Vec<_> = (0..KEPT + 2).map(|_| f.command()).collect();
    let (retired, kept) = commands.split_at(2);

    // The committed state replays; retained commands are in the registry or
    // its history.
    storage::Store::snapshot(&f.root).expect("committed state validates");
    let state = lock(&f.engine.store).unwrap().retained_state();
    let workspace: Vec<_> = state
        .executions
        .executions
        .values()
        .filter(|execution| execution.workspace_id == f.workspace)
        .map(|execution| execution.id.clone())
        .collect();
    assert_eq!(workspace.len(), KEPT + 1);
    assert!(state.executions.executions.contains_key(&unresolved));
    for execution in kept {
        assert!(state.executions.executions.contains_key(execution));
    }
    for execution in retired {
        assert!(!state.executions.executions.contains_key(execution));
        assert!(!state.requests.contains_key(execution));
        for action in [
            Action::Operation {
                operation: execution.clone(),
            },
            Action::Execution {
                execution: execution.clone(),
            },
            Action::Read {
                workspace: f.workspace.clone(),
                operation: Some(execution.clone()),
                service: None,
                stream: "stdout".into(),
                offset: 0,
            },
        ] {
            // Each read refuses as it does for an ID that never existed.
            let error = inspection::inspect(&f.root, &action).expect_err("retired");
            assert!(
                matches!(
                    error.code.as_str(),
                    "operation_missing" | "execution_missing" | "runtime_log"
                ),
                "{error}"
            );
        }
    }
    // One registration, and per retained command an execution operation, a
    // node operation and their three request aliases.
    let retained = KEPT + 1;
    assert_eq!(state.operations.len(), 1 + 2 * retained);
    assert_eq!(state.requests.len(), 1 + 3 * retained);
    assert_eq!(state.runs.len(), retained);
    assert_eq!(state.executions.instances.len(), retained);
    assert_eq!(state.node_plans.len(), retained);
}

#[cfg(target_os = "macos")]
#[test]
fn a_workspace_keeps_its_newest_stopped_service_generations_beside_its_commands() {
    use super::KEPT_SERVICES;
    let f = Fixture::new();
    let commands: Vec<_> = (0..3).map(|_| f.command()).collect();
    let services: Vec<_> = (0..KEPT_SERVICES + 3).map(|_| f.run("web")).collect();
    // The next admission retires the oldest service executions.
    let latest = f.run("web");
    storage::Store::snapshot(&f.root).expect("committed state validates");
    let state = lock(&f.engine.store).unwrap().retained_state();
    let retained: Vec<_> = services
        .iter()
        .chain([&latest])
        .filter(|id| state.executions.executions.contains_key(*id))
        .cloned()
        .collect();
    assert!(
        retained.len() <= KEPT_SERVICES + 1,
        "{} service executions retained",
        retained.len()
    );
    assert!(retained.contains(&latest));
    assert!(
        !state.executions.executions.contains_key(&services[0]),
        "the oldest service execution is retired"
    );
    for command in &commands {
        assert!(
            state.executions.executions.contains_key(command),
            "commands keep their own allowance"
        );
    }
    // Every retained execution keeps its generations, runs and plans.
    for execution in &retained {
        for generation in &state.executions.executions[execution].nodes {
            assert!(state.runs.contains_key(generation));
            assert!(state.node_plans.contains_key(generation));
        }
    }
}

#[cfg(target_os = "macos")]
#[test]
fn archived_compose_volume_blocks_a_prefix_change_until_released() {
    use crate::execution::compose;
    use serde_json::json;

    let f = Fixture::new();
    let execution = f.run("web");
    f.age(&execution, 1, super::KEPT_SERVICES + super::RECENT);
    let mut store = lock(&f.engine.store).unwrap();
    let generation = store.state.executions.executions[&execution].roots["web"].clone();
    let volume: compose::Object = serde_json::from_value(json!({
        "id":"hub_fixture_data","name":"hub_fixture_data","created":"original",
        "labels":{"com.docker.compose.project":"hub_fixture","io.canonic.hub.owner":"fixture"}
    }))
    .unwrap();
    let mut recorded = (*store.state.node_plans[&generation]).clone();
    let checkout = recorded.checkout.path.clone();
    let compose_plan = |project: &str| {
        serde_json::from_value(json!({
            "engine":"fixture-engine","context":"fixture","endpoint":"unix:///fixture",
            "directory":checkout,"project":project,"owner":"fixture",
            "generation":generation,"model":{},"inputs":[],"volumes":{}
        }))
        .unwrap()
    };
    recorded.services.get_mut("web").unwrap().compose = Some(compose_plan("hub_fixture"));
    let mut renamed = recorded.clone();
    renamed.services.get_mut("web").unwrap().compose = Some(compose_plan("acme_fixture"));
    let digest = crate::execution::process::plan::digest(
        &recorded,
        crate::workspaces::project::root_of(&f.root),
    )
    .unwrap();
    let report: crate::execution::process::model::Report = serde_json::from_value(json!({
        "generation_id":generation,"service":"web","guard":{"pid":1,"birth_seconds":1,"birth_micros":0},
        "phase":"cleaned","application":null,"members":[],"exit_code":null,"signal":null,"healthy":false,"cleaned":true,"issues":[],
        "compose":{"engine":"fixture-engine","containers":{},"networks":{},"volumes":{(volume.id.clone()):volume}}
    })).unwrap();
    store
        .update(|state| {
            state
                .executions
                .executions
                .get_mut(&execution)
                .unwrap()
                .finished = Some(0);
            state
                .node_plans
                .insert(generation.clone(), Arc::new(recorded));
            let run = state.runs.get_mut(&generation).unwrap();
            run.plan_digest = digest;
            let observation = run.services.get_mut("web").unwrap();
            observation.guard = Some(report.guard.clone());
            observation.report = Some(report);
            Ok(super::retire(state, &f.root, &f.workspace))
        })
        .unwrap();
    assert!(!store.state.runs.contains_key(&generation));
    assert!(store.state.history.contains_key(&generation));
    let saved = storage::Store::snapshot(&f.root).unwrap();
    let archived = storage::history::generation_history(&saved, &f.root, &f.workspace).unwrap();
    assert!(archived.iter().any(|bundle| {
        bundle
            .plans
            .get(&generation)
            .is_some_and(|plan| plan.services["web"].compose.is_some())
    }));
    let runs = || archived.iter().flat_map(|bundle| bundle.runs.values());
    let workspace = &saved.workspaces[&f.workspace];
    let error =
        compose::retain_volumes(&mut renamed, runs(), &workspace.released_volumes).unwrap_err();
    assert_eq!(error.code, "compose_project_changed");
    assert_eq!(error.context["volume_names"], json!(["hub_fixture_data"]));
    assert_eq!(
        super::super::retained_volumes(runs(), workspace).unwrap()[0].0,
        generation
    );
    store
        .update(|state| {
            state
                .workspaces
                .get_mut(&f.workspace)
                .unwrap()
                .released_volumes
                .push(compose::Released {
                    engine: "fixture-engine".into(),
                    object: volume,
                });
            Ok(super::retire(state, &f.root, &f.workspace))
        })
        .unwrap();
    assert!(!store.state.history.contains_key(&generation));
}

#[cfg(target_os = "macos")]
#[test]
fn an_archived_command_keeps_its_borrowed_service_beyond_the_service_limit() {
    use super::KEPT_SERVICES;
    let f = Fixture::new();
    let service = f.run("web");
    let command = f.command();
    f.age(&service, 1, KEPT_SERVICES + super::RECENT);
    let generation = {
        let mut store = lock(&f.engine.store).unwrap();
        let generation = store.state.executions.executions[&service].roots["web"].clone();
        store
            .update(|state| {
                state
                    .executions
                    .executions
                    .get_mut(&service)
                    .unwrap()
                    .finished = Some(0);
                let command = state.executions.executions.get_mut(&command).unwrap();
                command.finished = Some(0);
                command.service_references.insert(generation.clone());
                Ok(())
            })
            .unwrap();
        for _ in 0..2 {
            store
                .update(|state| Ok(super::retire(state, &f.root, &f.workspace)))
                .unwrap();
        }
        assert!(store.state.history.contains_key(&command));
        assert!(
            store.state.history.contains_key(&service),
            "service in registry: {}, generation pinned: {}",
            store.state.executions.executions.contains_key(&service),
            super::pinned(&store.state, &generation),
        );
        generation
    };
    let view = f.engine.execution_view(&command).unwrap();
    assert!(
        view["instances"]
            .as_array()
            .unwrap()
            .iter()
            .any(|instance| { instance["id"] == generation && instance["reused"] == true }),
        "{view}"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn service_logs_select_a_unique_archived_generation_live_and_offline() {
    let f = Fixture::new();
    let service = f.run("web");
    let command = f.command();
    f.age(&command, 1, super::RECENT + 1);
    let generation = {
        let mut store = lock(&f.engine.store).unwrap();
        let generation = store.state.executions.executions[&service].roots["web"].clone();
        store
            .update(|state| {
                state
                    .executions
                    .executions
                    .get_mut(&service)
                    .unwrap()
                    .finished = Some(0);
                Ok(super::retire(state, &f.root, &f.workspace))
            })
            .unwrap();
        assert!(store.state.history.contains_key(&generation));
        assert!(!store.state.runs.contains_key(&generation));
        generation
    };
    let action = Action::Logs {
        workspace: "acme".into(),
        service: "web".into(),
        stream: "stdout".into(),
    };
    for result in [
        f.engine.dispatch(action.clone()),
        inspection::inspect(&f.root, &action),
    ] {
        let result = result.unwrap();
        assert_eq!(result["generation_id"], generation);
    }
}

#[cfg(target_os = "macos")]
#[test]
fn converting_format_16_moves_settled_history_to_segments_and_keeps_it_readable() {
    use super::RECENT;
    let f = Fixture::new();
    let source = f.command();
    let aged = f.age(&source, 1, KEPT - 1);
    let Fixture {
        _temp,
        root,
        engine,
        workspace,
    } = f;
    crate::workspaces::engine::release(engine);
    storage::Store::rewrite_as_format(&root, 16);
    assert_eq!(
        storage::Store::snapshot(&root)
            .unwrap()
            .executions
            .executions
            .len(),
        KEPT,
        "format 16 keeps settled history in the registry"
    );
    let store = storage::Store::open(&root).expect("conversion");
    assert_eq!(store.state.version, crate::workspaces::model::STATE_VERSION);
    let settled = store
        .state
        .executions
        .executions
        .values()
        .filter(|execution| execution.workspace_id == workspace)
        .count();
    assert!(
        settled <= RECENT,
        "{settled} settled executions stay in the registry"
    );
    assert!(
        root.join("history")
            .join(format!("{workspace}.jsonl"))
            .exists()
    );
    let retained = store.retained_state();
    for id in aged.iter().chain([&source]) {
        assert!(
            retained.executions.executions.contains_key(id),
            "{id} is retained"
        );
    }
    drop(store);
    // Inspection without a manager reads a moved execution from history,
    // and opening again converts nothing.
    let moved = aged
        .iter()
        .find(|id| {
            storage::Store::snapshot(&root)
                .unwrap()
                .history
                .contains_key(*id)
        })
        .expect("a moved execution");
    let shown = inspection::inspect(
        &root,
        &Action::Execution {
            execution: moved.clone(),
        },
    )
    .expect("a retained execution reads from history");
    assert_eq!(shown["execution"]["id"], serde_json::json!(moved));
    let reopened = storage::Store::open(&root).unwrap();
    assert_eq!(
        reopened.retained_state().executions.executions.len(),
        retained.executions.executions.len()
    );
}

#[cfg(target_os = "macos")]
#[test]
fn converting_format_16_preserves_service_history_and_its_logs_above_the_retention_limit() {
    use super::KEPT_SERVICES;
    let f = Fixture::new();
    let source = f.run("web");
    let aged = f.age(&source, 1, KEPT_SERVICES + 1);
    let (generation, receipt) = {
        let store = lock(&f.engine.store).unwrap();
        let generation = store.state.executions.executions[&aged[0]].roots["web"].clone();
        let data = f
            .root
            .join("workspaces")
            .join(&store.state.workspaces[&f.workspace].data_id);
        let generations = data.join("generations");
        fs::remove_file(&generations).unwrap();
        storage::directory(&generations).unwrap();
        let path = generations.join(&generation);
        storage::directory(&path).unwrap();
        let receipt = crate::execution::process::model::GenerationReceipt {
            root_id: store.root_id.clone(),
            workspace_id: f.workspace.clone(),
            generation_id: generation.clone(),
            plan_digest: String::new(),
            root: storage::binding(&f.root).unwrap(),
            data: storage::binding(&data).unwrap(),
            directory: storage::binding(&path).unwrap(),
            services: BTreeMap::new(),
            paths: BTreeMap::new(),
        };
        (generation, receipt)
    };
    let path = &receipt.directory.path;
    storage::atomic(
        &path.join("owner.json"),
        &storage::encode(&receipt).unwrap(),
    )
    .unwrap();
    storage::directory(&path.join("web")).unwrap();
    let log = path.join("web/stdout.log");
    storage::atomic(&log, b"service output\n").unwrap();

    let Fixture {
        _temp,
        root,
        engine,
        ..
    } = f;
    crate::workspaces::engine::release(engine);
    storage::Store::rewrite_as_format(&root, 16);
    let manager = Engine::open(&root).expect("convert and open manager");
    let store = lock(&manager.store).unwrap();
    assert!(store.state.history.contains_key(&generation));
    let retained = store.retained_state();
    for id in aged.iter().chain([&source]) {
        assert!(retained.executions.executions.contains_key(id), "lost {id}");
    }
    assert_eq!(storage::read(&log).unwrap(), b"service output\n");
}

#[cfg(target_os = "macos")]
#[test]
fn a_recent_stop_keeps_its_executions_until_retention_retires_them() {
    use super::RECENT;
    let f = Fixture::new();
    let captured = f.command();
    let stop = id().unwrap();
    f.engine.stop_workspace_executions("acme", &stop).unwrap();
    {
        let mut store = lock(&f.engine.store).unwrap();
        let mut state = store.state.clone();
        state
            .stop_sets
            .get_mut(&stop)
            .unwrap()
            .push(captured.clone());
        store.commit(state).unwrap();
    }
    let stop_set = |f: &Fixture| lock(&f.engine.store).unwrap().state.stop_sets[&stop].clone();
    // The captured command moves to history; the recent stop still names it.
    for _ in 0..=RECENT {
        f.command();
    }
    {
        let state = &lock(&f.engine.store).unwrap().state;
        assert!(!state.executions.executions.contains_key(&captured));
        assert!(state.history.contains_key(&captured));
    }
    assert_eq!(stop_set(&f), std::slice::from_ref(&captured));
    // Once retention retires it, no record names it.
    for _ in 0..KEPT {
        f.command();
    }
    assert!(
        !lock(&f.engine.store)
            .unwrap()
            .state
            .history
            .contains_key(&captured)
    );
    assert_eq!(stop_set(&f), [] as [String; 0]);
    storage::Store::snapshot(&f.root).expect("the committed registry validates");
}

#[cfg(target_os = "macos")]
#[test]
fn stops_and_controls_moved_to_history_keep_their_outcomes_and_retry_checks() {
    use super::RECENT;
    use crate::workspaces::manager::control::{Action as Control, Record, Request, VERSION};
    let f = Fixture::new();
    let stopped = f.command();
    let stop = id().unwrap();
    f.engine.stop_workspace_executions("acme", &stop).unwrap();
    let action = |manager: &str| Control::StopExecution {
        execution: stopped.clone(),
        manager_id: manager.into(),
    };
    let (plain, acknowledged) = (id().unwrap(), id().unwrap());
    {
        let mut store = lock(&f.engine.store).unwrap();
        let mut state = store.state.clone();
        for request in [&plain, &acknowledged] {
            state.controls.insert(
                request.clone(),
                Record {
                    request_id: request.clone(),
                    manager_id: f.engine.manager_id.clone(),
                    action: action(&f.engine.manager_id),
                    phase: Phase::Succeeded,
                    error: None,
                },
            );
        }
        // Both acknowledged stopping their caller when they were admitted.
        state.stop_acknowledgements.insert(acknowledged.clone());
        state.stop_acknowledgements.insert(stop.clone());
        store.commit(state).unwrap();
    }
    for _ in 0..=RECENT {
        f.command();
        f.engine
            .stop_workspace_executions("acme", &id().unwrap())
            .unwrap();
    }
    {
        let state = &lock(&f.engine.store).unwrap().state;
        for moved in [&stopped, &stop, &plain, &acknowledged] {
            assert!(state.history.contains_key(moved), "{moved} is in history");
        }
        assert!(!state.controls.contains_key(&plain));
        assert!(!state.stop_sets.contains_key(&stop));
    }
    let request = |id: &str, manager: &str| Request {
        control_version: VERSION,
        request_id: id.into(),
        action: action(manager),
    };
    // A control's retry returns its recorded outcome from history.
    let retried = f
        .engine
        .control(&request(&plain, &f.engine.manager_id))
        .unwrap();
    assert_eq!(retried["operation_id"], serde_json::json!(plain));
    assert_eq!(retried["phase"], "succeeded");
    // Changed arguments or a changed acknowledgement remain conflicts.
    for (id, manager) in [
        (&plain, "other"),
        (&acknowledged, f.engine.manager_id.as_str()),
    ] {
        assert_eq!(
            f.engine.control(&request(id, manager)).unwrap_err().code,
            "request_conflict"
        );
    }
    assert_eq!(
        f.engine
            .stop_workspace_executions("acme", &stop)
            .unwrap_err()
            .code,
        "request_conflict",
        "an archived stop keeps its self-stop acknowledgement"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn a_finished_stop_control_does_not_keep_its_command_but_an_unfinished_one_does() {
    use crate::workspaces::manager::control::{Action as Control, Record};
    let f = Fixture::new();
    let stopped = f.command();
    let pending = f.command();
    let (finished_control, open_control) = (id().expect("id"), id().expect("id"));
    {
        let mut store = lock(&f.engine.store).expect("store");
        let mut state = store.state.clone();
        for (request, execution, phase) in [
            (finished_control.as_str(), &stopped, Phase::Succeeded),
            (open_control.as_str(), &pending, Phase::Accepted),
        ] {
            state.controls.insert(
                request.into(),
                Record {
                    request_id: request.into(),
                    manager_id: f.engine.manager_id.clone(),
                    action: Control::StopExecution {
                        execution: execution.clone(),
                        manager_id: f.engine.manager_id.clone(),
                    },
                    phase,
                    error: None,
                },
            );
        }
        store.commit(state).expect("commit");
    }
    for _ in 0..KEPT {
        f.command();
    }
    let state = storage::Store::snapshot(&f.root).expect("committed state validates");
    // The finished control left with the command it named.
    assert!(!state.executions.executions.contains_key(&stopped));
    assert!(!state.controls.contains_key(&finished_control));
    // A control whose outcome is not recorded keeps its command.
    assert!(state.executions.executions.contains_key(&pending));
    assert!(state.controls.contains_key(&open_control));
    assert!(
        inspection::inspect(
            &f.root,
            &Action::Operation {
                operation: finished_control,
            },
        )
        .is_err()
    );
}

#[cfg(target_os = "macos")]
#[test]
fn command_operations_reference_workspace_arguments_and_copied_records_still_validate() {
    let f = Fixture::new();
    let execution = f.command();
    let mut store = lock(&f.engine.store).expect("store");
    let registration = store.state.workspaces[&f.workspace].operation_id.clone();
    let operation = store.state.executions.executions[&execution]
        .operation_id
        .clone();
    let generation = store.state.executions.executions[&execution].roots["check"].clone();
    assert!(store.state.operations[&registration].arguments.is_some());
    for id in [&operation, &generation] {
        let saved = &store.state.operations[id];
        assert_eq!(saved.arguments, None);
        let encoded = storage::encode(saved).expect("encode");
        assert!(
            !serde_json::from_slice::<serde_json::Value>(&encoded)
                .expect("json")
                .as_object()
                .expect("object")
                .contains_key("arguments")
        );
    }
    // A record that copied its workspace's arguments decodes to the same bytes.
    let mut state = store.state.clone();
    let copied = state.operations.get_mut(&operation).expect("operation");
    copied.arguments = store.state.operations[&registration].arguments.clone();
    let encoded = storage::encode(&*copied).expect("encode");
    let decoded: crate::workspaces::model::Operation = storage::decode(&encoded).expect("decode");
    assert_eq!(&decoded, &*copied);
    assert_eq!(storage::encode(&decoded).expect("encode"), encoded);
    store.commit(state).expect("commit");
    drop(store);
    let state = storage::Store::snapshot(&f.root).expect("copied record validates");
    assert!(state.operations[&operation].arguments.is_some());
}

#[cfg(target_os = "macos")]
fn provision_generation_tmps(f: &Fixture, executions: &[String]) -> Vec<(String, PathBuf)> {
    let data = {
        let store = lock(&f.engine.store).unwrap();
        f.root
            .join("workspaces")
            .join(&store.state.workspaces[&f.workspace].data_id)
    };
    let generations = data.join("generations");
    fs::remove_file(&generations).unwrap();
    storage::directory(&generations).unwrap();
    for dir in ["config", "data", "cache"] {
        storage::directory(&data.join(dir)).unwrap();
    }
    let mut tmps = Vec::new();
    let mut store = lock(&f.engine.store).unwrap();
    let mut state = store.state.clone();
    for execution in executions {
        let generation = state.executions.executions[execution].roots["check"].clone();
        let dir = generations.join(&generation);
        let tmp = dir.join(".tmp");
        storage::directory(&dir).unwrap();
        storage::directory(&tmp).unwrap();
        fs::write(tmp.join("scratch"), "temp\n").unwrap();
        let run = state.runs.get_mut(&generation).unwrap();
        run.storage = Some(crate::execution::process::model::GenerationReceipt {
            root_id: store.root_id.clone(),
            workspace_id: f.workspace.clone(),
            generation_id: generation.clone(),
            plan_digest: String::new(),
            root: storage::binding(&f.root).unwrap(),
            data: storage::binding(&data).unwrap(),
            directory: storage::binding(&dir).unwrap(),
            services: BTreeMap::new(),
            paths: BTreeMap::from([("tmp".into(), storage::binding(&tmp).unwrap())]),
        });
        tmps.push((generation, tmp));
    }
    store.commit(state).unwrap();
    tmps
}

#[cfg(target_os = "macos")]
#[test]
fn archived_runs_keep_removal_and_reset_temporary_inventories_stable() {
    use super::RECENT;
    use crate::workspaces::model::CleanupSelection;

    let f = Fixture::new();
    let source = f.command();
    let mut executions = f.age(&source, 1, RECENT + 1);
    executions.push(source);
    let tmps = provision_generation_tmps(&f, &executions);
    let selection = CleanupSelection {
        data: true,
        ..CleanupSelection::default()
    };
    let cleanup_preview = || {
        f.engine
            .dispatch(Action::Cleanup {
                workspace: f.workspace.clone(),
                selection: selection.clone(),
                confirm: None,
                request_id: id().unwrap(),
            })
            .unwrap()
    };
    let data_reset = |confirm| {
        f.engine
            .dispatch(Action::DataReset {
                workspace: f.workspace.clone(),
                confirm,
                request_id: id().unwrap(),
            })
            .unwrap()
    };
    let cleanup_before = cleanup_preview();
    let reset_before = data_reset(None);
    assert_eq!(
        cleanup_before["targets"]["temporary"]["generations"],
        serde_json::json!(RECENT + 2)
    );
    assert_eq!(
        reset_before["targets"]["temporary"]["generations"],
        serde_json::json!(RECENT + 2)
    );

    // Archiving settled runs past RECENT moves them out of state.runs into
    // history without touching their .tmp folders on disk.
    {
        let mut store = lock(&f.engine.store).unwrap();
        let retired = store
            .update(|state| Ok(super::retire(state, &f.root, &f.workspace)))
            .unwrap();
        assert!(retired.is_empty());
        assert!(
            !store.state.runs.contains_key(&tmps[0].0),
            "oldest run moved to history"
        );
        assert!(store.state.history.contains_key(&tmps[0].0));
    }

    let cleanup_after = cleanup_preview();
    let reset_after = data_reset(None);
    assert_eq!(cleanup_after["digest"], cleanup_before["digest"]);
    assert_eq!(reset_after["digest"], reset_before["digest"]);
    assert_eq!(
        cleanup_after["targets"]["temporary"]["generations"],
        serde_json::json!(RECENT + 2)
    );

    // Confirming with the pre-archival digest succeeds and deletes the
    // archived run's temporary entry too.
    let reset = data_reset(reset_before["digest"].as_str().map(str::to_owned));
    let op = reset["operation"]["id"].as_str().unwrap().to_owned();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let current = f.engine.operation(&op).unwrap();
        if current["operation"]["phase"] == "succeeded" {
            break;
        }
        assert!(Instant::now() < deadline, "reset did not finish: {current}");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!tmps[0].1.join("scratch").exists());
}
