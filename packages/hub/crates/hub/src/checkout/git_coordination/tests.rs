//! Workspace coordination: Manager-owned Git effect, receipt and recovery boundary acceptance.

use super::*;
use crate::workspaces::model::{Action, PreparationRequest, id};
use canonic_hub_checkout::test_support::{Fixture, git};
use std::sync::Arc;

fn reserve(f: &Fixture, engine: &Engine, name: &str, request: &str) -> Operation {
    engine
        .reserve_git(
            name.into(),
            &f.source,
            &f.path(name),
            name,
            true,
            None,
            request,
        )
        .unwrap()
        .0
}

#[test]
fn workspace_base_admission_locks_keep_waiters_and_retire_idle_requests() {
    let f = Fixture::new();
    let engine = Engine::open(&f.path("state")).unwrap();
    let first = engine.workspace_lock("creation:first").unwrap();
    let waiter = engine.workspace_lock("creation:first").unwrap();
    assert!(Arc::ptr_eq(&first, &waiter));
    let weak = Arc::downgrade(&first);
    drop(first);
    let another = engine.workspace_lock("creation:another").unwrap();
    assert!(
        weak.upgrade().is_some(),
        "waiting requests retain their shared lock"
    );
    drop(waiter);
    drop(another);
    let _next = engine.workspace_lock("creation:next").unwrap();
    assert!(
        weak.upgrade().is_none(),
        "finished request locks are retired"
    );
}

#[test]
fn workspace_base_legacy_git_request_replays_without_fetch_and_rejects_new_choices() {
    let f = Fixture::new();
    let engine = Engine::open(&f.path("state")).unwrap();
    let request = id().unwrap();
    let original = reserve(&f, &engine, "legacy", &request);
    let selected = |inputs| {
        engine.reserve_git_selected(
            "legacy".into(),
            &f.source,
            &f.path("legacy"),
            "legacy",
            true,
            None,
            &request,
            None,
            Vec::new(),
            Some(&inputs),
        )
    };
    let inputs = crate::checkout::base::Request {
        caller: f.source.clone(),
        ..Default::default()
    };
    // This fixture has no remote: a new resolution would fail instead of replaying.
    assert_eq!(selected(inputs.clone()).unwrap(), (original, false));
    for changed in [
        crate::checkout::base::Request {
            no_fetch: true,
            ..inputs.clone()
        },
        crate::checkout::base::Request {
            source: Some("main".into()),
            ..inputs.clone()
        },
        crate::checkout::base::Request {
            copy_source: Some("main".into()),
            ..inputs
        },
    ] {
        assert_eq!(selected(changed).unwrap_err().code, "request_conflict");
    }
}

#[test]
fn workspace_base_replay_keeps_pin_and_copy_source_after_remote_disappears() {
    let f = Fixture::new();
    let remote = f.path("remote.git");
    git(
        &f.source,
        &["clone", "--bare", ".", remote.to_str().unwrap()],
    );
    git(
        &f.source,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    let engine = Engine::open(&f.path("state")).unwrap();
    let request = id().unwrap();
    std::fs::write(f.source.join(".gitattributes"), "*.psd filter=lfs\n").unwrap();
    git(&f.source, &["add", ".gitattributes"]);
    git(
        &f.source,
        &["commit", "-m", "unpublished source attributes"],
    );
    let inputs = crate::checkout::base::Request {
        caller: f.source.clone(),
        ..Default::default()
    };
    let create = |inputs| {
        engine.reserve_git_selected(
            "optimization".into(),
            &f.source,
            &f.path("optimization"),
            "optimization",
            true,
            None,
            &request,
            None,
            vec![".env".into()],
            Some(&inputs),
        )
    };
    let (operation, fresh) = create(inputs.clone()).unwrap();
    assert!(fresh);
    assert_eq!(operation.attach().git.as_ref().unwrap().commit, f.commit);
    assert_eq!(
        operation
            .attach()
            .selection
            .as_ref()
            .unwrap()
            .copy_source
            .path,
        f.source.canonicalize().unwrap()
    );
    std::fs::rename(remote, f.path("offline.git")).unwrap();
    std::fs::write(f.source.join("tracked"), "new local commit").unwrap();
    git(&f.source, &["commit", "-am", "new local"]);
    let mut changed_defaults = inputs.clone();
    changed_defaults.base.branch = Some("different-integration".into());
    let (replayed, fresh) = create(changed_defaults).unwrap();
    assert!(!fresh);
    assert_eq!(replayed, operation);
    assert_eq!(
        create(crate::checkout::base::Request {
            no_fetch: true,
            ..inputs
        })
        .unwrap_err()
        .code,
        "request_conflict"
    );
    let engine = Arc::new(engine);
    engine
        .work(&operation.id, &operation.generation_id, true)
        .unwrap();
    assert!(!f.path("optimization/.gitattributes").exists());
    assert!(f.source.join(".gitattributes").exists());
}

#[test]
fn workspace_base_explicit_head_uses_caller_worktree_and_copies_from_project() {
    let f = Fixture::new();
    let (caller, _) = f.create("caller");
    std::fs::write(caller.destination.join("tracked"), "caller commit").unwrap();
    git(&caller.destination, &["commit", "-am", "caller work"]);
    let caller_commit = git(&caller.destination, &["rev-parse", "HEAD"]);
    let engine = Engine::open(&f.path("state")).unwrap();
    let (op, _) = engine
        .reserve_git_selected(
            "continued".into(),
            &f.source,
            &f.path("continued"),
            "continued",
            true,
            Some("HEAD"),
            &id().unwrap(),
            None,
            vec![".env".into()],
            Some(&crate::checkout::base::Request {
                caller: caller.destination,
                ..Default::default()
            }),
        )
        .unwrap();
    assert_eq!(op.attach().git.as_ref().unwrap().commit, caller_commit);
    assert_eq!(
        op.attach().selection.as_ref().unwrap().copy_source.path,
        f.source.canonicalize().unwrap()
    );
    std::fs::write(f.source.join(".env"), "project settings").unwrap();
    let engine = Arc::new(engine);
    engine.work(&op.id, &op.generation_id, true).unwrap();
    assert_eq!(
        std::fs::read_to_string(f.path("continued/.env")).unwrap(),
        "project settings"
    );
}

#[test]
fn workspace_base_initial_source_main_uses_project_not_the_caller_worktree() {
    let f = Fixture::new();
    let (caller, _) = f.create("caller");
    std::fs::write(caller.destination.join("tracked"), "caller-only commit").unwrap();
    git(&caller.destination, &["commit", "-am", "caller work"]);
    assert_ne!(git(&caller.destination, &["rev-parse", "HEAD"]), f.commit);
    let engine = Engine::open(&f.path("state")).unwrap();
    let (op, _) = engine
        .reserve_git_selected(
            "continued".into(),
            &f.source,
            &f.path("continued"),
            "continued",
            true,
            Some("HEAD"),
            &id().unwrap(),
            None,
            Vec::new(),
            Some(&crate::checkout::base::Request {
                caller: caller.destination,
                source: Some("main".into()),
                ..Default::default()
            }),
        )
        .unwrap();
    assert_eq!(op.attach().git.as_ref().unwrap().commit, f.commit);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "The same task and checkout are compared before and after a revised attempt"
)]
fn blocked_preparation_reselects_a_git_revision_without_recreating_the_task() {
    use crate::checkout::preparation::{pin, request_id};
    use crate::workspaces::model::PreparationRequest;
    let f = Fixture::new();
    let engine = Arc::new(Engine::open(&f.path("state")).unwrap());
    let revision = git(
        &f.source,
        &["commit-tree", "HEAD^{tree}", "-m", "Disposable source"],
    );
    let (op, _) = engine
        .reserve_git(
            "review".into(),
            &f.source,
            &f.path("review"),
            "review",
            true,
            Some(&revision),
            &id().unwrap(),
        )
        .unwrap();
    let common = &op.attach().git.as_ref().unwrap().common.path;
    std::fs::rename(
        common
            .join("objects")
            .join(&revision[..2])
            .join(&revision[2..]),
        f.path("unavailable-commit"),
    )
    .unwrap();
    let failure = engine.work(&op.id, &op.generation_id, false).unwrap_err();
    assert_eq!(failure.context["category"], "revision_unavailable");
    engine
        .record_failure(&op.id, &op.generation_id, &failure)
        .unwrap();
    let (workspace, operation, generation) =
        pin(&f.path("state"), "review".into(), None, None).unwrap();
    assert_eq!(
        (&workspace, &operation, &generation),
        (&op.workspace_id, &op.id, &op.generation_id)
    );
    let same = PreparationRequest {
        operation: operation.clone(),
        generation: generation.clone(),
        from: None,
        repo_from: Vec::new(),
    };
    let refused = engine
        .dispatch(Action::Prepare {
            workspace: workspace.clone(),
            request_id: request_id(&same).unwrap(),
            selection: same,
        })
        .unwrap_err();
    assert_eq!(refused.code, "preparation_selection_required");
    assert!(refused.message.contains("--from REV"));
    let selection = PreparationRequest {
        operation: op.id.clone(),
        generation: op.generation_id.clone(),
        from: Some("HEAD".into()),
        repo_from: Vec::new(),
    };
    let request = id().unwrap();
    engine
        .dispatch(Action::Prepare {
            workspace: op.workspace_id.clone(),
            selection,
            request_id: request.clone(),
        })
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let result = engine.operation(&request).unwrap();
        if result["operation"]["phase"] == "succeeded" {
            assert_eq!(result["preparation"]["outcome"], "ready");
            assert_eq!(result["workspace"]["id"], op.workspace_id);
            let (_, current, current_generation) =
                pin(&f.path("state"), Some(&workspace), None, None).unwrap();
            assert_eq!(current, request);
            assert_ne!(current_generation, generation);
            break;
        }
        assert!(
            matches!(
                result["operation"]["phase"].as_str(),
                Some("accepted" | "effect_pending")
            ),
            "{result}"
        );
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    for pinned in [operation, request.clone()] {
        let selection = PreparationRequest {
            operation: pinned,
            generation: generation.clone(),
            from: None,
            repo_from: Vec::new(),
        };
        let stale = engine
            .dispatch(Action::Prepare {
                workspace: workspace.clone(),
                request_id: request_id(&selection).unwrap(),
                selection,
            })
            .unwrap_err();
        assert_eq!(stale.code, "stale_operation");
    }
    assert_eq!(
        engine.operation(&request).unwrap()["preparation"]["outcome"],
        "ready"
    );
}

#[test]
fn a_recorded_selection_retry_replays_after_success_and_refuses_conflicting_reuse() {
    use crate::workspaces::model::PreparationRequest;
    let f = Fixture::new();
    let engine = Arc::new(Engine::open(&f.path("state")).unwrap());
    let op = reserve(&f, &engine, "review", &id().unwrap());
    engine
        .record_failure(
            &op.id,
            &op.generation_id,
            &Error::new("interrupted", "before provider effects"),
        )
        .unwrap();
    let retry = PreparationRequest {
        operation: op.id.clone(),
        generation: op.generation_id.clone(),
        from: None,
        repo_from: Vec::new(),
    };
    let request = crate::checkout::preparation::request_id(&retry).unwrap();
    let prepare = |selection: PreparationRequest| {
        engine.dispatch(Action::Prepare {
            workspace: op.workspace_id.clone(),
            selection,
            request_id: request.clone(),
        })
    };
    std::thread::scope(|threads| {
        let first = threads.spawn(|| prepare(retry.clone()));
        let duplicate = prepare(retry.clone());
        assert_eq!(first.join().unwrap().unwrap()["operation"]["id"], op.id);
        assert_eq!(duplicate.unwrap()["operation"]["id"], op.id);
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while engine.operation(&request).unwrap()["operation"]["phase"] != "succeeded" {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    // The first reply was lost: repeating the request returns the finished
    // attempt instead of refusing it as no longer blocked.
    let replay = prepare(retry.clone()).unwrap();
    assert_eq!(replay["operation"]["id"], op.id, "{replay}");
    assert_eq!(replay["operation"]["phase"], "succeeded", "{replay}");
    let revised = PreparationRequest {
        from: Some("HEAD".into()),
        ..retry
    };
    assert_eq!(prepare(revised).unwrap_err().code, "request_conflict");
}

#[test]
fn a_preparation_retry_waits_for_a_free_worker_like_a_fresh_registration() {
    use crate::workspaces::engine::PREPARATION_WORKERS;
    use crate::workspaces::model::PreparationRequest;
    use std::sync::{Condvar, Mutex, atomic::AtomicUsize, atomic::Ordering};
    let f = Fixture::new();
    let engine = Arc::new(Engine::open(&f.path("state")).unwrap());
    let op = reserve(&f, &engine, "review", &id().unwrap());
    engine
        .record_failure(
            &op.id,
            &op.generation_id,
            &Error::new("interrupted", "before provider effects"),
        )
        .unwrap();
    let retry = PreparationRequest {
        operation: op.id.clone(),
        generation: op.generation_id.clone(),
        from: None,
        repo_from: Vec::new(),
    };
    let request = crate::checkout::preparation::request_id(&retry).unwrap();
    let phase = || engine.operation(&op.id).unwrap()["operation"]["phase"].clone();
    // Every worker takes a placeholder and holds it until the gate opens.
    let gate = Arc::new((Mutex::new(false), Condvar::new(), AtomicUsize::new(0)));
    let held = Arc::clone(&gate);
    *crate::workspaces::engine::lock(&engine.preparation_hook).unwrap() =
        Some(Arc::new(move |operation: &str| {
            if operation.starts_with("busy-") {
                held.2.fetch_add(1, Ordering::SeqCst);
                let open = held.0.lock().unwrap();
                drop(held.1.wait_while(open, |open| !*open).unwrap());
            }
        }));
    for index in 0..PREPARATION_WORKERS {
        engine.spawn(format!("busy-{index}"), "busy".into());
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while gate.2.load(Ordering::SeqCst) < PREPARATION_WORKERS {
        assert!(
            std::time::Instant::now() < deadline,
            "workers take the placeholders"
        );
        std::thread::yield_now();
    }
    std::thread::scope(|threads| {
        let reply = threads.spawn(|| {
            engine.dispatch(Action::Prepare {
                workspace: op.workspace_id.clone(),
                selection: retry,
                request_id: request.clone(),
            })
        });
        std::thread::sleep(std::time::Duration::from_millis(500));
        assert_ne!(
            phase(),
            "succeeded",
            "a retry ran while every worker was busy"
        );
        *gate.0.lock().unwrap() = true;
        gate.1.notify_all();
        assert_eq!(reply.join().unwrap().unwrap()["operation"]["id"], op.id);
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while phase() != "succeeded" {
        assert!(std::time::Instant::now() < deadline, "{}", phase());
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

#[test]
fn progress_reads_the_saved_git_outcome_without_inspecting_the_worktree() {
    let f = Fixture::new();
    let engine = Arc::new(Engine::open(&f.path("state")).unwrap());
    let op = reserve(&f, &engine, "review", &id().unwrap());
    engine.work(&op.id, &op.generation_id, true).unwrap();
    std::fs::write(f.path("review").join(".git"), "unreadable gitfile\n").unwrap();
    let progress = engine
        .dispatch(Action::OperationProgress {
            operation: op.id.clone(),
        })
        .unwrap();
    assert_eq!(progress["operation"]["phase"], "succeeded");
    assert_eq!(progress["workspace"]["state"], "stopped");
    let observed = engine.operation(&op.id).unwrap();
    assert_eq!(observed["workspace"]["state"], "recovery_required");
}

#[test]
fn recovery_at_each_provider_checkpoint_preserves_source_and_identity() {
    for boundary in [
        "accepted",
        "intent",
        "directory",
        "effect",
        "receipt",
        "published",
    ] {
        let f = Fixture::new();
        let root = f.path("state");
        let engine = Arc::new(Engine::open(&root).unwrap());
        let op = reserve(&f, &engine, "alpha", &id().unwrap());
        let preparing = engine
            .dispatch(Action::Operation {
                operation: op.id.clone(),
            })
            .unwrap();
        assert_eq!(preparing["workspace"]["state"], "preparing");
        assert_eq!(
            preparing["workspace"]["checkout_observation"],
            "unreceipted"
        );
        if boundary != "accepted" {
            let (previous, mut workspace, _, _) = engine
                .begin(&op.id, &op.generation_id, false)
                .unwrap()
                .unwrap();
            let intent = previous.attach().git.as_ref().unwrap();
            if matches!(boundary, "directory" | "effect") {
                std::fs::create_dir(&intent.destination).unwrap();
                let directory = storage::binding(&intent.destination).unwrap();
                engine
                    .git_checkpoint(&previous, |saved| {
                        saved.checkout = directory.clone();
                        saved.git_directory = Some(directory.clone());
                    })
                    .unwrap();
                if boundary == "effect" {
                    crate::checkout::git::prepare(intent, &directory, false).unwrap(); // Git effect; intentionally lose provider receipt.
                }
            } else if matches!(boundary, "receipt" | "published") {
                engine
                    .prepare_git(&previous, &mut workspace, intent, false)
                    .unwrap();
                if boundary == "published" {
                    engine.work(&op.id, &op.generation_id, true).unwrap();
                }
            }
        }
        drop(engine);
        let engine = Arc::new(Engine::open(&root).unwrap());
        engine
            .dispatch(Action::Recover {
                operation: op.id.clone(),
                generation: op.generation_id.clone(),
                settle_compose_creation: false,
            })
            .unwrap();
        let value = engine
            .dispatch(Action::Operation {
                operation: op.id.clone(),
            })
            .unwrap();
        assert_eq!(value["operation"]["phase"], "succeeded", "{boundary}");
        assert_eq!(value["workspace"]["checkout_observation"], "verified");
        assert_eq!(git(&f.source, &["status", "--porcelain"]), "");
        assert_eq!(git(&f.source, &["rev-parse", "HEAD"]), f.commit);
        let again = reserve(&f, &engine, "alpha", &op.id);
        assert_eq!(again.id, op.id);
    }
}

#[test]
fn ambiguous_unreceipted_directory_and_replaced_checkpoint_refuse_adoption() {
    for receipted in [false, true] {
        let f = Fixture::new();
        let engine = Arc::new(Engine::open(&f.path("state")).unwrap());
        let op = reserve(&f, &engine, "alpha", &id().unwrap());
        let (previous, _, _, _) = engine
            .begin(&op.id, &op.generation_id, false)
            .unwrap()
            .unwrap();
        let path = f.path("alpha");
        std::fs::create_dir(&path).unwrap();
        if receipted {
            let directory = storage::binding(&path).unwrap();
            engine
                .git_checkpoint(&previous, |saved| {
                    saved.checkout = directory.clone();
                    saved.git_directory = Some(directory.clone());
                })
                .unwrap();
            std::fs::rename(&path, f.path("old")).unwrap();
            std::fs::create_dir(&path).unwrap();
        }
        std::fs::write(path.join("sentinel"), "foreign").unwrap();
        assert!(
            engine
                .dispatch(Action::Recover {
                    operation: op.id.clone(),
                    generation: op.generation_id.clone(),
                    settle_compose_creation: false,
                })
                .is_err()
        );
        assert_eq!(
            std::fs::read_to_string(path.join("sentinel")).unwrap(),
            "foreign"
        );
        assert_eq!(
            engine
                .dispatch(Action::Operation { operation: op.id })
                .unwrap()["operation"]["phase"],
            "recovery_required"
        );
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "The fixture checks retry, cancellation and source deduplication against the same repository"
)]
fn pinned_revision_retries_conflicts_cancellation_and_source_deduplication() {
    let f = Fixture::new();
    let engine = Arc::new(Engine::open(&f.path("state")).unwrap());
    let op = reserve(&f, &engine, "alpha", &id().unwrap());
    git(
        &f.source,
        &["commit", "--allow-empty", "-m", "advance HEAD"],
    );
    assert_eq!(
        reserve(&f, &engine, "alpha", &op.id)
            .attach()
            .git
            .clone()
            .unwrap()
            .commit,
        f.commit
    );
    assert_eq!(
        engine
            .reserve_git(
                "changed".into(),
                &f.source,
                &f.path("alpha"),
                "alpha",
                true,
                None,
                &op.id
            )
            .unwrap_err()
            .code,
        "request_conflict"
    );
    engine.work(&op.id, &op.generation_id, false).unwrap();
    // Every workspace is created from the project's own folder; commands run
    // in a linked checkout reach it through discovery before the engine.
    let op2 = engine
        .reserve_git(
            "beta".into(),
            &f.source,
            &f.path("beta"),
            "beta",
            true,
            None,
            &id().unwrap(),
        )
        .unwrap()
        .0;
    engine.work(&op2.id, &op2.generation_id, false).unwrap();
    assert_eq!(
        engine.dispatch(Action::List { removed: false }).unwrap()["projects"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let plan = engine
        .dispatch(Action::Remove {
            workspace: "alpha".into(),
            delete_checkout: true,
            discard_changes: false,
            confirm: None,
            request_id: id().unwrap(),
        })
        .unwrap();
    assert_eq!(plan["confirmation_required"], true);
    assert_eq!(plan["targets"]["checkout"]["retained_branch"], "alpha");
    for after_effect in [false, true] {
        let name = if after_effect { "late" } else { "early" };
        let op = reserve(&f, &engine, name, &id().unwrap());
        if after_effect {
            let (previous, mut workspace, _, _) = engine
                .begin(&op.id, &op.generation_id, false)
                .unwrap()
                .unwrap();
            engine
                .prepare_git(
                    &previous,
                    &mut workspace,
                    previous.attach().git.as_ref().unwrap(),
                    false,
                )
                .unwrap();
        }
        engine
            .dispatch(Action::cancel(
                op.id.clone(),
                Some(op.generation_id.clone()),
            ))
            .unwrap();
        engine
            .work(&op.id, &op.generation_id, after_effect)
            .unwrap();
        let value = engine
            .dispatch(Action::Operation { operation: op.id })
            .unwrap();
        assert_eq!(value["operation"]["phase"], "cancelled");
        assert_eq!(f.path(name).exists(), after_effect);
        assert_eq!(value["workspace"]["git_receipt"].is_object(), after_effect);
        assert_eq!(value["workspace"]["state"], "stopped");
        if !after_effect {
            assert_eq!(value["workspace"]["checkout_observation"], "not_created");
            let shown = engine
                .dispatch(Action::Status {
                    workspace: name.into(),
                })
                .unwrap();
            assert_eq!(shown["preparation"]["outcome"], "blocked", "{shown}");
            let actions: Vec<_> = shown["preparation"]["next_actions"]
                .as_array()
                .unwrap()
                .iter()
                .map(|item| item["tool"].as_str().unwrap())
                .collect();
            assert_eq!(actions, ["operation_show", "workspace_remove"]);
            let selection = PreparationRequest {
                operation: value["operation"]["id"].as_str().unwrap().into(),
                generation: op.generation_id,
                from: None,
                repo_from: Vec::new(),
            };
            let request_id = crate::checkout::preparation::request_id(&selection).unwrap();
            let error = engine
                .dispatch(Action::Prepare {
                    workspace: name.into(),
                    selection,
                    request_id: request_id.clone(),
                })
                .unwrap_err();
            assert_eq!(error.code, "preparation_cancelled");
            assert!(
                crate::workspaces::engine::lock(&engine.store)
                    .unwrap()
                    .state
                    .requested_operation(&request_id)
                    .is_none()
            );
            assert!(!f.path(name).exists());
        }
    }
}

#[test]
fn actual_git_failure_retains_directory_checkpoint_and_recovery_retries_safely() {
    let f = Fixture::new();
    let root = f.path("state");
    let engine = Arc::new(Engine::open(&root).unwrap());
    git(&f.source, &["branch", "alpha"]);
    let op = engine
        .reserve_git(
            "alpha".into(),
            &f.source,
            &f.path("alpha"),
            "alpha",
            false,
            None,
            &id().unwrap(),
        )
        .unwrap()
        .0;
    let intent = op.attach().git.as_ref().unwrap();
    let blocker = intent.common.path.join("worktrees");
    std::fs::write(&blocker, "owned fixture blocker").unwrap();
    let index = std::fs::read(f.source.join(".git/index")).unwrap();
    assert_eq!(
        engine
            .dispatch(Action::Recover {
                operation: op.id.clone(),
                generation: op.generation_id.clone(),
                settle_compose_creation: false,
            })
            .unwrap_err()
            .code,
        "git_failed"
    );
    let pending = engine
        .dispatch(Action::Operation {
            operation: op.id.clone(),
        })
        .unwrap();
    assert_eq!(pending["operation"]["phase"], "recovery_required");
    assert!(pending["workspace"]["git_directory"].is_object());
    assert!(pending["workspace"]["git_receipt"].is_null());
    assert_eq!(std::fs::read(f.source.join(".git/index")).unwrap(), index);
    crate::workspaces::engine::release(engine);
    std::fs::remove_file(&blocker).unwrap();
    let engine = Arc::new(Engine::open(&root).unwrap());
    engine
        .dispatch(Action::Recover {
            operation: op.id.clone(),
            generation: op.generation_id.clone(),
            settle_compose_creation: false,
        })
        .unwrap();
    let saved = engine
        .dispatch(Action::Operation {
            operation: op.id.clone(),
        })
        .unwrap();
    assert_eq!(saved["operation"]["phase"], "succeeded");
    assert_eq!(
        saved["workspace"]["git_directory"],
        pending["workspace"]["git_directory"]
    );
    assert_eq!(std::fs::read(f.source.join(".git/index")).unwrap(), index);
    let mut stale = op;
    stale.generation_id = id().unwrap();
    assert_eq!(
        engine.git_checkpoint(&stale, |_| {}).unwrap_err().code,
        "stale_generation"
    );
}

#[test]
fn git_failure_after_new_branch_creation_preserves_branch_and_refuses_guessing_ownership() {
    let f = Fixture::new();
    let engine = Arc::new(Engine::open(&f.path("state")).unwrap());
    let op = reserve(&f, &engine, "alpha", &id().unwrap());
    let blocker = op
        .attach()
        .git
        .as_ref()
        .unwrap()
        .common
        .path
        .join("worktrees");
    std::fs::write(&blocker, "owned fixture blocker").unwrap();
    let recover = || Action::Recover {
        operation: op.id.clone(),
        generation: op.generation_id.clone(),
        settle_compose_creation: false,
    };
    assert_eq!(engine.dispatch(recover()).unwrap_err().code, "git_failed");
    std::fs::remove_file(blocker).unwrap();
    assert_eq!(engine.dispatch(recover()).unwrap_err().code, "git_branch");
    assert_eq!(git(&f.source, &["rev-parse", "refs/heads/alpha"]), f.commit);
    assert_eq!(git(&f.source, &["status", "--porcelain"]), "");
    assert_eq!(std::fs::read_dir(f.path("alpha")).unwrap().count(), 0);
}

#[test]
fn an_explicit_destination_does_not_bypass_a_directory_recipe() {
    use clap::Parser;
    let f = Fixture::new();
    std::fs::write(
        f.source.join("hub.yml"),
        "version: 2\ncheckout:\n  provider: directory\n",
    )
    .unwrap();
    let state = f.source.join(crate::workspaces::project::STATE);
    let destination = f.path("review");
    let cli = crate::interface::cli::Cli::try_parse_from([
        "hub",
        "--project",
        f.source.to_str().unwrap(),
        "workspace",
        "create",
        "review",
        "--path",
        destination.to_str().unwrap(),
    ])
    .unwrap();
    let error = crate::workspaces::command(&cli, &mut |_| {}).unwrap_err();
    assert_eq!(error.code, "creation_arguments");
    assert!(!destination.exists());
    assert!(
        !state.exists(),
        "a refused creation writes no project state"
    );
    assert!(crate::workspaces::default_checkout(&f.source, None, "review", Some("git")).is_ok());
}

#[test]
fn creation_reads_the_grouped_or_selected_configuration() {
    let f = Fixture::new();
    std::fs::create_dir(f.source.join(".config")).unwrap();
    std::fs::write(
        f.source.join(".config/hub.yml"),
        "version: 2\ncheckout:\n  provider: directory\n",
    )
    .unwrap();
    let error = crate::workspaces::default_checkout(&f.source, None, "review", None).unwrap_err();
    assert_eq!(error.code, "creation_arguments", "{}", error.message);
    // An explicit file replaces the default location, and a missing one
    // refuses instead of falling back to it.
    let selected = f.path("selected.yml");
    std::fs::write(&selected, "version: 2\ncheckout:\n  provider: git\n").unwrap();
    assert!(
        crate::workspaces::default_checkout(&f.source, Some(&selected), "review", None).is_ok()
    );
    let missing = f.path("missing.yml");
    let error =
        crate::workspaces::default_checkout(&f.source, Some(&missing), "review", None).unwrap_err();
    assert_eq!(error.code, "runtime_configuration", "{}", error.message);
}
