//! Real-file lifecycle, cancellation and crash-window acceptance.

use super::{
    engine::{Engine, provision},
    model::*,
    storage::{self, Store},
};
use assert_fs::TempDir;
use serde_json::Value;
use std::{fs, path::PathBuf, sync::Arc};

#[test]
fn preparation_refresh_preserves_client_fields_and_skips_detached_or_finished_replies() {
    use serde_json::json;
    let initial = json!({"operation":{"id":"attempt","phase":"succeeded"},"preparation":{"outcome":"unknown"},"workspace":{"id":"workspace"},"client_marker":"retained"});
    for (polled, detached, phase) in [
        (false, false, "succeeded"),
        (true, true, "succeeded"),
        (true, false, "accepted"),
    ] {
        let mut result = initial.clone();
        result["detached"] = json!(detached);
        result["operation"]["phase"] = json!(phase);
        let before = result.clone();
        super::refresh_preparation(&mut result, polled, |_| panic!("no extra inspection")).unwrap();
        assert_eq!(result, before);
    }
    let mut result = initial.clone();
    super::refresh_preparation(&mut result, true, |id| {
        assert_eq!(id, "attempt");
        Ok(json!({"preparation":{"outcome":"ready"},"workspace":{"preparation":{"outcome":"ready"}},"client_marker":"overwrite"}))
    }).unwrap();
    assert_eq!(result["preparation"]["outcome"], "ready");
    assert_eq!(result["client_marker"], "retained");
    assert_eq!(result["workspace"]["id"], "workspace");
}

struct Fixture {
    _directory: TempDir,
    root: PathBuf,
    project: PathBuf,
    checkout: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let directory = TempDir::new().unwrap();
        let root = directory.path().join("state");
        let project = directory.path().join("project");
        let checkout = directory.path().join("checkout");
        fs::create_dir(&project).unwrap();
        fs::create_dir(&checkout).unwrap();
        fs::write(checkout.join("sentinel"), "user changes").unwrap();
        Self {
            _directory: directory,
            root,
            project,
            checkout,
        }
    }
    fn engine(&self) -> Arc<Engine> {
        Arc::new(Engine::open(&self.root).unwrap())
    }
    fn reserve(&self, engine: &Engine) -> Operation {
        engine
            .reserve("acme".into(), &self.project, &self.checkout, &id().unwrap())
            .unwrap()
            .0
    }
}

fn inspect(engine: &Arc<Engine>, operation: &Operation) -> Value {
    engine
        .dispatch(Action::Operation {
            operation: operation.id.clone(),
        })
        .unwrap()
}

#[test]
fn a_manager_store_keeps_its_writer_lease_until_the_store_drops() {
    let fixture = Fixture::new();
    let root = storage::prepare(&fixture.root).unwrap();
    let lease = Arc::new(super::manager::admission::acquire(&root).unwrap());
    let mut store = Store::open_leased(&root, &lease).unwrap();
    drop(lease);
    assert_eq!(
        super::manager::admission::acquire(&root)
            .err()
            .unwrap()
            .code,
        "manager_busy"
    );
    store.commit(store.state.clone()).unwrap();
    drop(store);
    let _next = super::manager::admission::acquire(&root).unwrap();
}

#[test]
#[cfg(unix)]
fn startup_log_allows_initialization_without_hiding_incomplete_or_unsafe_state() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    for case in ["retained-log", "foreign", "directory", "symlink", "public"] {
        let fixture = Fixture::new();
        storage::prepare(&fixture.root).unwrap();
        let log = fixture.root.join(storage::STARTUP_LOG);
        storage::atomic(&log, b"previous startup failure\n").unwrap();
        let expected = match case {
            "retained-log" => None,
            "foreign" => {
                storage::atomic(&fixture.root.join("registry.json"), b"preserve").unwrap();
                Some("incomplete_state")
            }
            "directory" => {
                fs::remove_file(&log).unwrap();
                fs::create_dir(&log).unwrap();
                Some("state_file")
            }
            "symlink" => {
                fs::remove_file(&log).unwrap();
                symlink(fixture.checkout.join("sentinel"), &log).unwrap();
                Some("state_file")
            }
            "public" => {
                fs::set_permissions(&log, fs::Permissions::from_mode(0o644)).unwrap();
                Some("private_permissions")
            }
            _ => unreachable!(),
        };
        let opened = Store::open(&fixture.root);
        match expected {
            None => {
                assert!(opened.is_ok());
                assert_eq!(fs::read(&log).unwrap(), b"previous startup failure\n");
            }
            Some(code) => {
                assert_eq!(opened.err().unwrap().code, code, "{case}");
                assert!(!fixture.root.join("format.json").exists());
            }
        }
        assert_eq!(
            fs::read(fixture.checkout.join("sentinel")).unwrap(),
            b"user changes"
        );
    }
}

#[test]
fn workspace_selection_preserves_removed_nested_checkout_boundaries() {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    let operation = fixture.reserve(&engine);
    let root_id = operation
        .root_workspace
        .as_ref()
        .unwrap()
        .workspace_id
        .clone()
        .unwrap();
    let mut state = Store::snapshot(&fixture.root).unwrap();
    let root = state.workspaces[&root_id].checkout.path.clone();
    let nested = state.workspaces.get_mut(&operation.workspace_id).unwrap();
    nested.checkout.path = root.join(".gate/worktrees/feature");
    nested.provider = "git".into();
    nested.removal = Some(Tombstone {
        operation_id: id().unwrap(),
        removed_at: now(),
        checkout: "retained".into(),
    });
    let here = nested.checkout.path.join("src");
    assert_eq!(
        super::select_registered(&state, &here).unwrap_err().code,
        "workspace_removed"
    );
    state
        .workspaces
        .get_mut(&operation.workspace_id)
        .unwrap()
        .removal
        .as_mut()
        .unwrap()
        .checkout = "deleted".into();
    assert_eq!(super::select_registered(&state, &here).unwrap(), root_id);
    let nested = state.workspaces.get_mut(&operation.workspace_id).unwrap();
    nested.provider = "directory".into();
    nested.removal.as_mut().unwrap().checkout = "retained".into();
    assert_eq!(super::select_registered(&state, &here).unwrap(), root_id);
    state.workspaces.remove(&root_id);
    assert_eq!(
        super::select_registered(&state, &here).unwrap_err().code,
        "workspace_selection"
    );
    state
        .workspaces
        .get_mut(&operation.workspace_id)
        .unwrap()
        .provider = "git".into();
    assert_eq!(
        super::select_registered(&state, &here).unwrap_err().code,
        "workspace_removed"
    );
    state
        .workspaces
        .get_mut(&operation.workspace_id)
        .unwrap()
        .removal
        .as_mut()
        .unwrap()
        .checkout = "deleted".into();
    assert_eq!(
        super::select_registered(&state, &here).unwrap_err().code,
        "workspace_selection"
    );
}

#[test]
fn workspace_selection_uses_recorded_paths_without_checkout_observations() {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    let operation = fixture.reserve(&engine);
    let selected = engine
        .dispatch(Action::SelectWorkspace {
            directory: fixture.checkout.canonicalize().unwrap(),
            routing: false,
        })
        .unwrap();
    assert_eq!(
        selected,
        serde_json::json!({"workspace":operation.workspace_id})
    );
    let offline = super::inspection::inspect(
        &fixture.root,
        &Action::SelectWorkspace {
            directory: fixture.checkout.canonicalize().unwrap(),
            routing: false,
        },
    )
    .unwrap();
    assert_eq!(offline, selected);
    let routing = engine
        .dispatch(Action::SelectWorkspace {
            directory: fixture.checkout.canonicalize().unwrap(),
            routing: true,
        })
        .unwrap();
    assert_eq!(
        routing,
        serde_json::json!({
            "workspace":operation.workspace_id,
            "address":"project#acme",
            "gateway_configured":false
        })
    );
    let mut state = Store::snapshot(&fixture.root).unwrap();
    let outer = state.workspaces[&operation.workspace_id].clone();
    let mut inner = outer.clone();
    inner.id = id().unwrap();
    inner.checkout.path = outer.checkout.path.join("nested");
    let here = inner.checkout.path.join("src");
    // Neither the nested checkout nor its repository metadata exists.
    assert!(!inner.checkout.path.exists());
    state.workspaces.insert(inner.id.clone(), inner.clone());
    assert_eq!(super::select_registered(&state, &here).unwrap(), inner.id);
    let mut duplicate = inner.clone();
    duplicate.id = id().unwrap();
    state
        .workspaces
        .insert(duplicate.id.clone(), duplicate.clone());
    assert_eq!(
        super::select_registered(&state, &here).unwrap_err().code,
        "workspace_selection"
    );
    state.workspaces.remove(&duplicate.id);
    state.workspaces.remove(&inner.id);
    assert_eq!(super::select_registered(&state, &here).unwrap(), outer.id);
    assert_eq!(
        super::select_registered(&state, &fixture.project)
            .unwrap_err()
            .code,
        "workspace_selection"
    );
}

#[test]
fn registration_is_durable_idempotent_and_never_changes_checkout() {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    let operation = fixture.reserve(&engine);
    let again = engine
        .reserve(
            "acme".into(),
            &fixture.project,
            &fixture.checkout,
            &operation.id,
        )
        .unwrap();
    assert!(!again.1);
    assert_eq!(again.0.id, operation.id);
    assert_eq!(
        engine
            .reserve(
                "other".into(),
                &fixture.project,
                &fixture.checkout,
                &operation.id
            )
            .unwrap_err()
            .code,
        "request_conflict"
    );
    engine
        .work(&operation.id, &operation.generation_id, false)
        .unwrap();
    let result = inspect(&engine, &operation);
    assert_eq!(result["operation"]["phase"], "succeeded");
    assert_eq!(result["workspace"]["state"], "stopped");
    let data = PathBuf::from(result["workspace"]["data_path"].as_str().unwrap());
    fs::write(data.join("retained"), "private data").unwrap();
    let second = fixture.project.parent().unwrap().join("second");
    fs::create_dir(&second).unwrap();
    let op2 = engine
        .reserve("second".into(), &fixture.project, &second, &id().unwrap())
        .unwrap()
        .0;
    engine.work(&op2.id, &op2.generation_id, false).unwrap();
    let list = engine.dispatch(Action::List { removed: false }).unwrap();
    assert_eq!(list["projects"].as_array().unwrap().len(), 1);
    assert_eq!(list["workspaces"].as_array().unwrap().len(), 3);
    let manager = engine.manager_id.clone();
    drop(engine);
    let engine = fixture.engine();
    assert_ne!(engine.manager_id, manager);
    assert_eq!(
        inspect(&engine, &operation)["operation"]["phase"],
        "succeeded"
    );
    assert_eq!(
        fs::read_to_string(data.join("retained")).unwrap(),
        "private data"
    );
    assert_eq!(
        fs::read_to_string(fixture.checkout.join("sentinel")).unwrap(),
        "user changes"
    );
    assert_eq!(fs::read_dir(&fixture.checkout).unwrap().count(), 1);
}

#[test]
fn cancellation_before_and_after_effect_retains_exact_owned_data() {
    for after_effect in [false, true] {
        let fixture = Fixture::new();
        let engine = fixture.engine();
        let op = fixture.reserve(&engine);
        let pending = if after_effect {
            engine.begin(&op.id, &op.generation_id, false).unwrap()
        } else {
            None
        };
        engine
            .dispatch(Action::cancel(
                op.id.clone(),
                Some(op.generation_id.clone()),
            ))
            .unwrap();
        if let Some((operation, workspace, root, root_id)) = pending {
            let receipt = provision(&root, &root_id, &workspace, &operation, false).unwrap();
            engine
                .finish_registration(&op.id, &op.generation_id, Some(receipt), None)
                .unwrap();
        } else {
            engine.work(&op.id, &op.generation_id, false).unwrap();
        }
        let result = inspect(&engine, &op);
        assert_eq!(result["operation"]["phase"], "cancelled");
        assert_eq!(result["workspace"]["state"], "stopped");
        assert_eq!(
            result["workspace"]["data_receipt"].is_object(),
            after_effect
        );
        assert_eq!(fs::read_dir(&fixture.checkout).unwrap().count(), 1);
    }
}

#[test]
fn crashes_at_accept_intent_and_receipt_boundaries_remain_inspectable() {
    for stage in 0..3 {
        let fixture = Fixture::new();
        let engine = fixture.engine();
        let op = fixture.reserve(&engine);
        if stage > 0 {
            let (operation, workspace, root, root_id) = engine
                .begin(&op.id, &op.generation_id, false)
                .unwrap()
                .unwrap();
            if stage == 2 {
                provision(&root, &root_id, &workspace, &operation, false).unwrap();
            }
        }
        drop(engine);
        let engine = fixture.engine();
        assert_eq!(
            inspect(&engine, &op)["operation"]["phase"],
            "recovery_required"
        );
        assert_eq!(
            engine.dispatch(Action::Recovery).unwrap()["operations"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        let recovered = engine.dispatch(Action::Recover {
            operation: op.id.clone(),
            generation: op.generation_id.clone(),
            settle_compose_creation: false,
        });
        if stage == 1 {
            assert!(recovered.is_err());
            assert_eq!(
                inspect(&engine, &op)["workspace"]["state"],
                "recovery_required"
            );
            assert!(
                !fixture
                    .root
                    .join("workspaces")
                    .join(&op.workspace_id)
                    .exists()
            );
        } else {
            assert_eq!(recovered.unwrap()["operation"]["phase"], "succeeded");
        }
    }
}

#[test]
fn stale_observations_and_invalid_transitions_do_not_publish() {
    use RuntimeState::*;
    let fixture = Fixture::new();
    let engine = fixture.engine();
    let op = fixture.reserve(&engine);
    for action in [
        Action::cancel(op.id.clone(), Some(id().unwrap())),
        Action::Recover {
            operation: op.id.clone(),
            generation: id().unwrap(),
            settle_compose_creation: false,
        },
    ] {
        assert_eq!(
            engine.dispatch(action).unwrap_err().code,
            "stale_generation"
        );
    }
    assert_eq!(
        engine.work(&op.id, &id().unwrap(), false).unwrap_err().code,
        "stale_generation"
    );
    assert_eq!(
        engine
            .finish_registration(
                &op.id,
                &id().unwrap(),
                Some(Identity {
                    device: 0,
                    inode: 0,
                    volume: None,
                }),
                None,
            )
            .unwrap_err()
            .code,
        "stale_generation"
    );
    assert_eq!(inspect(&engine, &op)["operation"]["phase"], "accepted");
    for (from, to) in [
        (Stopped, Starting),
        (Starting, Running),
        (Running, Degraded),
        (Degraded, Stopping),
        (Stopping, Stopped),
        (Starting, Stopping),
        (Running, Stopping),
        (Preparing, RecoveryRequired),
        (RecoveryRequired, Stopped),
    ] {
        transition(from, to, "one", "one").unwrap();
    }
    assert_eq!(
        transition(Stopped, Running, "one", "one").unwrap_err().code,
        "invalid_transition"
    );
    engine.work(&op.id, &op.generation_id, false).unwrap();
    engine.work(&op.id, &op.generation_id, false).unwrap();
    assert_eq!(
        engine
            .dispatch(Action::Status {
                workspace: "acme".into()
            })
            .unwrap()["id"],
        op.workspace_id
    );
    assert!(
        engine
            .dispatch(Action::Status {
                workspace: "missing".into()
            })
            .is_err()
    );
    assert!(
        engine
            .dispatch(Action::Operation {
                operation: id().unwrap()
            })
            .is_err()
    );
}

#[test]
fn checkout_bindings_names_and_root_boundaries_refuse_conflicts() {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    fixture.reserve(&engine);
    assert_eq!(
        engine
            .reserve(
                "other".into(),
                &fixture.project,
                &fixture.checkout,
                &id().unwrap()
            )
            .unwrap_err()
            .code,
        "checkout_bound"
    );
    assert!(
        !engine
            .reserve(
                "acme".into(),
                &fixture.project,
                &fixture.checkout,
                &id().unwrap()
            )
            .unwrap()
            .1
    );
    assert_eq!(
        engine
            .reserve(
                "bad\nname".into(),
                &fixture.project,
                &fixture.checkout,
                &id().unwrap()
            )
            .unwrap_err()
            .code,
        "workspace_name"
    );
    assert!(
        engine
            .reserve(
                "a".repeat(256),
                &fixture.project,
                &fixture.checkout,
                &id().unwrap()
            )
            .is_err()
    );
    assert!(
        engine
            .reserve(
                "valid".into(),
                &fixture.project,
                &fixture.checkout,
                "bad-id"
            )
            .is_err()
    );
    let other = fixture.project.parent().unwrap().join("other");
    fs::create_dir(&other).unwrap();
    let conflict = engine
        .reserve("acme".into(), &fixture.project, &other, &id().unwrap())
        .unwrap_err();
    assert_eq!(conflict.code, "name_conflict");
    assert_eq!(
        conflict.context["checkout"],
        serde_json::json!(fixture.checkout.canonicalize().unwrap())
    );
    assert!(conflict.context["workspace_id"].is_string());
    assert_eq!(
        engine
            .reserve("root".into(), &fixture.root, &other, &id().unwrap())
            .unwrap_err()
            .code,
        "path_overlap"
    );
    fs::rename(&fixture.checkout, other.join("moved")).unwrap();
    fs::create_dir(&fixture.checkout).unwrap();
    assert_eq!(
        engine
            .reserve(
                "fresh".into(),
                &fixture.project,
                &fixture.checkout,
                &id().unwrap()
            )
            .unwrap_err()
            .code,
        "checkout_bound",
        "the path stays registered to its workspace"
    );
}

#[cfg(unix)]
#[test]
fn alias_deduplication_and_recovery_refuse_symlinked_or_forged_storage() {
    use std::os::unix::fs::symlink;
    let fixture = Fixture::new();
    let engine = fixture.engine();
    let op = fixture.reserve(&engine);
    let alias = fixture.checkout.with_file_name("alias");
    symlink(&fixture.checkout, &alias).unwrap();
    assert!(
        !engine
            .reserve("acme".into(), &fixture.project, &alias, &id().unwrap())
            .unwrap()
            .1
    );
    let (operation, workspace, root, root_id) = engine
        .begin(&op.id, &op.generation_id, false)
        .unwrap()
        .unwrap();
    let receipt = provision(&root, &root_id, &workspace, &operation, false).unwrap();
    assert!(provision(&root, "foreign-root", &workspace, &operation, true).is_err());
    let data = root.join("workspaces").join(&workspace.data_id);
    let moved = data.with_extension("moved");
    fs::rename(&data, &moved).unwrap();
    symlink(&moved, &data).unwrap();
    assert!(provision(&root, &root_id, &workspace, &operation, true).is_err());
    assert_eq!(storage::identity(&moved).unwrap(), receipt);
    assert!(moved.join("owner.json").exists());
}

#[test]
fn journal_replay_recovers_a_committed_intent_with_an_older_snapshot() {
    let fixture = Fixture::new();
    let mut store = Store::open(&fixture.root).unwrap();
    let old_snapshot = fs::read(fixture.root.join("registry.json")).unwrap();
    store.commit(store.state.clone()).unwrap();
    fs::write(fixture.root.join("registry.json"), old_snapshot).unwrap();
    drop(store);
    let store = Store::open(&fixture.root).unwrap();
    assert_eq!(store.state.sequence, 1);
    assert!(Store::open(&fixture.root).is_err());
}

#[test]
fn compaction_after_a_lagging_snapshot_leaves_the_profile_openable() {
    let fixture = Fixture::new();
    let registry = fixture.root.join("registry.json");
    let mut store = Store::open(&fixture.root).expect("open the profile");
    let old_snapshot = fs::read(&registry).expect("snapshot");
    store.commit(store.state.clone()).expect("commit");
    // A crash between the append and the snapshot write.
    fs::write(&registry, old_snapshot).expect("leave the snapshot behind");
    drop(store);
    let mut store = Store::open(&fixture.root).expect("a lagging snapshot opens");
    let expected = store.state.clone();
    // The next commit compacts, then crashes before it appends.
    store.compact();
    drop(store);
    let reopened = Store::open(&fixture.root).expect("reopen after the compaction");
    assert_eq!(reopened.state, expected);
    assert_eq!(reopened.state.sequence, 1);
}

/// A registered operation's ID, for commits that change its free-form context.
fn registered_operation(fixture: &Fixture) -> String {
    let engine = Engine::open(&fixture.root).expect("open the profile");
    let operation = fixture.reserve(&engine);
    drop(engine);
    operation.id
}

/// Commits `count` changes of about `payload` bytes each.
fn commit_payloads(store: &mut Store, operation: &str, count: usize, mut after: impl FnMut()) {
    const PAYLOAD: usize = 128 * 1024;
    for index in 0..count {
        let mut state = store.state.clone();
        let fill = if index % 2 == 0 { "a" } else { "b" };
        state
            .operations
            .get_mut(operation)
            .expect("registered operation")
            .failure_context
            .insert("report".into(), Value::String(fill.repeat(PAYLOAD)));
        store.commit(state).expect("commit");
        after();
    }
}

#[test]
fn compaction_bounds_the_journal_by_its_checkpoint_and_keeps_one_replaced_segment() {
    let fixture = Fixture::new();
    let operation = registered_operation(&fixture);
    let journal = fixture.root.join("journal.jsonl");
    let previous = fixture.root.join("journal.previous.jsonl");
    let mut store = Store::open(&fixture.root).expect("open the profile");
    let first = store.state.sequence;
    let commits = 40;
    // The checkpoint, the tail it allows and the delta that crossed it.
    let bound = 2 * storage::MIN_JOURNAL_TAIL as u64 + 3 * 128 * 1024;
    commit_payloads(&mut store, &operation, commits, || {
        let size = fs::metadata(&journal).expect("journal").len();
        assert!(size <= bound, "journal grew to {size} bytes");
    });
    let expected = store.state.clone();
    drop(store);
    // A newer segment replaced the first one; neither is ever read.
    assert!(previous.is_file());
    fs::write(&previous, b"not a journal").expect("damage the kept segment");
    assert_eq!(
        Store::snapshot(&fixture.root).expect("read the profile"),
        expected
    );
    let reopened = Store::open(&fixture.root).expect("reopen the profile");
    assert_eq!(reopened.state, expected);
    assert_eq!(reopened.state.sequence, first + commits as u64);
    drop(reopened);
    // The opening checkpoint is still checksummed against its predecessor.
    let text = fs::read_to_string(&journal).expect("journal");
    let damaged = text.replacen("\"previous\":\"", "\"previous\":\"0", 1);
    fs::write(&journal, damaged).expect("damage the checkpoint");
    assert_eq!(
        Store::open(&fixture.root).err().expect("refused").code,
        "corrupt_journal"
    );
}

#[test]
fn a_segment_that_cannot_be_kept_neither_blocks_commits_nor_compaction() {
    let fixture = Fixture::new();
    let operation = registered_operation(&fixture);
    let journal = fixture.root.join("journal.jsonl");
    let mut store = Store::open(&fixture.root).expect("open the profile");
    // The kept segment's path is taken by a directory, so it cannot be kept.
    let previous = fixture.root.join("journal.previous.jsonl");
    fs::create_dir(&previous).expect("block the kept segment");
    commit_payloads(&mut store, &operation, 40, || {});
    let size = fs::metadata(&journal).expect("journal").len();
    let bound = 2 * storage::MIN_JOURNAL_TAIL as u64 + 3 * 128 * 1024;
    assert!(size <= bound, "journal grew to {size} bytes");
    assert!(previous.is_dir());
    let expected = store.state.clone();
    drop(store);
    assert_eq!(Store::open(&fixture.root).expect("reopen").state, expected);
}

#[test]
fn opening_removes_files_interrupted_state_writes_left_behind() {
    let fixture = Fixture::new();
    drop(Store::open(&fixture.root).expect("open the profile"));
    let left = [
        "journal.0123456789abcdef0123456789abcdef.pending",
        "journal.previous.0123456789abcdef0123456789abcdef.pending",
        "registry.0123456789abcdef0123456789abcdef.pending",
    ];
    for name in left {
        fs::write(fixture.root.join(name), b"partial").expect("leftover");
    }
    fs::write(fixture.root.join("other.pending"), b"kept").expect("unrelated file");
    drop(Store::open(&fixture.root).expect("reopen"));
    for name in left {
        assert!(!fixture.root.join(name).exists(), "{name}");
    }
    assert!(fixture.root.join("other.pending").exists());
}

#[test]
fn corrupt_missing_or_newer_state_never_becomes_an_empty_registry() {
    for file in ["format.json", "registry.json", "journal.jsonl"] {
        let fixture = Fixture::new();
        drop(Store::open(&fixture.root).unwrap());
        fs::write(fixture.root.join(file), b"corrupt sensitive-value").unwrap();
        let error = Store::open(&fixture.root).err().unwrap();
        assert!(!error.to_string().contains("sensitive-value"));
    }
    for file in ["format.json", "registry.json", "journal.jsonl"] {
        let fixture = Fixture::new();
        drop(Store::open(&fixture.root).unwrap());
        fs::remove_file(fixture.root.join(file)).unwrap();
        assert!(Store::open(&fixture.root).is_err());
    }
    let fixture = Fixture::new();
    drop(Store::open(&fixture.root).unwrap());
    let path = fixture.root.join("format.json");
    let mut value: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    value["version"] = serde_json::json!(99);
    fs::write(path, value.to_string()).unwrap();
    assert_eq!(
        Store::open(&fixture.root).err().unwrap().code,
        "state_version"
    );
}

#[test]
fn unsupported_profile_is_preserved_before_workspace_storage_is_created() {
    let fixture = Fixture::new();
    drop(Store::open(&fixture.root).unwrap());
    let path = fixture.root.join("format.json");
    let mut format: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    format["version"] = serde_json::json!(4);
    fs::write(&path, format.to_string()).unwrap();
    let files = ["format.json", "registry.json", "journal.jsonl"];
    let before = files.map(|file| fs::read(fixture.root.join(file)).unwrap());
    fs::remove_dir(fixture.root.join("workspaces")).unwrap();
    assert_eq!(
        Store::open(&fixture.root).err().unwrap().code,
        "state_version"
    );
    assert!(!fixture.root.join("workspaces").exists());
    assert_eq!(
        files.map(|file| fs::read(fixture.root.join(file)).unwrap()),
        before
    );
    assert_eq!(
        fs::read_to_string(fixture.checkout.join("sentinel")).unwrap(),
        "user changes"
    );
}

#[test]
fn incomplete_journal_tail_and_modified_records_refuse_mutation() {
    for mode in 0..3 {
        let fixture = Fixture::new();
        drop(Store::open(&fixture.root).unwrap());
        let path = fixture.root.join("journal.jsonl");
        let mut bytes = fs::read(&path).unwrap();
        if mode == 0 {
            bytes.pop();
        } else if mode == 1 {
            bytes.extend_from_slice(b"{}\n");
        } else {
            let text = String::from_utf8(bytes).unwrap();
            bytes = text
                .replace("\"sequence\":0", "\"sequence\":1")
                .into_bytes();
        }
        fs::write(path, bytes).unwrap();
        assert!(Store::open(&fixture.root).is_err());
    }
}

#[cfg(unix)]
#[test]
fn private_files_reject_symlinks_public_modes_and_failed_writes_poison_mutations() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let fixture = Fixture::new();
    let mut store = Store::open(&fixture.root).unwrap();
    let snapshot = fixture.root.join("registry.json");
    let journal = fixture.root.join("journal.jsonl");
    let original = fs::read(&snapshot).unwrap();
    fs::remove_file(&snapshot).unwrap();
    let foreign = fixture.project.join("foreign");
    fs::write(&foreign, "untouched").unwrap();
    symlink(&foreign, &snapshot).unwrap();
    // A commit appends to the journal only; compaction and reads refuse the
    // symlinked snapshot without following it.
    store.commit(store.state.clone()).unwrap();
    store.compact();
    assert_eq!(fs::read_to_string(&foreign).unwrap(), "untouched");
    assert_eq!(
        Store::snapshot(&fixture.root).unwrap_err().code,
        "state_file"
    );
    fs::remove_file(&snapshot).unwrap();
    storage::atomic(&snapshot, &original).unwrap();
    // A failed journal write poisons the writer and publishes nothing.
    fs::set_permissions(&journal, fs::Permissions::from_mode(0o400)).unwrap();
    assert!(store.commit(store.state.clone()).is_err());
    assert!(store.poisoned);
    assert_eq!(store.state.sequence, 1, "the refused commit is not applied");
    assert_eq!(
        store.commit(store.state.clone()).unwrap_err().code,
        "recovery_required"
    );
    fs::set_permissions(&journal, fs::Permissions::from_mode(0o600)).unwrap();
    drop(store);
    assert_eq!(Store::open(&fixture.root).unwrap().state.sequence, 1);
    fs::set_permissions(&snapshot, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(Store::open(&fixture.root).is_err());
    fs::set_permissions(&fixture.root, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        Store::open(&fixture.root).err().unwrap().code,
        "private_permissions"
    );
}

#[test]
fn state_capacity_and_replaced_root_preserve_existing_records() {
    let fixture = Fixture::new();
    let mut store = Store::open(&fixture.root).unwrap();
    fs::write(fixture.root.join("journal.jsonl"), vec![b' '; MAX_STATE]).unwrap();
    assert_eq!(
        store.commit(store.state.clone()).unwrap_err().code,
        "journal_limit"
    );
    fs::write(
        fixture.root.join("journal.jsonl"),
        vec![b' '; MAX_STATE + 1],
    )
    .unwrap();
    assert_eq!(
        storage::read(&fixture.root.join("journal.jsonl"))
            .unwrap_err()
            .code,
        "state_limit"
    );
    fs::rename(&fixture.root, fixture.root.with_extension("old")).unwrap();
    fs::create_dir(&fixture.root).unwrap();
    assert_eq!(
        store.commit(store.state.clone()).unwrap_err().code,
        "path_replaced"
    );
}

#[test]
fn shutdown_rejects_active_work_and_preserves_stopped_workspaces() {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    let op = fixture.reserve(&engine);
    // Unfinished owned work holds the owner and names itself as a blocker.
    assert!(engine.pins.busy());
    assert_eq!(engine.blockers().unwrap()["owned_work"], true);
    assert_eq!(
        engine.dispatch(Action::Ping).unwrap()["protocol"],
        IPC_VERSION
    );
    engine.work(&op.id, &op.generation_id, false).unwrap();
    assert!(!engine.pins.busy());
    let blockers = engine.blockers().unwrap();
    assert_eq!(blockers["owned_work"], false);
    assert_eq!(blockers["retained_workspaces"], 2);
    // A draining owner refuses new registrations already in its dispatch.
    engine
        .stopping
        .store(true, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(
        engine
            .reserve(
                "other".into(),
                &fixture.project,
                &fixture.checkout,
                &id().unwrap()
            )
            .unwrap_err()
            .code,
        "manager_stopping"
    );
}

#[test]
fn interrupted_cancellation_and_request_aliases_survive_manager_restart() {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    let op = fixture.reserve(&engine);
    let alias = id().unwrap();
    engine
        .reserve("acme".into(), &fixture.project, &fixture.checkout, &alias)
        .unwrap();
    drop(engine);
    let engine = fixture.engine();
    assert_eq!(
        engine
            .dispatch(Action::Operation {
                operation: alias.clone()
            })
            .unwrap()["operation"]["id"],
        op.id
    );
    assert_eq!(
        engine
            .reserve(
                "different".into(),
                &fixture.project,
                &fixture.checkout,
                &alias
            )
            .unwrap_err()
            .code,
        "request_conflict"
    );
    engine
        .dispatch(Action::cancel(
            op.id.clone(),
            Some(op.generation_id.clone()),
        ))
        .unwrap();
    let recovered = engine
        .dispatch(Action::Recover {
            operation: op.id.clone(),
            generation: op.generation_id.clone(),
            settle_compose_creation: false,
        })
        .unwrap();
    assert_eq!(recovered["operation"]["phase"], "cancelled");
    assert!(recovered["workspace"]["data_receipt"].is_null());
}

#[test]
fn independent_workspace_locks_and_pending_capacity_are_bounded() {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    let root = engine
        .reserve(
            "main".into(),
            &fixture.project,
            &fixture.project,
            &id().unwrap(),
        )
        .unwrap()
        .0;
    engine.work(&root.id, &root.generation_id, false).unwrap();
    let mut operations = Vec::new();
    for index in 0..9 {
        let checkout = fixture.checkout.with_file_name(format!("checkout-{index}"));
        fs::create_dir(&checkout).unwrap();
        let result = engine.reserve(
            format!("workspace-{index}"),
            &fixture.project,
            &checkout,
            &id().unwrap(),
        );
        if index == 8 {
            assert_eq!(result.unwrap_err().code, "operation_capacity");
        } else {
            operations.push(result.unwrap().0);
        }
    }
    let handles: Vec<_> = operations
        .into_iter()
        .map(|op| {
            let engine = Arc::clone(&engine);
            std::thread::spawn(move || engine.work(&op.id, &op.generation_id, false).unwrap())
        })
        .collect();
    for handle in handles {
        handle.join().unwrap();
    }
    assert!(
        engine.dispatch(Action::List { removed: false }).unwrap()["workspaces"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["state"] == "stopped")
    );
}

#[test]
fn generated_ids_have_portable_boundaries() {
    let one = id().unwrap();
    let two = id().unwrap();
    assert!(valid_id(&one));
    assert!(valid_id(&two));
    assert_ne!(one, two);
    assert!(!valid_id(&"X".repeat(32)));
}
