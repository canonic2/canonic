//! Workspace coordination: Hub workspace ownership and recovery through an external CLI fixture; no Gate crate.
use super::*;
use crate::checkout::gate;
use crate::interface::cli::Cli;
use crate::workspaces::model::{Action, CleanupSelection, id};
use canonic_hub_checkout::test_support::{Fixture as GitFixture, git};
use clap::Parser;
use serde_json::{Value, json};
use std::{
    fs,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

struct Fixture {
    git: GitFixture,
    source: PathBuf,
    profile: PathBuf,
    target: PathBuf,
    executable: PathBuf,
    previous: Option<PathBuf>,
}

impl Fixture {
    fn new() -> Self {
        use std::os::unix::fs::PermissionsExt;
        let git = GitFixture::new();
        let source = git
            .path("gate main worktree")
            .canonicalize()
            .unwrap_or_else(|_| git.path("gate main worktree"));
        fs::create_dir(&source).unwrap();
        let source = source.canonicalize().unwrap();
        fs::create_dir(source.join(".gate")).unwrap();
        fs::write(
            source.join("gate.yml"),
            "version: 2\nrepositories:\n  a:\n    exclude: []\n",
        )
        .unwrap();
        fs::write(source.join("hub.yml"), "version: 2\ncheckout:\n  provider: gate\n  copy:\n    .env: true\nservices: {}\ncommands: {}\n").unwrap();
        fs::write(source.join("tracked"), "source work\n").unwrap();
        fs::write(source.join(".env"), "LOCAL=fixture\n").unwrap();
        let bin = git.path("bin");
        fs::create_dir(&bin).unwrap();
        let executable = bin.join("gate");
        fs::write(
            &executable,
            include_bytes!("../../../tests/fixtures/gate_cli.py"),
        )
        .unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(
            executable.with_extension("json"),
            serde_json::to_vec(&json!({"source":source,"git_source":git.source})).unwrap(),
        )
        .unwrap();
        let previous = gate::test_executable(Some(executable.clone()));
        Self {
            profile: git.path("profile"),
            target: git.path("review"),
            git,
            source,
            executable,
            previous,
        }
    }
    fn state(&self, edit: impl FnOnce(&mut Value)) {
        let path = self.executable.with_extension("json");
        let mut state: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        edit(&mut state);
        fs::write(path, serde_json::to_vec(&state).unwrap()).unwrap();
    }
    fn calls(&self) -> Vec<Value> {
        fs::read_to_string(self.executable.with_extension("jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
    fn rename_repository(&self) -> PathBuf {
        let renamed = self.git.path("renamed Git source");
        fs::rename(&self.git.source, &renamed).unwrap();
        let entry = self.executable.parent().unwrap().join("entries/review");
        git(&renamed, &["worktree", "repair", entry.to_str().unwrap()]);
        self.state(|state| {
            state["git_source"] = json!(renamed);
            let report = &mut state["worktree"];
            let mut details = report["repository_details"]
                .as_object_mut()
                .unwrap()
                .remove("a")
                .unwrap();
            details["source_entry"] = json!(renamed);
            report["repositories"] = json!(["renamed"]);
            report["repository_details"]["renamed"] = details;
        });
        renamed
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        gate::test_executable(self.previous.take());
    }
}

/// Waits until no cleanup worker holds the engine.
fn idle(engine: &Arc<Engine>) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while Arc::strong_count(engine) > 1 {
        assert!(Instant::now() < deadline, "cleanup worker did not exit");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn settle(engine: &Arc<Engine>, operation: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let result = engine.operation(operation).unwrap();
        if !matches!(
            result["operation"]["phase"].as_str(),
            Some("accepted" | "effect_pending")
        ) {
            idle(engine);
            // The worker may have forgotten the record since.
            return engine.operation(operation).unwrap();
        }
        assert!(Instant::now() < deadline, "cleanup did not settle");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn workspace_base_gate_uses_public_entries_and_replays_pins_without_network() {
    let f = Fixture::new();
    let remote = f.git.path("remote.git");
    git(
        &f.git.source,
        &["clone", "--bare", ".", remote.to_str().unwrap()],
    );
    git(
        &f.git.source,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    let engine = Engine::open(&f.profile).unwrap();
    let request = id().unwrap();
    let inputs = crate::checkout::base::Request {
        caller: f.source.clone(),
        ..Default::default()
    };
    let create = || {
        engine.reserve_gate_selected(
            "review".into(),
            &f.source,
            &f.target,
            "review",
            &[],
            &request,
            None,
            Vec::new(),
            Some(&inputs),
        )
    };
    let (op, fresh) = create().unwrap();
    assert!(fresh);
    assert_eq!(
        op.attach().gate.as_ref().unwrap().repo_from["a"],
        f.git.commit
    );
    assert_eq!(
        op.attach().selection.as_ref().unwrap().bases["a"].freshness,
        "fetched"
    );
    std::fs::rename(remote, f.git.path("offline.git")).unwrap();
    let calls = f.calls().len();
    assert_eq!(create().unwrap(), (op, false));
    assert_eq!(f.calls().len(), calls);
}

#[test]
fn workspace_base_gate_requires_public_entries_before_fetch() {
    let f = Fixture::new();
    f.state(|s| s["status_override"] = json!({"repositories":[{"repo":"a"}]}));
    let engine = Engine::open(&f.profile).unwrap();
    let error = engine
        .reserve_gate_selected(
            "review".into(),
            &f.source,
            &f.target,
            "review",
            &[],
            &id().unwrap(),
            None,
            Vec::new(),
            Some(&crate::checkout::base::Request {
                caller: f.source.clone(),
                ..Default::default()
            }),
        )
        .unwrap_err();
    assert_eq!(error.code, "gate_capability");
    assert!(!f.target.exists());
}

#[test]
fn workspace_base_legacy_gate_request_replays_without_fetch_and_rejects_new_choices() {
    let f = Fixture::new();
    let engine = Engine::open(&f.profile).unwrap();
    let request = id().unwrap();
    let (original, _) = engine
        .reserve_gate_with_content(
            "review".into(),
            &f.source,
            &f.target,
            "review",
            &[],
            &request,
            None,
            Vec::new(),
        )
        .unwrap();
    let calls = f.calls().len();
    let selected = |inputs| {
        engine.reserve_gate_selected(
            "review".into(),
            &f.source,
            &f.target,
            "review",
            &[],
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
    assert_eq!(selected(inputs.clone()).unwrap(), (original, false));
    assert_eq!(f.calls().len(), calls);
    assert_eq!(
        selected(crate::checkout::base::Request {
            no_fetch: true,
            ..inputs
        })
        .unwrap_err()
        .code,
        "request_conflict"
    );
}

#[test]
fn workspace_base_gate_preparation_compares_requested_selectors_instead_of_pins() {
    use crate::workspaces::model::PreparationRequest;
    let f = Fixture::new();
    let engine = Arc::new(Engine::open(&f.profile).unwrap());
    let (op, _) = engine
        .reserve_gate_selected(
            "review".into(),
            &f.source,
            &f.target,
            "review",
            &["a=HEAD".into()],
            &id().unwrap(),
            None,
            Vec::new(),
            Some(&crate::checkout::base::Request {
                caller: f.source.clone(),
                no_fetch: true,
                ..Default::default()
            }),
        )
        .unwrap();
    engine
        .record_failure(
            &op.id,
            &op.generation_id,
            &Error::new("gate_blocked", "fixture refused before publication"),
        )
        .unwrap();
    let mut selection = PreparationRequest {
        operation: op.id.clone(),
        generation: op.generation_id.clone(),
        from: None,
        repo_from: vec!["a=HEAD".into()],
    };
    let calls = f.calls().len();
    let same = engine
        .dispatch(Action::Prepare {
            workspace: op.workspace_id.clone(),
            selection: selection.clone(),
            request_id: id().unwrap(),
        })
        .unwrap_err();
    assert_eq!(same.code, "preparation_arguments");
    assert!(same.message.contains("unchanged"));
    assert_eq!(f.calls().len(), calls);
    selection.repo_from = vec![format!("a={}", f.git.commit)];
    let request = id().unwrap();
    engine
        .dispatch(Action::Prepare {
            workspace: op.workspace_id.clone(),
            selection,
            request_id: request.clone(),
        })
        .unwrap();
    let ready = settle(&engine, &request);
    assert_eq!(ready["preparation"]["outcome"], "ready", "{ready}");
    let store = lock(&engine.store).unwrap();
    assert_eq!(
        store.state.operations[&request]
            .attach()
            .selection
            .as_ref()
            .unwrap()
            .requested_revisions["a"],
        f.git.commit
    );
}

#[test]
fn workspace_base_gate_checks_bound_remotes_before_network_and_allows_explicit_cache() {
    let f = Fixture::new();
    git(
        &f.git.source,
        &[
            "remote",
            "add",
            "origin",
            f.git.path("unavailable.git").to_str().unwrap(),
        ],
    );
    f.state(|s| s["remote_refuse"] = json!(true));
    let engine = Engine::open(&f.profile).unwrap();
    let inputs = crate::checkout::base::Request {
        caller: f.source.clone(),
        base: crate::features::configuration::model::Base {
            branch: Some("main".into()),
            ..Default::default()
        },
        ..Default::default()
    };
    let error = engine
        .reserve_gate_selected(
            "review".into(),
            &f.source,
            &f.target,
            "review",
            &[],
            &id().unwrap(),
            None,
            Vec::new(),
            Some(&inputs),
        )
        .unwrap_err();
    assert_eq!(
        error.code, "gate_refused",
        "Gate's binding refusal must precede Git's unavailable-remote error"
    );
    assert!(!f.target.exists());
    let calls = f
        .calls()
        .iter()
        .filter(|call| call["args"].to_string().contains("remote"))
        .count();
    git(
        &f.git.source,
        &["update-ref", "refs/remotes/origin/main", &f.git.commit],
    );
    let (cached, _) = engine
        .reserve_gate_selected(
            "cached".into(),
            &f.source,
            &f.git.path("cached"),
            "cached",
            &[],
            &id().unwrap(),
            None,
            Vec::new(),
            Some(&crate::checkout::base::Request {
                no_fetch: true,
                ..inputs
            }),
        )
        .unwrap();
    assert_eq!(
        cached.attach().selection.as_ref().unwrap().bases["a"].freshness,
        "cached"
    );
    assert_eq!(
        f.calls()
            .iter()
            .filter(|call| call["args"].to_string().contains("remote"))
            .count(),
        calls
    );
}

#[test]
fn workspace_base_gate_never_ignores_an_explicit_revision_for_an_existing_branch() {
    let f = Fixture::new();
    git(&f.git.source, &["branch", "review"]);
    std::fs::write(f.git.source.join("tracked"), "new source head").unwrap();
    git(&f.git.source, &["commit", "-am", "advanced source"]);
    let engine = Engine::open(&f.profile).unwrap();
    let error = engine
        .reserve_gate_selected(
            "review".into(),
            &f.source,
            &f.target,
            "review",
            &["a=HEAD".into()],
            &id().unwrap(),
            None,
            Vec::new(),
            Some(&crate::checkout::base::Request {
                caller: f.source.clone(),
                ..Default::default()
            }),
        )
        .unwrap_err();
    assert_eq!(error.code, "gate_branch");
    assert!(!f.target.exists());
    assert_eq!(git(&f.git.source, &["rev-parse", "review"]), f.git.commit);
}

#[test]
fn workspace_base_gate_layers_repository_specific_remote_and_branch_defaults() {
    let f = Fixture::new();
    let peer = GitFixture::new();
    git(&peer.source, &["checkout", "-b", "integration"]);
    std::fs::write(peer.source.join("tracked"), "peer integration").unwrap();
    git(&peer.source, &["commit", "-am", "integration"]);
    let peer_commit = git(&peer.source, &["rev-parse", "HEAD"]);
    for (source, remote, name) in [
        (&f.git.source, f.git.path("origin.git"), "origin"),
        (&peer.source, peer.path("upstream.git"), "upstream"),
    ] {
        git(source, &["clone", "--bare", ".", remote.to_str().unwrap()]);
        git(source, &["remote", "add", name, remote.to_str().unwrap()]);
    }
    f.state(|s| s["status_override"] = json!({"entries_only":true,"repositories":[{"repo":"a","git_entry":f.git.source},{"repo":"b","git_entry":peer.source}]}));
    let engine = Engine::open(&f.profile).unwrap();
    let (op, _) = engine
        .reserve_gate_selected(
            "review".into(),
            &f.source,
            &f.target,
            "review",
            &[],
            &id().unwrap(),
            None,
            Vec::new(),
            Some(&crate::checkout::base::Request {
                caller: f.source.clone(),
                base: crate::features::configuration::model::Base {
                    remote: Some("origin".into()),
                    branch: Some("main".into()),
                },
                bases: [(
                    "b".into(),
                    crate::features::configuration::model::Base {
                        remote: Some("upstream".into()),
                        branch: Some("integration".into()),
                    },
                )]
                .into(),
                ..Default::default()
            }),
        )
        .unwrap();
    let bases = &op.attach().selection.as_ref().unwrap().bases;
    assert_eq!(bases["a"].commit, f.git.commit);
    assert_eq!(bases["b"].commit, peer_commit);
    assert_eq!(bases["b"].reference, "refs/remotes/upstream/integration");
}

#[test]
fn main_gate_checkout_attaches_and_uses_public_repository_entries() {
    let f = Fixture::new();
    let intent = gate::attach_intent(&f.source).unwrap();
    let receipt = gate::prepare(&intent).unwrap();
    assert_eq!(receipt.location.path, f.source);
    assert_eq!(receipt.source, f.source);
    assert_eq!(receipt.repositories, ["a"]);
    assert!(intent.branch.is_none());
    gate::inspect_runtime(&intent, &receipt).unwrap();
    assert_eq!(
        gate::git_entries(&receipt).unwrap(),
        [f.git.source.canonicalize().unwrap()]
    );
    assert_eq!(
        gate::removal_plan(&intent, &receipt, &[], false)
            .err()
            .unwrap()
            .code,
        "checkout_borrowed"
    );

    f.state(|state| state["source"] = json!(f.target));
    assert_eq!(
        gate::inspect_runtime(&intent, &receipt).unwrap_err().code,
        "gate_changed"
    );
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "One lifecycle follows successive provider failures and readiness while proving the same task and attempt history survive"
)]
fn blocked_preparation_keeps_the_task_and_surfaces_a_second_failure_before_readiness() {
    use crate::checkout::preparation::{pin, request_id};
    use crate::workspaces::model::PreparationRequest;
    let f = Fixture::new();
    f.state(|state| state["require_selection"] = json!(true));
    let engine = Arc::new(Engine::open(&f.profile).unwrap());
    let (op, _) = engine
        .reserve_gate_with_content(
            "review".into(),
            &f.source,
            &f.target,
            "review",
            &[],
            &id().unwrap(),
            Some(crate::features::task::initial::Initial {
                goal: Some("Keep this task".into()),
                ..Default::default()
            }),
            Vec::new(),
        )
        .unwrap();
    let failure = engine.work(&op.id, &op.generation_id, false).unwrap_err();
    engine
        .record_failure(&op.id, &op.generation_id, &failure)
        .unwrap();
    let first = engine.operation(&op.id).unwrap();
    assert_eq!(first["preparation"]["outcome"], "blocked");
    assert!(first["workspace"].get("recovery_command").is_none());
    assert!(
        first["preparation"]["next_actions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|action| action["tool"] == "workspace_prepare")
    );
    let (workspace, operation, generation) = pin(&f.profile, "review".into(), None, None).unwrap();
    let plain = PreparationRequest {
        operation,
        generation,
        from: None,
        repo_from: Vec::new(),
    };
    let request = request_id(&plain).unwrap();
    let refused = engine
        .dispatch(Action::Prepare {
            workspace: workspace.clone(),
            selection: plain,
            request_id: request.clone(),
        })
        .unwrap_err();
    assert_eq!(refused.code, "preparation_selection_required");
    assert_eq!(
        refused.context["blocker"]["context"]["category"],
        "remote_branch_unselected"
    );
    assert!(
        refused.context["next_actions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|action| action["actor"] == "user_choice"
                && action["arguments"]["repo_from"]["a"] == "origin/review")
    );
    assert!(
        lock(&engine.store)
            .unwrap()
            .state
            .requested_operation(&request)
            .is_none()
    );
    assert!(!f.target.exists());
    let selection = PreparationRequest {
        operation: op.id.clone(),
        generation: op.generation_id.clone(),
        from: None,
        repo_from: vec!["a=policy-block".into()],
    };
    let request = id().unwrap();
    engine
        .dispatch(Action::Prepare {
            workspace: op.workspace_id.clone(),
            selection: selection.clone(),
            request_id: request.clone(),
        })
        .unwrap();
    let second = settle(&engine, &request);
    assert_eq!(second["workspace"]["id"], op.workspace_id);
    assert_eq!(second["preparation"]["outcome"], "blocked");
    assert!(second["workspace"].get("recovery_command").is_none());
    assert_eq!(
        second["preparation"]["blocker"]["context"]["category"],
        "worktree_repository_set_mismatch"
    );
    assert_eq!(
        engine.operation(&op.id).unwrap()["preparation"]["outcome"],
        "blocked"
    );
    assert!(
        engine
            .dispatch(Action::Recover {
                operation: op.id.clone(),
                generation: op.generation_id.clone(),
                settle_compose_creation: false
            })
            .is_err()
    );
    assert_eq!(
        engine
            .record_failure(&op.id, &op.generation_id, &failure)
            .unwrap_err()
            .code,
        "stale_operation"
    );
    assert_eq!(
        engine
            .dispatch(Action::Prepare {
                workspace: op.workspace_id.clone(),
                selection: selection.clone(),
                request_id: request.clone()
            })
            .unwrap()["operation"]["id"],
        request
    );
    let (_, operation, generation) = pin(&f.profile, Some(&workspace), None, None).unwrap();
    assert_eq!(operation, request);
    assert_ne!(generation, op.generation_id);
    let next = PreparationRequest {
        operation,
        generation,
        from: None,
        repo_from: vec!["a=HEAD".into()],
    };
    let final_id = request_id(&next).unwrap();
    engine
        .dispatch(Action::Prepare {
            workspace: op.workspace_id.clone(),
            selection: next,
            request_id: final_id.clone(),
        })
        .unwrap();
    let ready = settle(&engine, &final_id);
    assert_eq!(ready["preparation"]["outcome"], "ready");
    assert_eq!(ready["workspace"]["id"], op.workspace_id);
    // Preparing a ready workspace again reports it, and only a different
    // revision is refused.
    let (_, operation, generation) = pin(&f.profile, Some(&workspace), None, None).unwrap();
    let again = |repo_from: Vec<String>| {
        engine.dispatch(Action::Prepare {
            workspace: op.workspace_id.clone(),
            selection: PreparationRequest {
                operation: operation.clone(),
                generation: generation.clone(),
                from: None,
                repo_from,
            },
            request_id: id().unwrap(),
        })
    };
    let repeated = again(Vec::new()).unwrap();
    assert_eq!(repeated["operation"]["id"], final_id);
    assert_eq!(repeated["preparation"]["outcome"], "ready");
    assert_eq!(
        again(vec!["a=origin/review".into()]).unwrap_err().code,
        "preparation_ready"
    );
    assert_eq!(
        ready["workspace"]["work"]["revision"],
        first["workspace"]["work"]["revision"]
    );
    let store = lock(&engine.store).unwrap();
    let document = crate::features::task::storage::load(
        &store.root,
        &store.state,
        &store.state.workspaces[&op.workspace_id],
    )
    .unwrap();
    assert!(
        serde_json::to_string(&document)
            .unwrap()
            .contains("Keep this task")
    );
}

#[test]
fn conflicting_commits_ask_for_new_ones_without_gate_recovery_or_a_plain_retry() {
    use crate::checkout::preparation::request_id;
    use crate::workspaces::model::PreparationRequest;
    let f = Fixture::new();
    let engine = Arc::new(Engine::open(&f.profile).unwrap());
    let (op, _) = engine
        .reserve_gate_with_content(
            "review".into(),
            &f.source,
            &f.target,
            "review",
            &["a=conflict".into()],
            &id().unwrap(),
            None,
            Vec::new(),
        )
        .unwrap();
    let failure = engine.work(&op.id, &op.generation_id, false).unwrap_err();
    engine
        .record_failure(&op.id, &op.generation_id, &failure)
        .unwrap();
    let view = engine.operation(&op.id).unwrap();
    let preparation = &view["preparation"];
    let blocker = &preparation["blocker"];
    assert_eq!(blocker["message"], "worktree overlap differs");
    assert!(blocker["required_choice"].is_string(), "{blocker}");
    assert!(!view.to_string().contains("worktree_list"), "{view}");
    let prepare: Vec<_> = preparation["next_actions"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|action| action["tool"] == "workspace_prepare")
        .collect();
    assert_eq!(prepare.len(), 1, "{preparation}");
    assert_eq!(prepare[0]["actor"], "user_choice");
    assert!(
        prepare[0]["prerequisites"]
            .as_str()
            .unwrap()
            .contains("repo_from")
    );
    let prepare = |repo_from: Vec<String>| {
        let selection = PreparationRequest {
            operation: op.id.clone(),
            generation: op.generation_id.clone(),
            from: None,
            repo_from,
        };
        let request = request_id(&selection).unwrap();
        engine
            .dispatch(Action::Prepare {
                workspace: op.workspace_id.clone(),
                selection,
                request_id: request.clone(),
            })
            .map(|_| request)
    };
    assert_eq!(
        prepare(Vec::new()).unwrap_err().code,
        "preparation_selection_required"
    );
    let request = prepare(vec!["a=HEAD".into()]).unwrap();
    assert_eq!(settle(&engine, &request)["preparation"]["outcome"], "ready");
}

#[test]
fn removing_a_refused_preparation_abandons_it_and_frees_its_name_and_destination() {
    for forget in [false, true] {
        let f = Fixture::new();
        f.state(|state| state["require_selection"] = json!(true));
        let engine = Arc::new(Engine::open(&f.profile).unwrap());
        let reserve = || {
            engine.reserve_gate(
                "review".into(),
                &f.source,
                &f.target,
                "review",
                &id().unwrap(),
            )
        };
        let (op, _) = reserve().unwrap();
        let failure = engine.work(&op.id, &op.generation_id, false).unwrap_err();
        engine
            .record_failure(&op.id, &op.generation_id, &failure)
            .unwrap();
        let refused = engine.operation(&op.id).unwrap();
        assert_eq!(refused["preparation"]["outcome"], "blocked");
        assert_eq!(refused["workspace"]["checkout_observation"], "not_created");
        // Its reserved destination names the removal that abandons it.
        let reserved = engine
            .reserve_gate(
                "other".into(),
                &f.source,
                &f.target,
                "other",
                &id().unwrap(),
            )
            .unwrap_err();
        assert_eq!(reserved.code, "checkout_bound");
        assert!(
            reserved
                .message
                .contains(&format!("workspace remove -w {}", op.workspace_id)),
            "{reserved:?}"
        );
        // Keeping every resource cannot abandon it; the refusal names the removal that can.
        let kept = engine
            .dispatch(Action::Remove {
                workspace: "review".into(),
                delete_checkout: false,
                discard_changes: false,
                confirm: None,
                request_id: id().unwrap(),
            })
            .unwrap_err();
        assert_eq!(kept.code, "recovery_required");
        let routes = kept.context["next_actions"].as_array().unwrap();
        assert!(
            routes
                .iter()
                .any(|action| action["tool"] == "workspace_remove"
                    && action["arguments"]["workspace"] == op.workspace_id
                    && action["arguments"].get("keep").is_none()
                    && action["confirmation_required"] == true),
            "{routes:?}"
        );
        let removed = confirmed_cleanup(
            &engine,
            "review",
            CleanupSelection {
                discard_changes: false,
                worktree: true,
                branches: true,
                data: true,
                history: forget,
            },
        );
        assert_eq!(removed["operation"]["phase"], "succeeded", "{removed}");
        assert!(removed["operation"]["detail"].is_null(), "{removed}");
        assert!(!f.target.exists());
        // The manager forgets the record itself after a clean removal.
        assert_eq!(
            removed["forgotten"]["forgotten"] == true,
            forget,
            "{removed}"
        );
        // The name and destination are free for a new workspace.
        f.state(|state| state["require_selection"] = json!(false));
        let (again, _) = reserve().unwrap();
        assert_ne!(again.workspace_id, op.workspace_id);
        engine.work(&again.id, &again.generation_id, false).unwrap();
        assert!(f.target.exists());
        // A ready workspace's destination is in use, not a preparation to abandon.
        let taken = engine
            .reserve_gate(
                "other".into(),
                &f.source,
                &f.target,
                "other",
                &id().unwrap(),
            )
            .unwrap_err();
        assert_eq!(taken.code, "checkout_bound");
        assert!(!taken.message.contains("workspace remove"), "{taken:?}");
        assert_eq!(
            fs::read_to_string(f.source.join("tracked")).unwrap(),
            "source work\n"
        );
    }
}

#[test]
fn blocked_preparation_refuses_unknown_or_partial_effects_and_stale_selections() {
    use crate::workspaces::model::PreparationRequest;
    let f = Fixture::new();
    let engine = Arc::new(Engine::open(&f.profile).unwrap());
    let (op, _) = engine
        .reserve_gate(
            "review".into(),
            &f.source,
            &f.target,
            "review",
            &id().unwrap(),
        )
        .unwrap();
    engine
        .record_failure(
            &op.id,
            &op.generation_id,
            &Error::new("interrupted", "effect unknown"),
        )
        .unwrap();
    let selection = PreparationRequest {
        operation: op.id.clone(),
        generation: op.generation_id.clone(),
        from: None,
        repo_from: vec!["a=HEAD".into()],
    };
    let prepare = |request: String, selection: PreparationRequest| {
        engine.dispatch(Action::Prepare {
            workspace: op.workspace_id.clone(),
            selection,
            request_id: request,
        })
    };
    f.state(|state| state["no_preparation_support"] = json!(true));
    assert_eq!(
        prepare(id().unwrap(), selection.clone()).unwrap_err().code,
        "gate_capability"
    );
    f.state(|state| {
        state["no_preparation_support"] = json!(false);
        state["preparation_observation"] = json!("unknown");
    });
    assert_eq!(
        prepare(id().unwrap(), selection.clone()).unwrap_err().code,
        "gate_capability"
    );
    f.state(|state| {
        state["preparation_observation"] = json!("verified");
        state["worktrees_override"] =
            json!([{"location":f.target,"preparation":{"state":"retained"}}]);
    });
    assert_eq!(
        prepare(id().unwrap(), selection.clone()).unwrap_err().code,
        "preparation_blocked"
    );
    f.state(|state| {
        state.as_object_mut().unwrap().remove("worktrees_override");
    });
    fs::create_dir(&f.target).unwrap();
    fs::write(f.target.join("keep"), "user work").unwrap();
    assert_eq!(
        prepare(id().unwrap(), selection.clone()).unwrap_err().code,
        "checkout_exists"
    );
    assert_eq!(
        fs::read_to_string(f.target.join("keep")).unwrap(),
        "user work"
    );
    fs::remove_file(f.target.join("keep")).unwrap();
    fs::remove_dir(&f.target).unwrap();
    let request = id().unwrap();
    prepare(request.clone(), selection.clone()).unwrap();
    assert_eq!(
        prepare(id().unwrap(), selection.clone()).unwrap_err().code,
        "stale_operation"
    );
    let mut different = selection;
    different.repo_from = vec!["a=other".into()];
    assert_eq!(
        prepare(request.clone(), different).unwrap_err().code,
        "request_conflict"
    );
    let ready = settle(&engine, &request);
    assert_eq!(ready["preparation"]["outcome"], "ready");
    let offline = crate::workspaces::inspection::inspect(
        &f.profile,
        &Action::Operation { operation: request },
    )
    .unwrap();
    assert_eq!(offline["preparation"]["outcome"], "unknown");
}

#[test]
fn gate_discard_requires_public_support_and_replays_the_confirmed_selection() {
    let f = Fixture::new();
    let engine = Arc::new(Engine::open(&f.profile).unwrap());
    let (operation, _) = engine
        .reserve_gate_with_content(
            "review".into(),
            &f.source,
            &f.target,
            "review",
            &[],
            &id().unwrap(),
            None,
            Vec::new(),
        )
        .unwrap();
    engine
        .work(&operation.id, &operation.generation_id, false)
        .unwrap();
    fs::write(f.target.join("draft.txt"), "uncommitted\n").unwrap();
    let selection = CleanupSelection {
        worktree: true,
        discard_changes: true,
        ..Default::default()
    };
    let clean = |confirm: Option<String>| {
        engine.dispatch(Action::Cleanup {
            workspace: operation.workspace_id.clone(),
            selection: selection.clone(),
            confirm,
            request_id: id().unwrap(),
        })
    };
    f.state(|state| state["no_discard_support"] = json!(true));
    assert_eq!(clean(None).unwrap_err().code, "gate_capability");
    assert!(f.target.join("draft.txt").exists());
    f.state(|state| {
        state["no_discard_support"] = json!(false);
        state["discard_changes_override"] = json!({});
    });
    assert_eq!(clean(None).unwrap_err().code, "gate_protocol");
    f.state(|state| {
        state
            .as_object_mut()
            .unwrap()
            .remove("discard_changes_override");
    });
    let preview = clean(None).unwrap();
    assert_eq!(preview["targets"]["checkout"]["discard_changes"], true);
    f.state(|state| state["discard_revision"] = json!(1));
    assert_eq!(
        clean(Some(preview["digest"].as_str().unwrap().into()))
            .unwrap_err()
            .code,
        "inventory_changed"
    );
    let preview = clean(None).unwrap();
    let result = clean(Some(preview["digest"].as_str().unwrap().into())).unwrap();
    let done = settle(&engine, result["operation"]["id"].as_str().unwrap());
    assert_eq!(done["operation"]["phase"], "succeeded", "{done}");
    assert!(!f.target.exists());
    let calls = f.calls();
    for call in calls
        .iter()
        .filter(|call| call["args"][1] == "worktree" && call["args"][2] == "remove")
    {
        assert!(
            call["args"]
                .as_array()
                .unwrap()
                .iter()
                .any(|arg| arg == "--discard-changes")
        );
    }
    assert_eq!(
        fs::read_to_string(f.source.join("tracked")).unwrap(),
        "source work\n"
    );
}

/// Makes the fixture refuse `calls` removals (`preview`, `confirm` or `all`) as
/// Gate does while another writer holds the source, until the file is deleted.
fn hold_source(f: &Fixture, calls: &str) -> PathBuf {
    let busy = f.executable.with_extension("busy");
    fs::write(&busy, calls).unwrap();
    busy
}

fn removals(f: &Fixture, confirmed: bool) -> usize {
    f.calls()
        .iter()
        .filter(|call| {
            let args = call["args"].as_array().unwrap();
            args.contains(&json!("remove")) && args.contains(&json!("--confirm")) == confirmed
        })
        .count()
}

#[test]
fn a_busy_gate_confirmation_preserves_the_workspace_for_a_fresh_removal() {
    let f = Fixture::new();
    let engine = Arc::new(Engine::open(&f.profile).unwrap());
    let (operation, _) = engine
        .reserve_gate(
            "review".into(),
            &f.source,
            &f.target,
            "review",
            &id().unwrap(),
        )
        .unwrap();
    engine
        .work(&operation.id, &operation.generation_id, false)
        .unwrap();
    let clean = |confirm: Option<String>| {
        engine
            .dispatch(Action::Cleanup {
                workspace: operation.workspace_id.clone(),
                selection: CleanupSelection {
                    worktree: true,
                    ..Default::default()
                },
                confirm,
                request_id: id().unwrap(),
            })
            .unwrap()
    };
    let digest = clean(None)["digest"].as_str().unwrap().to_owned();

    let busy = hold_source(&f, "confirm");
    let started = clean(Some(digest));
    let done = settle(&engine, started["operation"]["id"].as_str().unwrap());
    assert_eq!(done["operation"]["phase"], "failed", "{done}");
    assert_eq!(done["operation"]["detail"], "gate_source_busy", "{done}");
    assert_eq!(removals(&f, true), 1);
    assert!(f.target.exists());

    fs::remove_file(busy).unwrap();
    let fresh = clean(None);
    *engine.crash.lock().unwrap() = Some("remove_after_checkout".into());
    let started = clean(Some(fresh["digest"].as_str().unwrap().into()));
    let operation = started["operation"]["id"].as_str().unwrap();
    let generation = started["operation"]["generation_id"].as_str().unwrap();
    idle(&engine);
    assert_eq!(
        engine.crash.lock().unwrap().as_deref(),
        Some("hit:remove_after_checkout")
    );
    assert!(!f.target.exists());
    drop(engine);
    let busy = hold_source(&f, "all");
    let engine = Arc::new(Engine::open(&f.profile).unwrap());
    engine.recover_cleanup(operation, generation).unwrap();
    let interrupted = settle(&engine, operation);
    assert_eq!(
        interrupted["operation"]["phase"], "recovery_required",
        "{interrupted}"
    );
    fs::remove_file(busy).unwrap();
    engine.recover_cleanup(operation, generation).unwrap();
    let done = settle(&engine, operation);
    assert_eq!(done["operation"]["phase"], "succeeded", "{done}");
    assert_eq!(removals(&f, true), 2, "recovery must not delete twice");
}

#[test]
fn a_first_gate_removal_attempt_scans_once_and_an_interrupted_one_scans_again() {
    let f = Fixture::new();
    let engine = Arc::new(Engine::open(&f.profile).unwrap());
    let (operation, _) = engine
        .reserve_gate(
            "review".into(),
            &f.source,
            &f.target,
            "review",
            &id().unwrap(),
        )
        .unwrap();
    engine
        .work(&operation.id, &operation.generation_id, false)
        .unwrap();
    let clean = |confirm: Option<String>| {
        engine
            .dispatch(Action::Cleanup {
                workspace: operation.workspace_id.clone(),
                selection: CleanupSelection {
                    worktree: true,
                    ..Default::default()
                },
                confirm,
                request_id: id().unwrap(),
            })
            .unwrap()
    };
    let digest = clean(None)["digest"].as_str().unwrap().to_owned();
    let reviewed = removals(&f, false);

    // The confirmation's own scan is the only one before Gate's confirmed call.
    *engine.crash.lock().unwrap() = Some("remove_before_checkout".into());
    let started = clean(Some(digest));
    let operation = started["operation"]["id"].as_str().unwrap();
    let generation = started["operation"]["generation_id"].as_str().unwrap();
    idle(&engine);
    assert_eq!(
        engine.crash.lock().unwrap().as_deref(),
        Some("hit:remove_before_checkout")
    );
    assert_eq!(removals(&f, false), reviewed + 1);
    assert_eq!(removals(&f, true), 0);
    assert!(f.target.exists());

    // Another manager cannot know what the interrupted attempt did.
    drop(engine);
    let engine = Arc::new(Engine::open(&f.profile).unwrap());
    engine.recover_cleanup(operation, generation).unwrap();
    let done = settle(&engine, operation);
    assert_eq!(done["operation"]["phase"], "succeeded", "{done}");
    assert_eq!(removals(&f, false), reviewed + 2);
    assert_eq!(removals(&f, true), 1);
    assert_eq!(
        done["operation"]["cleanup"]["results"]["checkout"]["deleted"], 1,
        "{done}"
    );
    assert!(!f.target.exists());
}

#[test]
fn a_cancelled_gate_removal_records_what_gate_already_removed_after_one_scan() {
    let f = Fixture::new();
    let engine = Arc::new(Engine::open(&f.profile).unwrap());
    let (operation, _) = engine
        .reserve_gate(
            "review".into(),
            &f.source,
            &f.target,
            "review",
            &id().unwrap(),
        )
        .unwrap();
    engine
        .work(&operation.id, &operation.generation_id, false)
        .unwrap();
    let clean = |confirm: Option<String>| {
        engine
            .dispatch(Action::Cleanup {
                workspace: operation.workspace_id.clone(),
                selection: CleanupSelection {
                    worktree: true,
                    ..Default::default()
                },
                confirm,
                request_id: id().unwrap(),
            })
            .unwrap()
    };
    let digest = clean(None)["digest"].as_str().unwrap().to_owned();

    // Gate removes the checkout, and Hub stops before recording it.
    *engine.crash.lock().unwrap() = Some("remove_after_checkout".into());
    let started = clean(Some(digest));
    let operation = started["operation"]["id"].as_str().unwrap();
    let generation = started["operation"]["generation_id"].as_str().unwrap();
    idle(&engine);
    assert!(!f.target.exists());
    let scanned = removals(&f, false);
    drop(engine);

    let engine = Arc::new(Engine::open(&f.profile).unwrap());
    engine
        .dispatch(Action::cancel(operation, Some(generation.into())))
        .unwrap();
    engine.recover_cleanup(operation, generation).unwrap();
    let done = settle(&engine, operation);
    assert_eq!(done["operation"]["phase"], "succeeded", "{done}");
    assert_eq!(done["operation"]["detail"], "cleanup_cancelled", "{done}");
    assert_eq!(removals(&f, false), scanned + 1);
    assert_eq!(
        removals(&f, true),
        1,
        "a removed checkout is not removed again"
    );
}

/// Confirms a worktree cleanup whose confirmed Gate call fails as `failure`.
fn cleanup_with_failed_confirmation(failure: &str) -> (Fixture, Value) {
    let f = Fixture::new();
    let engine = Arc::new(Engine::open(&f.profile).unwrap());
    let (operation, _) = engine
        .reserve_gate(
            "review".into(),
            &f.source,
            &f.target,
            "review",
            &id().unwrap(),
        )
        .unwrap();
    engine
        .work(&operation.id, &operation.generation_id, false)
        .unwrap();
    f.state(|state| state["confirm_failure"] = json!(failure));
    let done = confirmed_cleanup(
        &engine,
        &operation.workspace_id,
        CleanupSelection {
            worktree: true,
            ..Default::default()
        },
    );
    // The review, the confirmation and the one after the failed call.
    assert_eq!(removals(&f, false), 3, "{done}");
    assert_eq!(removals(&f, true), 1, "{done}");
    (f, done)
}

#[test]
fn a_failed_gate_confirmation_is_settled_by_one_more_scan() {
    // Gate finished before it failed: the removal is recorded.
    let (f, done) = cleanup_with_failed_confirmation("after_removal");
    assert_eq!(done["operation"]["phase"], "succeeded", "{done}");
    assert_eq!(
        done["operation"]["cleanup"]["results"]["checkout"]["deleted"], 1,
        "{done}"
    );
    assert!(!f.target.exists());

    // The worktree changed after the confirmation, which names the refusal.
    let (f, done) = cleanup_with_failed_confirmation("changed");
    assert_eq!(done["operation"]["phase"], "recovery_required", "{done}");
    assert_eq!(done["operation"]["detail"], "checkout_changed", "{done}");
    assert!(f.target.exists());

    // Any other refusal is reported as Gate gave it.
    let (f, done) = cleanup_with_failed_confirmation("refused");
    assert_eq!(done["operation"]["phase"], "recovery_required", "{done}");
    assert_eq!(done["operation"]["detail"], "gate_refused", "{done}");
    assert!(f.target.exists());
}

#[test]
fn same_source_gate_previews_can_overlap() {
    let f = Fixture::new();
    let intent = gate::create_intent(&f.source, &f.target, "review").unwrap();
    let receipt = gate::prepare(&intent).unwrap();
    f.state(|state| state["overlap"] = json!(true));
    std::thread::scope(|scope| {
        let preview = || {
            gate::removal_plan(&intent, &receipt, &[], false)
                .unwrap()
                .digest
        };
        let first = scope.spawn(preview);
        assert_eq!(preview(), first.join().unwrap());
    });
    assert_eq!(removals(&f, false), 2);
}

#[test]
fn a_busy_gate_review_and_dry_run_each_try_once() {
    let f = Fixture::new();
    let profile = f.source.join(crate::workspaces::project::STATE);
    let engine = Arc::new(Engine::open(&profile).unwrap());
    let (operation, _) = engine
        .reserve_gate(
            "review".into(),
            &f.source,
            &f.target,
            "review",
            &id().unwrap(),
        )
        .unwrap();
    engine
        .work(&operation.id, &operation.generation_id, false)
        .unwrap();
    let sibling = f.git.path("sibling");
    fs::create_dir(&sibling).unwrap();
    let request = id().unwrap();
    engine
        .dispatch(Action::Attach {
            name: "sibling".into(),
            project: f.source.clone(),
            checkout: sibling,
            request_id: request.clone(),
            gate: false,
            initial: None,
        })
        .unwrap();
    settle(&engine, &request);
    drop(engine);
    let remove = [
        "hub",
        "--json",
        "--project",
        f.source.to_str().unwrap(),
        "workspace",
        "remove",
        "-w",
        "review",
    ];
    let review = Cli::try_parse_from(remove).unwrap();
    let dry_run = Cli::try_parse_from(remove.iter().chain(&["--dry-run"])).unwrap();
    let busy = hold_source(&f, "all");
    let before = removals(&f, false);
    let wait = crate::workspaces::Wait::new(Duration::from_secs(30), &|| false);
    let error = crate::workspaces::command_waiting(&review, None, Some(&wait)).unwrap_err();
    assert_eq!(error.code, "gate_source_busy");
    assert_eq!(error.context["retryable"], true);
    let refused = crate::workspaces::command_waiting(&dry_run, None, Some(&wait)).unwrap();
    assert_eq!(refused["removal"]["error"]["code"], "gate_source_busy");
    assert_eq!(removals(&f, false), before + 2);
    let batch = Cli::try_parse_from(remove.iter().chain(&["-w", "sibling"])).unwrap();
    let mixed = crate::envelope(&batch);
    assert_eq!(mixed["data"]["count"], 1, "{mixed}");
    assert_eq!(
        mixed["data"]["skipped"][0]["error"]["code"],
        "gate_source_busy"
    );
    assert_eq!(removals(&f, false), before + 4);
    fs::write(busy, "once").unwrap();
    let available = crate::envelope(&batch);
    assert_eq!(available["data"]["count"], 2, "{available}");
    assert_eq!(removals(&f, false), before + 6);
    let plan = crate::workspaces::command_waiting(&review, None, None).unwrap();
    assert!(plan["digest"].is_string(), "{plan}");
    assert!(f.target.exists());
}

#[test]
fn gate_cli_recovery_copy_and_confirmed_cleanup_preserve_hub_and_source_ownership() {
    let f = Fixture::new();
    let original = f.git.commit.clone();
    git(&f.git.source, &["branch", "review"]);
    let engine = Arc::new(Engine::open(&f.profile).unwrap());
    let (op, _) = engine
        .reserve_gate_with_content(
            "review".into(),
            &f.source,
            &f.target,
            "review",
            &[format!("a={original}")],
            &id().unwrap(),
            None,
            vec![".env".into()],
        )
        .unwrap();
    // Hub registration makes no Gate effect or foreign dependency receipt.
    assert_eq!(f.calls(), [] as [Value; 0]);
    assert!(!f.target.exists());
    f.state(|state| state["fail_after_add"] = json!(true));
    let intent = lock(&engine.store).unwrap().state.operations[&op.id]
        .attach()
        .gate
        .clone()
        .unwrap();
    assert_eq!(
        gate::prepare(&intent).unwrap_err().context["category"],
        "interrupted"
    );
    // Gate has pinned its own creation; Hub recovery must retry that command.
    fs::write(f.git.source.join("tracked"), "later source commit\n").unwrap();
    git(&f.git.source, &["add", "tracked"]);
    git(&f.git.source, &["commit", "-m", "advance source"]);
    fs::write(f.source.join("tracked"), "uncommitted source work\n").unwrap();
    engine.work(&op.id, &op.generation_id, true).unwrap();
    assert_eq!(
        engine.operation(&op.id).unwrap()["operation"]["phase"],
        "succeeded"
    );
    let workspace = lock(&engine.store).unwrap().state.workspaces[&op.workspace_id].clone();
    assert_eq!(workspace.provider, "gate");
    assert_eq!(
        fs::read_to_string(f.target.join("tracked")).unwrap(),
        "committed\n"
    );
    assert_eq!(
        fs::read_to_string(f.target.join(".env")).unwrap(),
        "LOCAL=fixture\n"
    );
    gate::inspect_runtime(&intent, workspace.gate_receipt.as_ref().unwrap()).unwrap();
    let selection = CleanupSelection {
        worktree: true,
        branches: true,
        ..Default::default()
    };
    let preview = engine
        .dispatch(Action::Cleanup {
            workspace: op.workspace_id.clone(),
            selection: selection.clone(),
            confirm: None,
            request_id: id().unwrap(),
        })
        .unwrap();
    let started = engine
        .dispatch(Action::Cleanup {
            workspace: op.workspace_id,
            selection,
            confirm: Some(preview["digest"].as_str().unwrap().into()),
            request_id: id().unwrap(),
        })
        .unwrap();
    let result = settle(&engine, started["operation"]["id"].as_str().unwrap());
    assert_eq!(result["operation"]["phase"], "succeeded", "{result}");
    assert!(!f.target.exists());
    assert_eq!(git(&f.git.source, &["rev-parse", "review"]), original);
    assert_eq!(
        fs::read_to_string(f.source.join("tracked")).unwrap(),
        "uncommitted source work\n"
    );
    let calls = f.calls();
    assert!(calls.iter().any(|call| {
        call["args"]
            .as_array()
            .unwrap()
            .iter()
            .any(|argument| argument == "--repo-from")
    }));
    assert!(
        calls
            .iter()
            .any(|call| call["args"] == json!(["--json", "explain", "--stdin"]))
    );
    assert!(
        calls.iter().all(|call| !call["args"]
            .as_array()
            .unwrap()
            .iter()
            .any(|argument| argument == "--copied"
                || argument == "--copy-pattern"
                || argument == "workspace"
                || argument == "repo"))
    );
}

#[test]
fn nested_creation_requires_gate_worktree_layout_before_reservation() {
    let f = Fixture::new();
    f.state(|state| state["nested_worktrees_unsupported"] = json!(true));
    let nested = f.source.join(".gate/worktrees/review");
    let error = gate::create_intent(&f.source, &nested, "review").unwrap_err();
    assert_eq!(error.code, "gate_capability");
    assert!(error.message.contains("upgrade Gate"));
    assert!(!nested.exists());
    assert!(!f.calls().iter().any(|call| call["args"][0] == "--json"));
    assert!(gate::create_intent(&f.source, &f.target, "review").is_ok());
    f.state(|state| state["nested_worktrees_unsupported"] = json!(false));
    assert!(gate::create_intent(&f.source, &nested, "review").is_ok());
}

#[test]
fn recorded_legacy_container_destinations_keep_resolving_to_themselves() {
    let f = Fixture::new();
    let source = f.source.canonicalize().unwrap();
    // Preparations recorded by earlier Gate versions name these containers;
    // their retries must resolve to exactly the journaled destination.
    for container in ["workspaces", "tasks"] {
        let recorded = source.join(".gate").join(container).join("review");
        assert_eq!(
            gate::destination(&source, &recorded).unwrap().path,
            recorded
        );
        fs::create_dir_all(recorded.parent().unwrap()).unwrap();
        assert_eq!(
            gate::destination(&source, &recorded).unwrap().path,
            recorded
        );
        assert!(gate::create_intent(&f.source, &recorded, "review").is_ok());
    }
    // Other folders inside the source still overlap it.
    let other = source.join(".gate/other/review");
    assert_eq!(
        gate::destination(&source, &other).err().unwrap().code,
        "path_overlap"
    );
}

#[test]
fn gate_layout_ready_attachment_and_capability_errors_use_only_the_cli() {
    let f = Fixture::new();
    fs::write(
        f.source.join("hub.yml"),
        "version: 2\ncheckout:\n  provider: gate\n  location: gate\n",
    )
    .unwrap();
    let nested = f.source.join(".gate/worktrees/review");
    assert_eq!(
        crate::workspaces::default_checkout(&f.source, None, "review", None).unwrap(),
        nested
    );
    let engine = Arc::new(Engine::open(&f.profile).unwrap());
    let (operation, _) = engine
        .reserve_gate(
            "review".into(),
            &f.source,
            &nested,
            "review",
            &id().unwrap(),
        )
        .unwrap();
    engine
        .work(&operation.id, &operation.generation_id, true)
        .unwrap();
    assert_eq!(
        engine.operation(&operation.id).unwrap()["operation"]["phase"],
        "succeeded"
    );
    let repeat = id().unwrap();
    let (reused, created) = engine
        .reserve_gate("review".into(), &f.source, &nested, "review", &repeat)
        .unwrap();
    assert!(!created);
    assert_eq!(reused.id, operation.id);
    assert_eq!(
        engine.operation(&repeat).unwrap()["operation"]["id"],
        operation.id
    );
    let attached = gate::attach_intent(&nested).unwrap();
    let receipt = gate::prepare(&attached).unwrap();
    gate::inspect(&attached, &receipt).unwrap();
    assert_eq!(
        gate::removal_plan(&attached, &receipt, &[], false)
            .err()
            .unwrap()
            .code,
        "checkout_borrowed"
    );
    let cli = Cli::try_parse_from([
        "hub",
        "workspace",
        "create",
        "review",
        "--provider",
        "gate",
        "--repo-from",
        "a=HEAD",
    ])
    .unwrap();
    assert!(
        matches!(cli.command, crate::interface::cli::Command::Workspace { command: crate::interface::cli::WorkspaceCommand::Create{ repo_from, .. } } if repo_from == ["a=HEAD"])
    );
    assert!(Cli::try_parse_from(["hub", "repo", "status"]).is_err());
    fs::remove_file(f.source.join("hub.yml")).unwrap();
    assert!(crate::workspaces::gate(&f.source, None, None).unwrap());
    let moved = f.git.path("moved");
    fs::rename(&nested, &moved).unwrap();
    fs::create_dir(&nested).unwrap();
    assert_eq!(
        gate::inspect(&attached, &receipt).unwrap_err().code,
        "path_replaced"
    );
}

#[test]
fn nested_creation_retries_its_recorded_path_and_keeps_project_discovery() {
    let f = Fixture::new();
    let target = f.source.join(".gate/worktrees/retry");
    f.state(|state| state["fail_after_add"] = json!(true));
    let profile = f.source.join(crate::workspaces::project::STATE);
    let engine = Arc::new(Engine::open(&profile).unwrap());
    let (operation, _) = engine
        .reserve_gate("retry".into(), &f.source, &target, "retry", &id().unwrap())
        .unwrap();
    let intent = lock(&engine.store).unwrap().state.operations[&operation.id]
        .attach()
        .gate
        .clone()
        .unwrap();
    assert!(gate::prepare(&intent).is_err());
    engine
        .work(&operation.id, &operation.generation_id, true)
        .unwrap();
    let workspace = lock(&engine.store).unwrap().state.workspaces[&operation.workspace_id].clone();
    assert_eq!(workspace.checkout.path, target);
    assert_eq!(
        engine.operation(&operation.id).unwrap()["operation"]["phase"],
        "succeeded"
    );
    let located = crate::workspaces::project::locate(&target, false).unwrap();
    assert_eq!(located.root, f.source);
    assert_eq!(
        crate::workspaces::project::link_owner(&target)
            .unwrap()
            .unwrap()
            .1,
        workspace.id
    );
}

#[test]
fn abandoned_hub_reservation_has_no_gate_dependency_and_never_creates_a_worktree() {
    let f = Fixture::new();
    let engine = Arc::new(Engine::open(&f.profile).unwrap());
    let (operation, _) = engine
        .reserve_gate(
            "review".into(),
            &f.source,
            &f.target,
            "review",
            &id().unwrap(),
        )
        .unwrap();
    let intent = lock(&engine.store).unwrap().state.operations[&operation.id]
        .attach()
        .gate
        .clone()
        .unwrap();
    let preview = gate::preparation_removal(&intent, None, false).unwrap();
    assert!(preview.removed);
    assert!(
        gate::preparation_removal(&intent, Some(&preview.digest), false)
            .unwrap()
            .removed
    );
    assert!(
        f.calls()
            .iter()
            .all(|call| call["args"] == json!(["--json", "worktree", "list"]))
    );
    assert!(!f.target.exists());
}

#[test]
fn preparation_cleanup_refuses_a_replaced_source_before_querying_gate() {
    let f = Fixture::new();
    let intent = gate::create_intent(&f.source, &f.target, "review").unwrap();
    let calls = f.calls().len();
    let retained = f.git.path("original gate source");
    fs::rename(&f.source, &retained).unwrap();
    fs::create_dir(&f.source).unwrap();
    fs::write(f.source.join("foreign"), "replacement source\n").unwrap();
    assert_eq!(
        gate::preparation_removal(&intent, None, false)
            .err()
            .unwrap()
            .code,
        "path_replaced"
    );
    assert_eq!(f.calls().len(), calls);
    assert!(!f.target.exists());
    assert_eq!(
        fs::read_to_string(retained.join("tracked")).unwrap(),
        "source work\n"
    );
    assert_eq!(
        fs::read_to_string(f.source.join("foreign")).unwrap(),
        "replacement source\n"
    );
}

#[test]
fn native_preparation_cleanup_replays_after_its_effect_before_hub_checkpoint() {
    let f = Fixture::new();
    let intent = gate::create_intent(&f.source, &f.target, "review").unwrap();
    f.state(|state| state["fail_after_add"] = json!(true));
    assert_eq!(
        gate::prepare(&intent).unwrap_err().context["category"],
        "interrupted"
    );
    let preview = gate::preparation_removal(&intent, None, false).unwrap();
    assert!(!preview.removed);
    assert!(!preview.heads.is_empty());
    let removed = gate::preparation_removal(&intent, Some(&preview.digest), false).unwrap();
    assert!(removed.removed);
    assert!(!f.target.exists());
    // Native removal completed, but Hub's checkpoint was lost. Gate no longer
    // lists the preparation; retry must consult its completed removal journal.
    let replay = gate::preparation_removal(&intent, Some(&preview.digest), false).unwrap();
    assert!(replay.removed);
    assert_eq!(replay.digest, preview.digest);
    assert_eq!(replay.heads, preview.heads);
    assert_eq!(
        gate::preparation_removal(&intent, Some(&"0".repeat(64)), false)
            .err()
            .unwrap()
            .code,
        "gate_refused"
    );
    assert!(!f.target.exists());
    assert_eq!(
        f.calls()
            .iter()
            .filter(|call| call["args"][1] == "worktree" && call["args"][2] == "add")
            .count(),
        1
    );
}

#[test]
fn malformed_gate_output_and_changed_receipts_refuse_without_fallback() {
    let f = Fixture::new();
    let intent = gate::create_intent(&f.source, &f.target, "review").unwrap();
    f.state(|state| state["malformed"] = json!(true));
    assert_eq!(gate::prepare(&intent).unwrap_err().code, "gate_protocol");
    assert!(!f.target.exists());
    f.state(|state| state["malformed"] = json!(false));
    let receipt = gate::prepare(&intent).unwrap();
    f.state(|state| state["worktree"]["branch"] = json!("other"));
    assert_eq!(
        gate::inspect(&intent, &receipt).unwrap_err().code,
        "gate_changed"
    );
}

#[test]
fn created_branches_use_public_entries_and_missing_provenance_refuses_deletion() {
    let f = Fixture::new();
    let intent = gate::create_intent(&f.source, &f.target, "review").unwrap();
    f.state(|state| state["omit_branch_provenance"] = json!(true));
    let mut receipt = gate::prepare(&intent).unwrap();
    assert_eq!(gate::git_entries(&receipt).unwrap().len(), 1);
    // Legacy ready receipts can use the current public observation.
    receipt.report = Value::Null;
    receipt.plan = Some(json!({"opaque_legacy_bytes": true}));
    assert_eq!(gate::git_entries(&receipt).unwrap().len(), 1);
    f.state(|state| {
        state["worktree"]["repository_details"]["a"]
            .as_object_mut()
            .unwrap()
            .remove("branch_created");
    });
    assert_eq!(
        gate::branch_targets(&receipt, true, false)
            .unwrap_err()
            .code,
        "gate_capability"
    );
    f.state(|state| state["worktree"]["repository_details"]["a"]["branch_created"] = json!(true));
    let branches = gate::branch_targets(&receipt, true, false).unwrap();
    assert!(!branches[0].preexisting());
    let removal = gate::removal_plan(&intent, &receipt, &[], false).unwrap();
    gate::remove(&intent, &receipt, &removal.digest, &[], false).unwrap();
    assert!(branches[0].remove().unwrap());
    assert_eq!(
        git(&f.git.source, &["for-each-ref", "refs/heads/review"]),
        ""
    );
    let mut legacy = intent;
    legacy.plan = Some(json!({"opaque_legacy_bytes": true}));
    let calls = f.calls().len();
    assert_eq!(
        gate::prepare(&legacy).unwrap_err().code,
        "gate_legacy_preparation"
    );
    assert_eq!(f.calls().len(), calls);
}

#[test]
fn gate_branch_cleanup_can_follow_a_separate_worktree_cleanup() {
    let f = Fixture::new();
    let source_status = git(&f.git.source, &["status", "--porcelain"]);
    let source_tracked = fs::read(f.source.join("tracked")).unwrap();
    let engine = Arc::new(Engine::open(&f.profile).unwrap());
    let (operation, _) = engine
        .reserve_gate(
            "review".into(),
            &f.source,
            &f.target,
            "review",
            &id().unwrap(),
        )
        .unwrap();
    engine
        .work(&operation.id, &operation.generation_id, true)
        .unwrap();
    assert_eq!(
        engine.operation(&operation.id).unwrap()["operation"]["phase"],
        "succeeded"
    );
    // Creation-time public provenance remains authoritative even if a later
    // provider observation omits the optional branch field.
    f.state(|state| {
        state["worktree"]["repository_details"]["a"]
            .as_object_mut()
            .unwrap()
            .remove("branch_created");
    });
    let cleanup = |engine: &Arc<Engine>, selection: CleanupSelection| {
        let preview = engine
            .dispatch(Action::Cleanup {
                workspace: operation.workspace_id.clone(),
                selection: selection.clone(),
                confirm: None,
                request_id: id().unwrap(),
            })
            .unwrap();
        let started = engine
            .dispatch(Action::Cleanup {
                workspace: operation.workspace_id.clone(),
                selection,
                confirm: Some(preview["digest"].as_str().unwrap().into()),
                request_id: id().unwrap(),
            })
            .unwrap();
        let result = settle(engine, started["operation"]["id"].as_str().unwrap());
        assert_eq!(result["operation"]["phase"], "succeeded", "{result}");
        assert!(result["operation"]["detail"].is_null(), "{result}");
    };
    cleanup(
        &engine,
        CleanupSelection {
            worktree: true,
            ..Default::default()
        },
    );
    assert!(!f.target.exists());
    assert_eq!(git(&f.git.source, &["rev-parse", "review"]), f.git.commit);
    crate::workspaces::engine::release(engine);
    let engine = Arc::new(Engine::open(&f.profile).unwrap());
    let calls = f.calls().len();
    cleanup(
        &engine,
        CleanupSelection {
            branches: true,
            ..Default::default()
        },
    );
    assert_eq!(f.calls().len(), calls);
    assert_eq!(
        git(&f.git.source, &["for-each-ref", "refs/heads/review"]),
        ""
    );
    assert_eq!(
        git(&f.git.source, &["status", "--porcelain"]),
        source_status
    );
    assert_eq!(fs::read(f.source.join("tracked")).unwrap(), source_tracked);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "One renamed-repository lifecycle: runtime inspection, worktree removal, then branch cleanup"
)]
fn renamed_gate_repositories_keep_runtime_removal_and_later_branch_cleanup_working() {
    let f = Fixture::new();
    let engine = Arc::new(Engine::open(&f.profile).unwrap());
    let (operation, _) = engine
        .reserve_gate(
            "review".into(),
            &f.source,
            &f.target,
            "review",
            &id().unwrap(),
        )
        .unwrap();
    engine
        .work(&operation.id, &operation.generation_id, true)
        .unwrap();
    let workspace = lock(&engine.store).unwrap().state.workspaces[&operation.workspace_id].clone();
    let intent = gate::create_intent(&f.source, &f.target, "review").unwrap();
    let renamed = f.rename_repository();
    let receipt = workspace.gate_receipt.as_ref().unwrap();
    let inspected = |result: fn(Result<()>)| {
        let calls = f.calls().len();
        result(gate::inspect_runtime(&intent, receipt));
        f.calls()[calls..]
            .iter()
            .map(|call| call["args"].clone())
            .collect::<Vec<_>>()
    };
    let runtime = json!(["--json", "worktree", "status", "--runtime"]);
    assert_eq!(
        inspected(|result| result.unwrap()),
        std::slice::from_ref(&runtime)
    );
    f.state(|state| state["runtime_status_unsupported"] = json!(true));
    assert_eq!(
        inspected(|result| result.unwrap()),
        [runtime.clone(), json!(["--json", "worktree", "status"])]
    );
    f.state(|state| {
        state["runtime_status_unsupported"] = json!(false);
        state["runtime_status_refused"] = json!(true);
    });
    let refused = |result: Result<()>| assert_eq!(result.unwrap_err().code, "gate_refused");
    assert_eq!(inspected(refused), [runtime]);
    assert_eq!(
        gate::git_entries(workspace.gate_receipt.as_ref().unwrap())
            .unwrap()
            .len(),
        1
    );
    let cleanup = |engine: &Arc<Engine>, selection: CleanupSelection| {
        let preview = engine
            .dispatch(Action::Cleanup {
                workspace: operation.workspace_id.clone(),
                selection: selection.clone(),
                confirm: None,
                request_id: id().unwrap(),
            })
            .unwrap();
        if selection.worktree {
            assert_eq!(
                lock(&engine.store).unwrap().state.workspaces[&operation.workspace_id]
                    .gate_receipt
                    .as_ref()
                    .unwrap()
                    .repositories,
                ["a"],
                "preview must not publish receipt migration",
            );
        }
        let started = engine
            .dispatch(Action::Cleanup {
                workspace: operation.workspace_id.clone(),
                selection,
                confirm: Some(preview["digest"].as_str().unwrap().into()),
                request_id: id().unwrap(),
            })
            .unwrap();
        let result = settle(engine, started["operation"]["id"].as_str().unwrap());
        assert_eq!(result["operation"]["phase"], "succeeded", "{result}");
    };
    cleanup(
        &engine,
        CleanupSelection {
            worktree: true,
            ..Default::default()
        },
    );
    assert!(!f.target.exists());
    assert_eq!(git(&renamed, &["rev-parse", "review"]), f.git.commit);
    crate::workspaces::engine::release(engine);
    let engine = Arc::new(Engine::open(&f.profile).unwrap());
    let calls = f.calls().len();
    cleanup(
        &engine,
        CleanupSelection {
            branches: true,
            ..Default::default()
        },
    );
    assert_eq!(
        f.calls().len(),
        calls,
        "deleted checkout needs no Gate call"
    );
    assert_eq!(git(&renamed, &["for-each-ref", "refs/heads/review"]), "");
}

#[test]
fn renamed_gate_repository_with_replaced_metadata_refuses_cleanup() {
    let f = Fixture::new();
    let intent = gate::create_intent(&f.source, &f.target, "review").unwrap();
    let receipt = gate::prepare(&intent).unwrap();
    let renamed = f.rename_repository();
    let common = renamed.join(".git");
    let retained = f.git.path("retained metadata");
    fs::rename(&common, &retained).unwrap();
    fs::create_dir(&common).unwrap();
    fs::write(common.join("foreign"), "preserve\n").unwrap();
    assert!(gate::inspect_runtime(&intent, &receipt).is_err());
    assert!(gate::removal_plan(&intent, &receipt, &[], false).is_err());
    assert!(f.target.exists());
    assert_eq!(
        fs::read_to_string(common.join("foreign")).unwrap(),
        "preserve\n"
    );
    assert_eq!(
        fs::read_to_string(retained.join("refs/heads/review"))
            .unwrap()
            .trim(),
        f.git.commit
    );
}

#[test]
fn renamed_gate_repository_cannot_substitute_another_valid_git_source() {
    let f = Fixture::new();
    let intent = gate::create_intent(&f.source, &f.target, "review").unwrap();
    let receipt = gate::prepare(&intent).unwrap();
    let renamed = f.rename_repository();
    let foreign = GitFixture::new();
    f.state(|state| {
        state["worktree"]["repository_details"]["renamed"]["source_entry"] = json!(foreign.source);
    });
    assert_eq!(
        gate::inspect_runtime(&intent, &receipt).unwrap_err().code,
        "gate_changed"
    );
    assert_eq!(
        gate::removal_plan(&intent, &receipt, &[], false)
            .err()
            .unwrap()
            .code,
        "gate_changed"
    );
    assert!(f.target.exists());
    assert_eq!(git(&renamed, &["rev-parse", "review"]), f.git.commit);
}

#[test]
fn cleanup_friction_missing_checkout_guidance_reconciles_provider_records() {
    let f = Fixture::new();
    let engine = Arc::new(Engine::open(&f.profile).unwrap());
    let (operation, _) = engine
        .reserve_gate(
            "review".into(),
            &f.source,
            &f.target,
            "review",
            &id().unwrap(),
        )
        .unwrap();
    engine
        .work(&operation.id, &operation.generation_id, true)
        .unwrap();
    let mut workspace =
        lock(&engine.store).unwrap().state.workspaces[&operation.workspace_id].clone();
    fs::rename(&f.target, f.git.path("retained checkout")).unwrap();
    let arguments = lock(&engine.store).unwrap().state.operations[&operation.id]
        .attach()
        .clone();
    let findings = storage::assessment::workspace(&f.profile, &workspace, Some(&arguments));
    let missing = findings
        .iter()
        .find(|finding| finding["assessment"] == "missing")
        .unwrap();
    assert_eq!(missing["next_actions"][0]["action"], "move_back");
    assert_eq!(missing["next_actions"][1]["tool"], "workspace_remove");
    assert_eq!(
        missing["next_actions"][1]["arguments"],
        json!({"workspace":workspace.id})
    );
    assert_eq!(missing["next_actions"][1]["confirmation_required"], true);
    let mut borrowed = arguments.clone();
    borrowed.gate.as_mut().unwrap().parent = None;
    let findings = storage::assessment::workspace(&f.profile, &workspace, Some(&borrowed));
    assert!(
        findings
            .iter()
            .flat_map(|finding| finding["next_actions"].as_array().unwrap())
            .filter(|action| action["tool"] == "workspace_remove")
            .all(|action| action["prerequisites"]
                .as_str()
                .is_some_and(|text| text.contains("attached folder is never deleted"))),
        "attached checkouts stay user-owned"
    );
    workspace.removal = Some(crate::workspaces::model::Tombstone {
        operation_id: id().unwrap(),
        removed_at: 1,
        checkout: "deleted".into(),
    });
    let findings = storage::assessment::workspace(&f.profile, &workspace, Some(&arguments));
    assert!(
        !findings
            .iter()
            .any(|finding| finding["path"] == json!(workspace.checkout.path)),
        "confirmed absence is not a stale path warning"
    );
}

#[test]
fn cleanup_friction_renamed_missing_checkout_can_finish_without_raw_git_or_state_edits() {
    let f = Fixture::new();
    let engine = Arc::new(Engine::open(&f.profile).unwrap());
    let (operation, _) = engine
        .reserve_gate(
            "review".into(),
            &f.source,
            &f.target,
            "review",
            &id().unwrap(),
        )
        .unwrap();
    engine
        .work(&operation.id, &operation.generation_id, true)
        .unwrap();
    let renamed = f.rename_repository();
    fs::remove_dir_all(&f.target).unwrap();
    let selection = CleanupSelection {
        worktree: true,
        ..Default::default()
    };
    let preview = engine
        .dispatch(Action::Cleanup {
            workspace: operation.workspace_id.clone(),
            selection: selection.clone(),
            confirm: None,
            request_id: id().unwrap(),
        })
        .unwrap();
    let started = engine
        .dispatch(Action::Cleanup {
            workspace: operation.workspace_id.clone(),
            selection,
            confirm: Some(preview["digest"].as_str().unwrap().into()),
            request_id: id().unwrap(),
        })
        .unwrap();
    let result = settle(&engine, started["operation"]["id"].as_str().unwrap());
    assert_eq!(result["operation"]["phase"], "succeeded", "{result}");
    crate::workspaces::engine::release(engine);
    let engine = Arc::new(Engine::open(&f.profile).unwrap());
    let workspace = lock(&engine.store).unwrap().state.workspaces[&operation.workspace_id].clone();
    let receipt = workspace.gate_receipt.unwrap();
    let branches = gate::branch_targets(&receipt, false, true).unwrap();
    assert!(branches[0].remove().unwrap());
    assert_eq!(git(&renamed, &["for-each-ref", "refs/heads/review"]), "");
}

/// A ready Gate workspace whose worktree Gate itself already removed while
/// recording it under an older path: the folder and its Git registration are
/// gone, Gate lists nothing, and Gate refuses removal of the path Hub recorded.
fn removed_by_gate_under_an_older_path(f: &Fixture, unmerged: bool) -> (Arc<Engine>, String) {
    let engine = Arc::new(Engine::open(&f.profile).unwrap());
    let (operation, _) = engine
        .reserve_gate(
            "review".into(),
            &f.source,
            &f.target,
            "review",
            &id().unwrap(),
        )
        .unwrap();
    engine
        .work(&operation.id, &operation.generation_id, true)
        .unwrap();
    let entry = f.executable.parent().unwrap().join("entries/review");
    if unmerged {
        // A content change: an empty commit is already integrated everywhere.
        fs::write(entry.join("unmerged"), "work").unwrap();
        git(&entry, &["add", "unmerged"]);
        git(&entry, &["commit", "-m", "unmerged work"]);
    }
    git(
        &f.git.source,
        &["worktree", "remove", entry.to_str().unwrap()],
    );
    fs::remove_dir_all(&f.target).unwrap();
    let older = f.source.join(".gate/workspaces/review");
    f.state(|state| {
        state["worktree"]["location"] = json!(older);
        state["removed"] = json!(true);
    });
    (engine, operation.workspace_id)
}

fn whole_workspace() -> CleanupSelection {
    CleanupSelection {
        discard_changes: false,
        worktree: true,
        branches: true,
        data: true,
        history: true,
    }
}

fn confirmed_cleanup(engine: &Arc<Engine>, workspace: &str, selection: CleanupSelection) -> Value {
    let preview = engine
        .dispatch(Action::Cleanup {
            workspace: workspace.into(),
            selection: selection.clone(),
            confirm: None,
            request_id: id().unwrap(),
        })
        .unwrap();
    let started = engine
        .dispatch(Action::Cleanup {
            workspace: workspace.into(),
            selection,
            confirm: Some(preview["digest"].as_str().unwrap().into()),
            request_id: id().unwrap(),
        })
        .unwrap();
    settle(engine, started["operation"]["id"].as_str().unwrap())
}

/// The removal's result, and a repeated removal that reports it, name the
/// kept unmerged `review` branch and hand its deletion to Gate's own review.
fn assert_kept_branch_handoff(engine: &Arc<Engine>, workspace: &str, result: &Value) {
    let repeated = engine
        .dispatch(Action::Cleanup {
            workspace: workspace.into(),
            selection: CleanupSelection {
                worktree: true,
                branches: true,
                ..Default::default()
            },
            confirm: None,
            request_id: id().unwrap(),
        })
        .unwrap();
    assert_eq!(
        repeated["operation"]["id"], result["operation"]["id"],
        "{repeated}"
    );
    for view in [result, &repeated] {
        assert_eq!(view["kept_branches"][0]["branch"], "review", "{view}");
        let action = &view["next_actions"][0];
        assert_eq!(action["tool"], "branch_remove_preview", "{view}");
        assert_eq!(action["arguments"]["branches"], json!(["review"]));
        assert_eq!(action["arguments"]["force"], true);
        assert!(action["arguments"]["repo"].is_string(), "{view}");
    }
}

#[test]
fn checkout_gate_removal_after_squash_merge_and_upstream_prune() {
    for has_unmerged_work in [false, true] {
        let f = Fixture::new();
        let engine = Arc::new(Engine::open(&f.profile).unwrap());
        let (operation, _) = engine
            .reserve_gate(
                "review".into(),
                &f.source,
                &f.target,
                "review",
                &id().unwrap(),
            )
            .unwrap();
        engine
            .work(&operation.id, &operation.generation_id, true)
            .unwrap();
        let entry = f.executable.parent().unwrap().join("entries/review");
        fs::write(entry.join("feature"), "squashed work").unwrap();
        git(&entry, &["add", "feature"]);
        git(&entry, &["commit", "-m", "feature"]);
        let source = &f.git.source;
        git(source, &["remote", "add", "origin", "."]);
        git(
            source,
            &["update-ref", "refs/remotes/origin/review", "review"],
        );
        git(
            source,
            &["branch", "--set-upstream-to=origin/review", "review"],
        );
        git(source, &["merge", "--squash", "review"]);
        git(source, &["commit", "-m", "squash"]);
        let tip = git(source, &["rev-parse", "review"]);
        assert!(
            !git(source, &["rev-list", "HEAD"])
                .lines()
                .any(|commit| commit == tip),
            "the target history must exclude the original feature commit"
        );
        git(source, &["update-ref", "-d", "refs/remotes/origin/review"]);
        if has_unmerged_work {
            fs::write(entry.join("extra"), "unmerged work").unwrap();
            git(&entry, &["add", "extra"]);
            git(&entry, &["commit", "-m", "extra work"]);
        }

        let result = confirmed_cleanup(
            &engine,
            &operation.workspace_id,
            CleanupSelection {
                worktree: true,
                branches: true,
                ..Default::default()
            },
        );
        assert_eq!(result["operation"]["phase"], "succeeded", "{result}");
        assert!(!f.target.exists());
        let removal_timeouts: Vec<_> = f
            .calls()
            .iter()
            .filter_map(|call| {
                let args: Vec<_> = call["args"]
                    .as_array()?
                    .iter()
                    .map(|arg| arg.as_str().unwrap())
                    .collect();
                args.starts_with(&["--json", "worktree", "remove"])
                    .then(|| gate::test_timeout_error(&args, Duration::ZERO, 0).message)
            })
            .collect();
        assert!(removal_timeouts.iter().any(|message| {
            message.starts_with("Gate worktree remove preview timed out")
                && !message.contains("saved Hub operation")
        }));
        assert!(removal_timeouts.iter().any(|message| {
            message.starts_with("Gate worktree remove confirmation timed out")
                && message.contains("Inspect the saved Hub operation")
        }));
        let branch = &result["operation"]["cleanup"]["results"]["branch/0"];
        assert_eq!(
            !git(source, &["for-each-ref", "refs/heads/review"]).is_empty(),
            has_unmerged_work,
        );
        if has_unmerged_work {
            assert!(
                branch["kept"]
                    .as_str()
                    .unwrap()
                    .starts_with("branch_unmerged")
            );
            assert_kept_branch_handoff(&engine, &operation.workspace_id, &result);
        } else {
            assert_eq!(branch["deleted"], 1, "{result}");
        }
    }
}

#[test]
fn gate_removal_deletes_a_squash_merged_branch_the_target_changed_again() {
    let f = Fixture::new();
    let engine = Arc::new(Engine::open(&f.profile).unwrap());
    let (operation, _) = engine
        .reserve_gate(
            "review".into(),
            &f.source,
            &f.target,
            "review",
            &id().unwrap(),
        )
        .unwrap();
    engine
        .work(&operation.id, &operation.generation_id, true)
        .unwrap();
    let entry = f.executable.parent().unwrap().join("entries/review");
    fs::write(entry.join("feature"), "squashed work").unwrap();
    git(&entry, &["add", "feature"]);
    git(&entry, &["commit", "-m", "feature"]);
    let source = &f.git.source;
    git(source, &["merge", "--squash", "review"]);
    git(source, &["commit", "-m", "squash"]);
    fs::write(source.join("feature"), "revised").unwrap();
    git(source, &["commit", "-am", "later change"]);
    // A Gate entry folder is below the root of the worktree it stands for.
    let root = source.parent().unwrap().to_str().unwrap();
    git(source, &["config", "core.worktree", root]);

    let result = confirmed_cleanup(
        &engine,
        &operation.workspace_id,
        CleanupSelection {
            worktree: true,
            branches: true,
            ..Default::default()
        },
    );
    assert_eq!(result["operation"]["phase"], "succeeded", "{result}");
    let branch = &result["operation"]["cleanup"]["results"]["branch/0"];
    assert_eq!(branch["deleted"], 1, "{result}");
    assert_eq!(git(source, &["for-each-ref", "refs/heads/review"]), "");
}

#[test]
fn checkout_gate_already_removed_finishes_as_absent_only_when_gate_lists_nothing() {
    let f = Fixture::new();
    let (engine, workspace) = removed_by_gate_under_an_older_path(&f, false);
    let everything = CleanupSelection {
        worktree: true,
        branches: true,
        data: true,
        ..Default::default()
    };
    // An unverifiable or failing list, a listed destination, or a worktree
    // elsewhere on the same branch keeps Gate's refusal.
    for edit in [
        json!({"preparation_observation":"unknown"}),
        json!({"list_refused":true}),
        json!({"worktrees_override":[{"location":f.target,"branch":"review"}]}),
        json!({"worktrees_override":[{"location":f.source.join(".gate/worktrees/other"),"error":"unreadable"}]}),
        json!({"worktrees_override":[{"location":f.source.join(".gate/worktrees/moved"),"branch":"review"}]}),
    ] {
        f.state(|state| {
            for (key, value) in edit.as_object().unwrap() {
                state[key] = value.clone();
            }
        });
        let refused = engine
            .dispatch(Action::Cleanup {
                workspace: workspace.clone(),
                selection: everything.clone(),
                confirm: None,
                request_id: id().unwrap(),
            })
            .unwrap_err();
        assert_eq!(refused.code, "gate_refused", "{edit}");
        f.state(|state| {
            let state = state.as_object_mut().unwrap();
            state.remove("preparation_observation");
            state.remove("worktrees_override");
            state.remove("list_refused");
        });
    }
    let result = confirmed_cleanup(&engine, &workspace, everything);
    assert_eq!(result["operation"]["phase"], "succeeded", "{result}");
    assert!(result["operation"]["detail"].is_null(), "{result}");
    let results = &result["operation"]["cleanup"]["results"];
    assert_eq!(results["checkout"]["absent"], 1, "{result}");
    assert_eq!(results["branch/0"]["deleted"], 1, "{result}");
    assert_eq!(
        result["workspace"]["removal"]["checkout"], "deleted",
        "{result}"
    );
    assert_eq!(
        git(&f.git.source, &["for-each-ref", "refs/heads/review"]),
        ""
    );
    assert!(!f.target.exists());
    // The completed removal lets the record be forgotten.
    engine.forget_workspace(&workspace).unwrap();
}

#[test]
fn branch_cleanup_of_a_missing_gate_checkout_uses_accepted_provenance() {
    let f = Fixture::new();
    let (engine, workspace) = removed_by_gate_under_an_older_path(&f, true);
    let calls = f.calls().len();
    let result = confirmed_cleanup(
        &engine,
        &workspace,
        CleanupSelection {
            branches: true,
            ..Default::default()
        },
    );
    assert_eq!(result["operation"]["phase"], "succeeded", "{result}");
    assert_eq!(
        f.calls().len(),
        calls,
        "a missing checkout needs no Gate call"
    );
    // The branch holds a commit nothing else keeps, so it stays.
    assert!(
        result["operation"]["cleanup"]["results"]["branch/0"]["kept"]
            .as_str()
            .is_some_and(|reason| reason.starts_with("branch_unmerged")),
        "{result}"
    );
    assert_ne!(
        git(&f.git.source, &["for-each-ref", "refs/heads/review"]),
        ""
    );
    // Once merged, the same cleanup deletes it.
    git(&f.git.source, &["merge", "--ff-only", "review"]);
    let result = confirmed_cleanup(
        &engine,
        &workspace,
        CleanupSelection {
            branches: true,
            ..Default::default()
        },
    );
    assert_eq!(
        result["operation"]["cleanup"]["results"]["branch/0"]["deleted"], 1,
        "{result}"
    );
    assert_eq!(
        git(&f.git.source, &["for-each-ref", "refs/heads/review"]),
        ""
    );
}

#[test]
fn forgetting_history_recognizes_gate_cleanup_after_registration_retirement() {
    for discard in [false, true] {
        let f = Fixture::new();
        f.state(|state| {
            state["discard_mismatch_message"] = json!("retained removal options do not match");
        });
        let engine = Arc::new(Engine::open(&f.profile).unwrap());
        let (operation, _) = engine
            .reserve_gate(
                "review".into(),
                &f.source,
                &f.target,
                "review",
                &id().unwrap(),
            )
            .unwrap();
        engine
            .work(&operation.id, &operation.generation_id, true)
            .unwrap();
        engine
            .remove_workspace(&operation.workspace_id, false, false, None, &id().unwrap())
            .unwrap();
        let workspace =
            lock(&engine.store).unwrap().state.workspaces[&operation.workspace_id].clone();
        assert_eq!(workspace.removal.as_ref().unwrap().checkout, "retained");
        let intent = lock(&engine.store).unwrap().state.operations[&operation.id]
            .attach()
            .gate
            .clone()
            .unwrap();
        let receipt = workspace.gate_receipt.as_ref().unwrap();
        let plan = gate::removal_plan(&intent, receipt, &[], discard).unwrap();
        gate::remove(&intent, receipt, &plan.digest, &[], discard).unwrap();
        if !discard {
            let data = f
                .profile
                .join("workspaces")
                .join(&operation.workspace_id)
                .join("data/sentinel");
            fs::write(&data, "retained application data").unwrap();
            assert_eq!(
                engine
                    .forget_workspace(&operation.workspace_id)
                    .unwrap_err()
                    .code,
                "data_retained"
            );
            assert!(
                lock(&engine.store)
                    .unwrap()
                    .state
                    .workspaces
                    .contains_key(&operation.workspace_id)
            );
            fs::remove_file(data).unwrap();
            fs::create_dir(&f.target).unwrap();
            fs::write(f.target.join("replacement"), "preserve this folder").unwrap();
            assert_eq!(
                engine
                    .forget_workspace(&operation.workspace_id)
                    .unwrap_err()
                    .code,
                "checkout_retained"
            );
            assert_eq!(
                fs::read_to_string(f.target.join("replacement")).unwrap(),
                "preserve this folder"
            );
            fs::remove_dir_all(&f.target).unwrap();
        }
        drop(engine);
        let engine = Arc::new(Engine::open(&f.profile).unwrap());
        let result = engine.forget_workspace(&operation.workspace_id).unwrap();
        assert_eq!(result["forgotten"], true);
        assert!(
            !lock(&engine.store)
                .unwrap()
                .state
                .workspaces
                .contains_key(&operation.workspace_id)
        );
        // Paths alone cannot tie a source renamed by moving it to a removed
        // worktree; that rename needs Gate's own rename report, so this case
        // keeps the source where it was.
        assert_eq!(
            git(&f.git.source, &["rev-parse", "review"]),
            f.git.commit,
            "history forgetting does not delete branches"
        );
        assert!(
            !f.calls()
                .iter()
                .rev()
                .take(if discard { 2 } else { 1 })
                .any(|call| call["args"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|arg| arg == "--confirm")),
            "forget only observes native completion"
        );
    }
}

#[test]
fn forgetting_history_preserves_gate_ownership_until_native_removal_is_complete() {
    let f = Fixture::new();
    let engine = Arc::new(Engine::open(&f.profile).unwrap());
    let (operation, _) = engine
        .reserve_gate(
            "review".into(),
            &f.source,
            &f.target,
            "review",
            &id().unwrap(),
        )
        .unwrap();
    engine
        .work(&operation.id, &operation.generation_id, true)
        .unwrap();
    engine
        .remove_workspace(&operation.workspace_id, false, false, None, &id().unwrap())
        .unwrap();
    let calls = f.calls().len();
    assert_eq!(
        engine
            .forget_workspace(&operation.workspace_id)
            .unwrap_err()
            .code,
        "checkout_retained"
    );
    assert_eq!(
        f.calls().len(),
        calls,
        "an existing checkout needs no native query"
    );
    fs::remove_dir_all(&f.target).unwrap();
    let error = engine
        .forget_workspace(&operation.workspace_id)
        .unwrap_err();
    assert_eq!(error.code, "checkout_retained");
    assert_eq!(
        error.context["next_actions"][0]["arguments"]["forget"],
        true
    );
    assert!(
        lock(&engine.store)
            .unwrap()
            .state
            .workspaces
            .contains_key(&operation.workspace_id)
    );
    f.state(|state| state["malformed"] = json!(true));
    assert_eq!(
        engine
            .forget_workspace(&operation.workspace_id)
            .unwrap_err()
            .code,
        "gate_protocol"
    );
    assert!(
        lock(&engine.store)
            .unwrap()
            .state
            .workspaces
            .contains_key(&operation.workspace_id)
    );
}

#[test]
fn deleted_gate_checkout_branch_cleanup_requires_confirmation_and_never_touches_a_leftover_folder()
{
    let f = Fixture::new();
    let intent = gate::create_intent(&f.source, &f.target, "review").unwrap();
    let receipt = gate::prepare(&intent).unwrap();
    let removal = gate::removal_plan(&intent, &receipt, &[], false).unwrap();
    gate::remove(&intent, &receipt, &removal.digest, &[], false).unwrap();
    // An absent checkout plans from accepted provenance before its tombstone says so.
    assert_eq!(
        gate::branch_targets(&receipt, false, false).unwrap().len(),
        1
    );
    assert_eq!(git(&f.git.source, &["rev-parse", "review"]), f.git.commit);
    // A folder left at the deleted checkout's path, such as files a process
    // still running there wrote, neither blocks branch targeting nor is touched.
    fs::create_dir(&f.target).unwrap();
    fs::write(f.target.join("foreign"), "user-owned replacement\n").unwrap();
    assert_eq!(
        gate::branch_targets(&receipt, false, true).unwrap().len(),
        1
    );
    assert_eq!(
        fs::read_to_string(f.target.join("foreign")).unwrap(),
        "user-owned replacement\n"
    );
    assert_eq!(git(&f.git.source, &["rev-parse", "review"]), f.git.commit);
}

#[test]
fn deleted_gate_checkout_branch_cleanup_refuses_replaced_source_git_metadata() {
    let f = Fixture::new();
    let intent = gate::create_intent(&f.source, &f.target, "review").unwrap();
    let receipt = gate::prepare(&intent).unwrap();
    let removal = gate::removal_plan(&intent, &receipt, &[], false).unwrap();
    gate::remove(&intent, &receipt, &removal.digest, &[], false).unwrap();
    let metadata = f.git.source.join(".git");
    let retained = f.git.path("original git metadata");
    let branch = fs::read(metadata.join("refs/heads/review")).unwrap();
    fs::rename(&metadata, &retained).unwrap();
    fs::create_dir(&metadata).unwrap();
    fs::write(metadata.join("foreign"), "replacement metadata\n").unwrap();
    assert_eq!(
        gate::branch_targets(&receipt, false, true)
            .unwrap_err()
            .code,
        "path_replaced"
    );
    assert_eq!(
        fs::read(retained.join("refs/heads/review")).unwrap(),
        branch
    );
    assert_eq!(
        fs::read_to_string(metadata.join("foreign")).unwrap(),
        "replacement metadata\n"
    );
}

#[test]
fn unguarded_commands_do_not_require_gate_sandbox_metadata() {
    let f = Fixture::new();
    let intent = gate::create_intent(&f.source, &f.target, "review").unwrap();
    let receipt = gate::prepare(&intent).unwrap();
    f.state(|state| {
        state["worktree"]["repository_details"]["a"]
            .as_object_mut()
            .unwrap()
            .remove("worktree_entry");
    });
    let calls = f.calls().len();
    assert_eq!(
        crate::execution::coordination::sandbox_git_entries(Some(&receipt), false).unwrap(),
        [] as [PathBuf; 0]
    );
    assert_eq!(f.calls().len(), calls);
    assert_eq!(
        crate::execution::coordination::sandbox_git_entries(Some(&receipt), true)
            .unwrap_err()
            .code,
        "gate_capability"
    );
    // Runtime admission validates the worktree, without recapturing optional
    // branch-cleanup metadata from the source's public Git navigation entry.
    f.state(|state| {
        state["worktree"]["repository_details"]["a"]["source_entry"] =
            json!(f.git.path("unavailable Git navigation"));
    });
    gate::inspect_runtime(&intent, &receipt).unwrap();
}

#[test]
fn malformed_gate_list_entries_and_ignore_classifications_refuse() {
    let f = Fixture::new();
    let intent = gate::create_intent(&f.source, &f.target, "review").unwrap();
    f.state(|state| state["worktrees_override"] = json!([0]));
    assert_eq!(
        gate::preparation_removal(&intent, None, false)
            .err()
            .unwrap()
            .code,
        "gate_protocol"
    );
    assert!(!f.target.exists());
    f.state(|state| state["explain_override"] = json!([{"path":".env", "owners":[]}]));
    assert_eq!(
        gate::ignored_paths(&f.source, &[".env".into()], &f.source)
            .unwrap_err()
            .code,
        "gate_protocol"
    );
}

#[test]
fn batch_ignore_checks_include_directory_intent_and_keep_unassigned_paths() {
    let f = Fixture::new();
    fs::create_dir(f.source.join("deps")).unwrap();
    let paths = vec!["deps".into(), ".env".into(), "tracked".into()];
    assert_eq!(
        gate::ignored_paths(&f.source, &paths, &f.source).unwrap(),
        [".env".into(), "deps".into()].into_iter().collect()
    );
}

#[test]
fn a_path_several_copy_patterns_match_is_explained_once() {
    let f = Fixture::new();
    fs::create_dir(f.source.join("deps")).unwrap();
    // Gate answers each input line; a repeated path must not reach it twice.
    let paths = vec![".env".into(), "deps".into(), ".env".into()];
    assert_eq!(
        gate::ignored_paths(&f.source, &paths, &f.source).unwrap(),
        [".env".into(), "deps".into()].into_iter().collect()
    );
    let answer = |path| json!({"path": path, "owners": [], "ignored": false});
    for (answers, message) in [
        (
            json!([answer(".env"), answer("other")]),
            "Gate explain returned an unexpected or repeated path",
        ),
        (
            json!([answer(".env"), answer(".env")]),
            "Gate explain returned an unexpected or repeated path",
        ),
        (
            json!([answer(".env")]),
            "Gate explain did not classify every requested path",
        ),
    ] {
        f.state(|state| state["explain_override"] = answers.clone());
        let error = gate::ignored_paths(&f.source, &paths, &f.source).unwrap_err();
        assert_eq!(
            (error.code.as_str(), error.message.as_str()),
            ("gate_protocol", message),
            "{answers}"
        );
    }
}

#[test]
fn creation_copies_a_path_several_patterns_match_once() {
    let f = Fixture::new();
    fs::create_dir(f.source.join("deps")).unwrap();
    fs::write(f.source.join("deps/lib"), "dependency\n").unwrap();
    git(
        &f.git.source,
        &["commit", "--allow-empty", "-m", "advanced source"],
    );
    let advanced = git(&f.git.source, &["rev-parse", "HEAD"]);
    let engine = Arc::new(Engine::open(&f.profile).unwrap());
    let (op, _) = engine
        .reserve_gate_selected(
            "review".into(),
            &f.source,
            &f.target,
            "review",
            &[format!("a={}", f.git.commit)],
            &id().unwrap(),
            None,
            vec![".env".into(), ".env*".into(), "deps".into()],
            Some(&crate::checkout::base::Request {
                caller: f.source.clone(),
                ..Default::default()
            }),
        )
        .unwrap();
    engine.work(&op.id, &op.generation_id, true).unwrap();
    let workspace = lock(&engine.store).unwrap().state.workspaces[&op.workspace_id].clone();
    let copies = workspace.copies.unwrap();
    let rows: Vec<_> = copies
        .iter()
        .map(|copy| (copy.pattern.as_str(), copy.path.as_deref()))
        .collect();
    assert_eq!(
        rows,
        [
            (".env", Some(".env")),
            (".env*", Some(".env")),
            ("deps", Some("deps")),
        ],
        "{copies:?}"
    );
    for copy in &copies {
        use crate::checkout::copy::Outcome;
        assert!(
            matches!(copy.outcome, Outcome::Cloned | Outcome::Copied),
            "{copies:?}"
        );
        assert_eq!(
            copy.message.as_deref(),
            Some(
                format!(
                    "may be stale: copied from revision {} of a, but this workspace starts from {}",
                    &advanced[..12],
                    &f.git.commit[..12]
                )
                .as_str()
            )
        );
    }
    assert_eq!(
        fs::read_to_string(f.target.join(".env")).unwrap(),
        "LOCAL=fixture\n"
    );
    assert_eq!(
        fs::read_to_string(f.target.join("deps/lib")).unwrap(),
        "dependency\n"
    );
}

#[test]
fn a_listed_path_the_checkout_provides_names_its_repository() {
    use crate::checkout::copy::Outcome;
    let f = Fixture::new();
    fs::write(f.source.join("draft"), "untracked\n").unwrap();
    let engine = Arc::new(Engine::open(&f.profile).unwrap());
    let (op, _) = engine
        .reserve_gate_with_content(
            "review".into(),
            &f.source,
            &f.target,
            "review",
            &[format!("a={}", f.git.commit)],
            &id().unwrap(),
            None,
            vec!["draft".into(), "tracked".into()],
        )
        .unwrap();
    engine.work(&op.id, &op.generation_id, true).unwrap();
    let copies = lock(&engine.store).unwrap().state.workspaces[&op.workspace_id]
        .copies
        .clone()
        .unwrap();
    // `not_ignored` stays for a path that is absent from the new checkout.
    assert_eq!(copies[0].outcome, Outcome::NotIgnored, "{copies:?}");
    assert!(!f.target.join("draft").exists());
    assert_eq!(copies[1].outcome, Outcome::DestinationExists, "{copies:?}");
    assert_eq!(
        copies[1].message.as_deref(),
        Some("the checkout provides it from repository a")
    );
}

#[test]
fn a_gate_branch_created_from_its_remote_branch_tracks_it_until_removal() {
    let f = Fixture::new();
    git(&f.git.source, &["remote", "add", "origin", "/unused"]);
    git(
        &f.git.source,
        &["update-ref", "refs/remotes/origin/review", &f.git.commit],
    );
    let engine = Arc::new(Engine::open(&f.profile).unwrap());
    let (op, _) = engine
        .reserve_gate_selected(
            "review".into(),
            &f.source,
            &f.target,
            "review",
            &["a=refs/remotes/origin/review".into()],
            &id().unwrap(),
            None,
            Vec::new(),
            Some(&crate::checkout::base::Request {
                caller: f.source.clone(),
                no_fetch: true,
                ..Default::default()
            }),
        )
        .unwrap();
    engine.work(&op.id, &op.generation_id, true).unwrap();
    assert_eq!(
        git(&f.git.source, &["config", "branch.review.remote"]),
        "origin"
    );
    assert_eq!(
        git(&f.git.source, &["config", "branch.review.merge"]),
        "refs/heads/review"
    );
    let done = confirmed_cleanup(&engine, &op.workspace_id, whole_workspace());
    assert_eq!(done["operation"]["phase"], "succeeded", "{done}");
    assert_eq!(git(&f.git.source, &["branch", "--list", "review"]), "");
    let config = git(&f.git.source, &["config", "--local", "--list"]);
    assert!(!config.contains("branch.review."), "{config}");
}

#[test]
fn a_gate_branch_that_appeared_before_creation_keeps_its_own_upstream() {
    let f = Fixture::new();
    let source = &f.git.source;
    git(source, &["remote", "add", "origin", "/unused"]);
    let tracking = "refs/remotes/origin/review";
    git(source, &["update-ref", tracking, &f.git.commit]);
    let engine = Arc::new(Engine::open(&f.profile).unwrap());
    let (op, _) = engine
        .reserve_gate_selected(
            "review".into(),
            &f.source,
            &f.target,
            "review",
            &[format!("a={}", f.git.commit)],
            &id().unwrap(),
            None,
            Vec::new(),
            Some(&crate::checkout::base::Request {
                caller: f.source.clone(),
                no_fetch: true,
                ..Default::default()
            }),
        )
        .unwrap();
    // Someone else creates the branch at the same commit; Gate then reuses it.
    git(source, &["branch", "--no-track", "review", &f.git.commit]);
    git(source, &["config", "branch.review.remote", "fork"]);
    engine.work(&op.id, &op.generation_id, true).unwrap();
    assert_eq!(git(source, &["config", "branch.review.remote"]), "fork");
    let config = git(source, &["config", "--local", "--list"]);
    assert!(!config.contains("branch.review.merge"), "{config}");
}

#[test]
fn an_attached_gate_worktree_explains_its_retention_and_hands_deletion_to_gate() {
    let f = Fixture::new();
    let intent = gate::create_intent(&f.source, &f.target, "review").unwrap();
    gate::prepare(&intent).unwrap();
    let engine = Arc::new(Engine::open(&f.profile).unwrap());
    let attach = |name: &str, checkout: &Path| {
        let request = id().unwrap();
        engine
            .dispatch(Action::Attach {
                name: name.into(),
                project: f.source.clone(),
                checkout: checkout.to_owned(),
                request_id: request.clone(),
                gate: true,
                initial: None,
            })
            .unwrap();
        let attached = settle(&engine, &request);
        attached["workspace"]["id"].as_str().unwrap().to_owned()
    };
    let review = |workspace: &str, selection: CleanupSelection| {
        engine
            .dispatch(Action::Cleanup {
                workspace: workspace.into(),
                selection,
                confirm: None,
                request_id: id().unwrap(),
            })
            .unwrap()
    };
    let reason =
        "borrowed checkout and branches (Hub registered this folder but did not create it)";
    // Gate cannot remove the main checkout, so nothing is offered for it. It
    // comes first because attaching another folder registers it as well.
    let main = review(&attach("root", &f.source), whole_workspace());
    assert_eq!(main["retained"][0], reason);
    assert!(main["next_actions"].is_null(), "{main}");
    let workspace = attach("linked", &f.target);
    let linked = review(&workspace, whole_workspace());
    assert_eq!(linked["retained"][0], reason);
    assert!(linked["targets"]["checkout"].is_null(), "{linked}");
    let action = &linked["next_actions"][0];
    assert_eq!(action["server"], "gate");
    assert_eq!(action["tool"], "worktree_remove_preview");
    assert_eq!(
        action["arguments"],
        json!({"project":f.source,"path":f.target.canonicalize().unwrap(),"remove_branch":true})
    );
    let cli = <crate::interface::cli::Cli as clap::Parser>::try_parse_from([
        "hub",
        "workspace",
        "remove",
        "linked",
    ])
    .unwrap();
    let plain = crate::interface::output::Style::plain(true);
    let text = crate::interface::output::cleanup_review(&cli.command, &linked, plain);
    assert!(
        text.contains(
            "to delete the kept checkout and its branches too, run gate worktree remove "
        ),
        "{text}"
    );
    // What the caller chose to keep is not offered for deletion.
    let mut selection = whole_workspace();
    selection.branches = false;
    let kept = review(&workspace, selection.clone());
    assert_eq!(kept["next_actions"][0]["arguments"]["remove_branch"], false);
    let command = kept["next_actions"][0]["command"].as_str().unwrap();
    assert!(!command.contains("--remove-branch"), "{command}");
    selection.worktree = false;
    assert!(review(&workspace, selection)["next_actions"].is_null());
    assert!(f.target.exists());
}

#[test]
fn gate_branch_targets_include_a_branch_created_by_switching_in_the_checkout() {
    let f = Fixture::new();
    let intent = gate::create_intent(&f.source, &f.target, "review").unwrap();
    let receipt = gate::prepare(&intent).unwrap();
    let entry = gate::git_entries(&receipt).unwrap()[0].clone();
    // A Gate entry holds only Git's link; its files live in the combined checkout.
    git(&entry, &["config", "extensions.worktreeConfig", "true"]);
    let files = f.target.to_str().unwrap();
    git(&entry, &["config", "--worktree", "core.worktree", files]);
    git(&entry, &["switch", "-c", "topic"]);
    assert_eq!(
        fs::canonicalize(git(&entry, &["rev-parse", "--show-toplevel"])).unwrap(),
        fs::canonicalize(&f.target).unwrap()
    );
    let branches = gate::branch_targets(&receipt, true, false).unwrap();
    git(
        &entry,
        &["config", "--worktree", "--unset", "core.worktree"],
    );
    let planned: Vec<_> = branches
        .iter()
        .map(|branch| (branch.branch(), branch.kept()))
        .collect();
    assert_eq!(planned, [("review", None), ("topic", None)]);
    let removal = gate::removal_plan(&intent, &receipt, &[], false).unwrap();
    gate::remove(&intent, &receipt, &removal.digest, &[], false).unwrap();
    for branch in &branches {
        assert!(branch.remove().unwrap());
    }
    assert_eq!(
        git(
            &f.git.source,
            &["for-each-ref", "refs/heads/review", "refs/heads/topic"]
        ),
        ""
    );
}

#[test]
fn gate_branch_targets_use_unpinned_git_executable_and_keep_saved_format_compatible() {
    let f = Fixture::new();
    let intent = gate::create_intent(&f.source, &f.target, "review").unwrap();
    let receipt = gate::prepare(&intent).unwrap();
    let branches = gate::branch_targets(&receipt, true, false).unwrap();
    assert_eq!(branches.len(), 1);
    let encoded = storage::encode(&branches[0]).unwrap();
    let json: Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(
        json.get("executable"),
        Some(&json!("git")),
        "Gate branch targets must use the unpinned \"git\" token so preview and manager digests do not depend on PATH while older readers still decode them: {json}"
    );
    // An inventory saved by an earlier Hub version carrying `executable` still
    // decodes and re-encodes to identical bytes so its digest check stays valid.
    let legacy = concat!(
        r#"{"repository":{"path":"/source","identity":{"device":1,"inode":2}},"#,
        r#""common":{"path":"/source/.git","identity":{"device":1,"inode":3}},"#,
        r#""executable":"/usr/bin/git","branch":"review","#,
        r#""head":"0123456789abcdef0123456789abcdef01234567","blocked":null}"#,
    )
    .as_bytes();
    let decoded: crate::checkout::git::branches::Target = storage::decode(legacy).unwrap();
    assert_eq!(storage::encode(&decoded).unwrap(), legacy);

    let removal = gate::removal_plan(&intent, &receipt, &[], false).unwrap();
    gate::remove(&intent, &receipt, &removal.digest, &[], false).unwrap();
    assert!(branches[0].remove().unwrap());
    assert_eq!(
        git(&f.git.source, &["for-each-ref", "refs/heads/review"]),
        ""
    );
}

#[test]
fn gate_branch_targets_plan_every_repository_and_report_the_first_refusal() {
    let f = Fixture::new();
    let intent = gate::create_intent(&f.source, &f.target, "review").unwrap();
    let receipt = gate::prepare(&intent).unwrap();
    let removal = gate::removal_plan(&intent, &receipt, &[], false).unwrap();
    gate::remove(&intent, &receipt, &removal.digest, &[], false).unwrap();
    // A second repository with the first one's public entries and provenance.
    let mut saved = serde_json::to_value(&receipt).unwrap();
    saved["repositories"] = json!(["a", "b"]);
    saved["report"]["repositories"] = json!(["a", "b"]);
    let details = saved["report"]["repository_details"]["a"].clone();
    saved["report"]["repository_details"]["b"] = details;
    let provenance = saved["branch_sources"]["a"].clone();
    saved["branch_sources"]["b"] = provenance;
    let plan = |saved: &Value| {
        let receipt = serde_json::from_value(saved.clone()).unwrap();
        gate::branch_targets(&receipt, false, true)
    };
    assert_eq!(plan(&saved).unwrap().len(), 2);

    // Each repository is refused for its own reason, and the first one's is reported.
    let unlisted = |saved: &mut Value, id: &str| {
        saved["report"]["repository_details"][id]
            .as_object_mut()
            .unwrap()
            .remove("source_entry");
    };
    let unreceipted = |saved: &mut Value, id: &str| {
        saved["branch_sources"].as_object_mut().unwrap().remove(id);
    };
    let mut first = saved.clone();
    unlisted(&mut first, "a");
    unreceipted(&mut first, "b");
    let refusal = plan(&first).unwrap_err().message;
    assert!(refusal.contains("source_entry for a"), "{refusal}");
    let mut second = saved;
    unreceipted(&mut second, "a");
    unlisted(&mut second, "b");
    let refusal = plan(&second).unwrap_err().message;
    assert!(refusal.contains("retained public source"), "{refusal}");
}

#[test]
fn workspace_list_reports_preparation_ready_matching_operation_show() {
    let f = Fixture::new();
    let engine = Arc::new(Engine::open(&f.profile).unwrap());
    let (operation, _) = engine
        .reserve_gate_with_content(
            "review".into(),
            &f.source,
            &f.target,
            "review",
            &[],
            &id().unwrap(),
            None,
            Vec::new(),
        )
        .unwrap();
    engine
        .work(&operation.id, &operation.generation_id, false)
        .unwrap();
    let shown = engine.operation(&operation.id).unwrap();
    assert_eq!(shown["preparation"]["outcome"], "ready", "{shown}");

    for details in [false, true] {
        let listed = engine
            .dispatch(Action::Collection {
                name: "workspace_list".into(),
                workspace: None,
                page: crate::features::pagination::Arguments::default(),
                filters: crate::features::task::filter::Filters::default(),
                removed: false,
                details,
            })
            .unwrap();
        let row = listed["workspaces"]
            .as_array()
            .unwrap()
            .iter()
            .find(|workspace| workspace["id"] == operation.workspace_id)
            .unwrap();
        assert_eq!(
            row["preparation"]["outcome"], "ready",
            "details={details}: {row}"
        );
    }

    // Removing the workspace link turns readiness back to unknown.
    let link = f.target.join(".hub/local/workspace.json");
    if link.exists() {
        fs::remove_file(&link).unwrap();
        let listed = engine
            .dispatch(Action::Collection {
                name: "workspace_list".into(),
                workspace: None,
                page: crate::features::pagination::Arguments::default(),
                filters: crate::features::task::filter::Filters::default(),
                removed: false,
                details: true,
            })
            .unwrap();
        let row = listed["workspaces"]
            .as_array()
            .unwrap()
            .iter()
            .find(|workspace| workspace["id"] == operation.workspace_id)
            .unwrap();
        assert_eq!(row["preparation"]["outcome"], "unknown", "{row}");
        assert_eq!(row["checkout_problem"]["code"], "workspace_link", "{row}");
    }
}
