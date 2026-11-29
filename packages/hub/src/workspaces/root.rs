//! Root workspace activation, shared registration admission and dependent recovery.

use super::{
    engine::{Engine, insert_registration, lock},
    model::{Attach, Error, Phase, Registry, Result, RootWorkspace, id},
};

/// Adds the root outcome to the operation's live or saved public result.
pub(super) fn decorate(value: &mut serde_json::Value, operation: &super::model::Operation) {
    if let Some(root) = &operation.root_workspace {
        value["root_workspace"] = serde_json::json!(root);
    }
}

/// Historical IDs may outlive forgotten root history; present bindings must
/// name the same project's actual root and cannot introduce dependency cycles.
pub(super) fn valid(state: &Registry, operation: &super::model::Operation) -> bool {
    let Some(root) = &operation.root_workspace else {
        return true;
    };
    match root.outcome.as_str() {
        "suppressed" => root.workspace_id.is_none(),
        "created" | "reused" => root.workspace_id.as_deref().is_some_and(|id| {
            super::model::valid_id(id)
                && state.workspaces.get(id).is_none_or(|workspace| {
                    let requested = &state.workspaces[&operation.workspace_id];
                    workspace.project_id == requested.project_id
                        && workspace
                            .checkout
                            .same(&state.projects[&requested.project_id].source)
                })
        }),
        _ => false,
    }
}

/// Reserves root intent in the requested registration's transaction. `None`
/// means the request itself attaches the root under its explicit name.
pub(super) fn reserve(
    state: &mut Registry,
    arguments: &Attach,
    manager: &str,
    slots: usize,
) -> Result<Option<RootWorkspace>> {
    let root = state.workspaces.values().find(|workspace| {
        workspace.removal.is_none() && workspace.checkout.same(&arguments.project)
    });
    if let Some(root) = root {
        return Ok(Some(RootWorkspace {
            workspace_id: Some(root.id.clone()),
            outcome: "reused".into(),
        }));
    }
    if arguments.git.is_none()
        && !super::engine::creates_gate_workspace(arguments)
        && arguments.checkout.same(&arguments.project)
    {
        state.root_registration_suppressed = false;
        return Ok(None);
    }
    if state.root_registration_suppressed {
        return Ok(Some(RootWorkspace {
            workspace_id: None,
            outcome: "suppressed".into(),
        }));
    }
    if arguments.name == "main"
        || state
            .workspaces
            .values()
            .any(|workspace| workspace.removal.is_none() && workspace.name == "main")
    {
        return Err(Error::new(
            "workspace_name",
            "main is needed for the project root; first use hub workspace attach ROOT_NAME PROJECT_ROOT to register the root under another name",
        ));
    }
    let pending = state
        .operations
        .live()
        .filter(|(_, operation)| !operation.phase.terminal() && operation.manager_id == manager)
        .count();
    if state.workspaces.len() + slots > 1024
        || state.operations.len() + slots > 4096
        || state.request_slots() + slots > 4096
    {
        return Err(Error::new(
            "workspace_limit",
            "root and requested workspace exceed registration capacity",
        ));
    }
    if pending + slots > 8 {
        return Err(Error::new(
            "operation_capacity",
            "root and requested workspace exceed pending registration capacity",
        ));
    }
    let root_arguments = Attach {
        selection: None,
        continuation: None,
        name: "main".into(),
        project: arguments.project.clone(),
        checkout: arguments.project.clone(),
        git: None,
        gate: None,
        copy: Vec::new(),
        initial: None,
    };
    let operation = insert_registration(state, &root_arguments, &id()?, None, manager)?;
    Ok(Some(RootWorkspace {
        workspace_id: Some(operation.workspace_id),
        outcome: "created".into(),
    }))
}

impl Engine {
    /// An existing project can first activate through a repeated create/attach.
    /// Keep its accepted checkout intent and primary result unchanged.
    pub(super) fn activate_existing_root(&self, operation: &super::model::Operation) -> Result<()> {
        if operation.root_workspace.is_some() {
            return Ok(());
        }
        let mut store = lock(&self.store)?;
        if store.state.operations[&operation.id]
            .root_workspace
            .is_none()
        {
            store.update(|state| {
                let root = reserve(state, operation.attach(), &self.manager_id, 1)?;
                let root = root.unwrap_or_else(|| RootWorkspace {
                    workspace_id: Some(operation.workspace_id.clone()),
                    outcome: "reused".into(),
                });
                state
                    .operations
                    .get_mut(&operation.id)
                    .expect("registered operation")
                    .root_workspace = Some(root);
                Ok(())
            })?;
        }
        drop(store);
        self.prepare_root(&operation.id, false)
    }

    /// Finish the journaled root before the requested checkout has effects.
    /// A shared admission mutex serializes concurrent requests outside the store
    /// lock. Await an explicit root worker under its workspace lock; explicit
    /// recovery resumes the same root intent after manager loss.
    pub(super) fn prepare_root(&self, operation: &str, recover: bool) -> Result<()> {
        {
            let store = lock(&self.store)?;
            let requested = &store.state.operations[operation];
            if requested
                .root_workspace
                .as_ref()
                .and_then(|root| root.workspace_id.as_ref())
                .is_none_or(|id| *id == requested.workspace_id)
            {
                return Ok(());
            }
        }
        let mutex = self.workspace_lock("root-registration")?;
        let _activation = lock(&mutex)?;
        let root = {
            let store = lock(&self.store)?;
            let requested = &store.state.operations[operation];
            let root_id = requested
                .root_workspace
                .as_ref()
                .and_then(|root| root.workspace_id.as_deref());
            let Some(workspace) = root_id.and_then(|id| store.state.workspaces.get(id)) else {
                return Ok(());
            };
            if workspace.id == requested.workspace_id {
                return Ok(());
            }
            let root = &store.state.operations[&workspace.operation_id];
            if root.phase == Phase::Succeeded {
                return Ok(());
            }
            root.clone()
        };
        let root_mutex = self.workspace_lock(&root.workspace_id)?;
        let result = {
            let _root = lock(&root_mutex)?;
            // Root intent has no dependency of its own. Recheck admission while
            // holding its lock, including completion by an explicit attachment.
            self.work_locked(&root.id, &root.generation_id, recover, || {})
        };
        if let Err(cause) = result {
            let mut error = registration_error(&root, &cause);
            if let Err(recording) = self.record_root_failure(&root, &cause) {
                error
                    .context
                    .insert("recording_failure".into(), serde_json::json!(recording));
            }
            return Err(error);
        }
        if lock(&self.store)?.state.operations[&root.id].phase != Phase::Succeeded {
            return Err(registration_error(
                &root,
                &Error::new(
                    "registration_incomplete",
                    "root workspace registration did not succeed",
                ),
            ));
        }
        Ok(())
    }

    /// Reacquire root ownership after work returns; another worker may have
    /// resumed or completed it. A refusal to acquire ownership is not its failure.
    fn record_root_failure(&self, root: &super::model::Operation, cause: &Error) -> Result<()> {
        if matches!(
            cause.code.as_str(),
            "operation_busy" | "stale_generation" | "stale_operation"
        ) {
            return Ok(());
        }
        let mutex = self.workspace_lock(&root.workspace_id)?;
        let Ok(_root) = mutex.try_lock() else {
            return Ok(());
        };
        let current = {
            let store = lock(&self.store)?;
            store.state.operations.get(&root.id).is_some_and(|current| {
                current.generation_id == root.generation_id
                    && !current.phase.terminal()
                    && current.phase != Phase::RecoveryRequired
            })
        };
        if current {
            self.record_failure(&root.id, &root.generation_id, cause)?;
        }
        Ok(())
    }
}

fn registration_error(root: &super::model::Operation, cause: &Error) -> Error {
    let mut error = Error::new(
        "root_registration",
        format!(
            "root workspace {} ({}) registration failed: {}; inspect hub operation show {}",
            root.attach().name,
            root.workspace_id,
            cause.message,
            root.id,
        ),
    );
    error.context.insert(
        "root_workspace_id".into(),
        serde_json::json!(root.workspace_id),
    );
    error
        .context
        .insert("root_operation_id".into(), serde_json::json!(root.id));
    error.context.insert(
        "root_generation_id".into(),
        serde_json::json!(root.generation_id),
    );
    error
        .context
        .insert("cause".into(), serde_json::json!(cause));
    error
}

/// Retiring the root is an explicit opt-out, independent of retained history.
pub(super) fn record_retirement(state: &mut Registry, workspace_id: &str) {
    let workspace = &state.workspaces[workspace_id];
    if workspace.removal.is_some()
        && state.projects[&workspace.project_id]
            .source
            .same(&workspace.checkout)
    {
        state.root_registration_suppressed = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use assert_fs::TempDir;
    use std::{
        fs,
        path::PathBuf,
        sync::{Arc, Barrier},
    };

    struct Fixture {
        _directory: TempDir,
        project: PathBuf,
        checkout: PathBuf,
        state: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let directory = TempDir::new().unwrap();
            let project = directory.path().join("acme");
            let checkout = directory.path().join("review");
            fs::create_dir_all(project.join(".hub")).unwrap();
            fs::create_dir(&checkout).unwrap();
            let state = project.join(".hub/local/state");
            Self {
                _directory: directory,
                project,
                checkout,
                state,
            }
        }

        fn attach(
            &self,
            engine: &Engine,
            name: &str,
            path: &std::path::Path,
        ) -> super::super::model::Operation {
            let (operation, _) = engine
                .reserve(name.into(), &self.project, path, &id().unwrap())
                .unwrap();
            engine
                .work(&operation.id, &operation.generation_id, false)
                .unwrap();
            operation
        }
    }

    #[test]
    fn root_activation_waits_for_explicit_root_attachment() {
        let f = Fixture::new();
        let engine = Arc::new(Engine::open(&f.state).unwrap());
        let root = engine
            .reserve("source".into(), &f.project, &f.project, &id().unwrap())
            .unwrap()
            .0;
        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let root_worker = {
            let engine = Arc::clone(&engine);
            let entered = Arc::clone(&entered);
            let release = Arc::clone(&release);
            let root = root.clone();
            std::thread::spawn(move || {
                engine.work_after(&root.id, &root.generation_id, false, || {
                    entered.wait();
                    release.wait();
                })
            })
        };
        entered.wait();
        let requested = engine
            .reserve("review".into(), &f.project, &f.checkout, &id().unwrap())
            .unwrap()
            .0;
        assert_eq!(requested.root_workspace.as_ref().unwrap().outcome, "reused");
        let (sender, receiver) = std::sync::mpsc::channel();
        let child_worker = {
            let engine = Arc::clone(&engine);
            let requested = requested.clone();
            std::thread::spawn(move || {
                let result = engine.work(&requested.id, &requested.generation_id, false);
                if let Err(error) = &result {
                    engine
                        .record_failure(&requested.id, &requested.generation_id, error)
                        .unwrap();
                }
                sender.send(result).unwrap();
            })
        };
        let early = receiver.recv_timeout(std::time::Duration::from_millis(200));
        release.wait();
        root_worker.join().unwrap().unwrap();
        child_worker.join().unwrap();
        assert!(matches!(
            early,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        ));
        receiver.recv().unwrap().unwrap();
        let store = lock(&engine.store).unwrap();
        assert_eq!(store.state.workspaces.len(), 2);
        for operation in [&root, &requested] {
            let current = &store.state.operations[&operation.id];
            assert_eq!(current.phase, Phase::Succeeded);
            assert!(current.detail.is_none());
            assert_eq!(
                store.state.workspaces[&operation.workspace_id].state,
                super::super::model::RuntimeState::Stopped
            );
        }
    }

    #[test]
    fn root_activation_failure_identifies_the_root_operation_and_preserves_its_state() {
        let f = Fixture::new();
        let engine = Arc::new(Engine::open(&f.state).unwrap());
        let requested = engine
            .reserve("review".into(), &f.project, &f.checkout, &id().unwrap())
            .unwrap()
            .0;
        let root_id = requested
            .root_workspace
            .as_ref()
            .unwrap()
            .workspace_id
            .as_ref()
            .unwrap();
        let root = {
            let store = lock(&engine.store).unwrap();
            let workspace = &store.state.workspaces[root_id];
            store.state.operations[&workspace.operation_id].clone()
        };
        // Root storage exists without Hub's ownership receipt; no source files
        // or requested checkout preparation may be adopted to get past it.
        fs::create_dir_all(f.state.join("workspaces").join(root_id)).unwrap();
        let error = engine
            .dispatch(super::super::model::Action::Recover {
                operation: requested.id.clone(),
                generation: requested.generation_id.clone(),
                settle_compose_creation: false,
            })
            .unwrap_err();
        assert_eq!(error.code, "root_registration");
        assert_eq!(error.context["root_workspace_id"], *root_id);
        assert_eq!(error.context["root_operation_id"], root.id);
        assert_eq!(error.context["root_generation_id"], root.generation_id);
        assert_eq!(error.context["cause"]["code"], "ownership_ambiguous");
        let store = lock(&engine.store).unwrap();
        assert_eq!(
            store.state.workspaces[root_id].state,
            super::super::model::RuntimeState::RecoveryRequired
        );
        assert_eq!(
            store.state.operations[&root.id].detail.as_deref(),
            Some("ownership_ambiguous")
        );
        assert_eq!(
            store.state.operations[&requested.id].detail.as_deref(),
            Some("root_registration")
        );
        assert_eq!(
            store.state.operations[&requested.id].failure_context["root_operation_id"],
            root.id
        );
        assert!(
            !f.state
                .join("workspaces")
                .join(&requested.workspace_id)
                .exists()
        );
    }

    #[test]
    fn root_activation_registers_borrowed_main_and_keeps_requested_identity() {
        let f = Fixture::new();
        let engine = Arc::new(Engine::open(&f.state).unwrap());
        let operation = f.attach(&engine, "review", &f.checkout);
        let root = operation.root_workspace.as_ref().unwrap();
        assert_eq!(root.outcome, "created");
        assert_ne!(root.workspace_id.as_ref().unwrap(), &operation.workspace_id);
        let store = lock(&engine.store).unwrap();
        assert_eq!(store.state.workspaces.len(), 2);
        let workspace = &store.state.workspaces[root.workspace_id.as_ref().unwrap()];
        assert_eq!(workspace.name, "main");
        assert_eq!(workspace.provider, "directory");
        assert_eq!(workspace.state, super::super::model::RuntimeState::Stopped);
        assert!(
            workspace
                .checkout
                .same(&store.state.projects[&workspace.project_id].source)
        );
        assert_eq!(
            super::super::select_registered(&store.state, &f.project.canonicalize().unwrap())
                .unwrap(),
            workspace.id
        );
        assert!(!f.project.join(".hub/local/workspace.json").exists());
        assert!(store.state.runs.is_empty());
        drop(store);
        let error = engine
            .remove_workspace("main", true, false, None, &id().unwrap())
            .unwrap_err();
        assert_eq!(error.code, "checkout_borrowed");
        let view = engine.operation(&operation.id).unwrap();
        assert_eq!(view["workspace"]["id"], operation.workspace_id);
        assert_eq!(
            view["root_workspace"]["workspace_id"],
            *root.workspace_id.as_ref().unwrap()
        );
    }

    #[test]
    fn root_activation_reuses_explicit_root_and_rejects_name_conflicts_without_writes() {
        let f = Fixture::new();
        let engine = Engine::open(&f.state).unwrap();
        let error = engine
            .reserve("main".into(), &f.project, &f.checkout, &id().unwrap())
            .unwrap_err();
        assert_eq!(error.code, "workspace_name");
        assert!(lock(&engine.store).unwrap().state.workspaces.is_empty());
        let explicit = f.attach(&engine, "source", &f.project);
        let review = f.attach(&engine, "main", &f.checkout);
        assert_eq!(review.root_workspace.as_ref().unwrap().outcome, "reused");
        assert_eq!(
            review.root_workspace.unwrap().workspace_id,
            Some(explicit.workspace_id)
        );
        assert_eq!(lock(&engine.store).unwrap().state.workspaces.len(), 2);
    }

    #[test]
    fn root_activation_survives_restart_and_respects_retirement_after_forgetting() {
        let f = Fixture::new();
        let engine = Arc::new(Engine::open(&f.state).unwrap());
        let requested = engine
            .reserve("review".into(), &f.project, &f.checkout, &id().unwrap())
            .unwrap()
            .0;
        drop(engine);
        let engine = Arc::new(Engine::open(&f.state).unwrap());
        engine
            .work(&requested.id, &requested.generation_id, true)
            .unwrap();
        let root_id = requested.root_workspace.unwrap().workspace_id.unwrap();
        engine
            .remove_workspace(&root_id, false, false, None, &id().unwrap())
            .unwrap();
        assert_eq!(
            engine
                .dispatch(super::super::model::Action::SelectWorkspace {
                    routing: false,
                    directory: f.project.canonicalize().unwrap(),
                })
                .unwrap_err()
                .code,
            "workspace_selection"
        );
        engine.forget_workspace(&root_id).unwrap();
        assert!(f.project.exists());
        drop(engine);
        let engine = Arc::new(Engine::open(&f.state).unwrap());
        let next = f.checkout.with_file_name("next");
        fs::create_dir(&next).unwrap();
        let next = f.attach(&engine, "next", &next);
        assert_eq!(next.root_workspace.unwrap().outcome, "suppressed");
        let root = f.attach(&engine, "source", &f.project);
        assert_ne!(root.workspace_id, root_id);
        assert!(
            !lock(&engine.store)
                .unwrap()
                .state
                .root_registration_suppressed
        );
    }

    #[test]
    fn root_activation_concurrent_requests_converge_and_retries_keep_the_outcome() {
        let f = Fixture::new();
        let engine = Arc::new(Engine::open(&f.state).unwrap());
        let barrier = Arc::new(Barrier::new(2));
        let other = f.checkout.with_file_name("other");
        fs::create_dir(&other).unwrap();
        let handles: Vec<_> = [f.checkout.clone(), other]
            .into_iter()
            .enumerate()
            .map(|(index, path)| {
                let engine = Arc::clone(&engine);
                let barrier = Arc::clone(&barrier);
                let project = f.project.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    let request = id().unwrap();
                    let name = format!("review-{index}");
                    let operation = engine
                        .reserve(name.clone(), &project, &path, &request)
                        .unwrap()
                        .0;
                    engine
                        .work(&operation.id, &operation.generation_id, false)
                        .unwrap();
                    let retry = engine.reserve(name, &project, &path, &request).unwrap();
                    assert!(!retry.1);
                    assert_eq!(retry.0.root_workspace, operation.root_workspace);
                    operation.root_workspace.unwrap().workspace_id.unwrap()
                })
            })
            .collect();
        let roots: Vec<_> = handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect();
        assert_eq!(roots[0], roots[1]);
        assert_eq!(lock(&engine.store).unwrap().state.workspaces.len(), 3);
    }

    #[test]
    fn root_activation_applies_to_existing_projects_on_repeated_attachment() {
        let f = Fixture::new();
        let engine = Arc::new(Engine::open(&f.state).unwrap());
        let original = f.attach(&engine, "review", &f.checkout);
        // Existing registrations predate root activation and have no outcome.
        let root_id = original.root_workspace.unwrap().workspace_id.unwrap();
        let mut store = lock(&engine.store).unwrap();
        let mut state = store.state.clone();
        let root = state.workspaces.remove(&root_id).unwrap();
        state.operations.remove(&root.operation_id);
        state
            .requests
            .retain(|_, operation| *operation != root.operation_id);
        state
            .operations
            .get_mut(&original.id)
            .unwrap()
            .root_workspace = None;
        store.commit(state).unwrap();
        drop(store);
        let result = engine
            .dispatch(super::super::model::Action::Attach {
                name: "review".into(),
                project: f.project.clone(),
                checkout: f.checkout.clone(),
                request_id: id().unwrap(),
                gate: false,
                initial: None,
            })
            .unwrap();
        assert_eq!(result["workspace"]["id"], original.workspace_id);
        assert_eq!(result["root_workspace"]["outcome"], "created");
        let store = lock(&engine.store).unwrap();
        assert_eq!(store.state.workspaces.len(), 2);
        let root =
            &store.state.workspaces[result["root_workspace"]["workspace_id"].as_str().unwrap()];
        assert_eq!(root.state, super::super::model::RuntimeState::Stopped);
    }
}
