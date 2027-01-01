//! Retirement, exact reset and checkout deletion across injected manager-loss windows.

use super::super::{engine::Engine, model::*, storage};
use assert_fs::TempDir;
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

struct Fixture {
    _directory: TempDir,
    root: PathBuf,
    project: PathBuf,
    engine: Option<Arc<Engine>>,
}

impl Fixture {
    fn new() -> Self {
        let directory = TempDir::new().unwrap();
        let root = directory.path().join("state");
        let project = directory.path().join("project");
        fs::create_dir(&project).unwrap();
        let engine = Some(Arc::new(Engine::open(&root).unwrap()));
        Self {
            _directory: directory,
            root,
            project,
            engine,
        }
    }
    fn engine(&self) -> &Arc<Engine> {
        self.engine.as_ref().unwrap()
    }
    fn checkout(&self, name: &str) -> PathBuf {
        let path = self.root.parent().unwrap().join(name);
        fs::create_dir(&path).unwrap();
        fs::write(path.join("sentinel"), "user changes").unwrap();
        path
    }
    fn attach(&self, name: &str, checkout: &Path) -> String {
        let (op, _) = self
            .engine()
            .reserve(name.into(), &self.project, checkout, &id().unwrap())
            .unwrap();
        self.engine()
            .work(&op.id, &op.generation_id, false)
            .unwrap();
        op.workspace_id
    }
    fn data(&self, workspace: &str) -> PathBuf {
        self.root.join("workspaces").join(workspace)
    }
    fn call(&self, action: Action) -> Result<Value> {
        self.engine().dispatch(action)
    }
    /// Simulates manager loss: the old owner's threads end and a new manager opens the root.
    fn restart(&mut self) {
        super::super::engine::release(self.engine.take().unwrap());
        self.engine = Some(Arc::new(Engine::open(&self.root).unwrap()));
    }
    fn crash_at(&self, point: &str) {
        *self.engine().crash.lock().unwrap() = Some(point.into());
    }
    fn wait_crash(&self, point: &str) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.engine().crash.lock().unwrap().as_deref() != Some(&format!("hit:{point}")) {
            assert!(
                Instant::now() < deadline,
                "crash point {point} was not reached"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    fn settle(&self, operation: &str) -> Value {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let value = self
                .call(Action::Operation {
                    operation: operation.into(),
                })
                .unwrap();
            if !matches!(
                value["operation"]["phase"].as_str(),
                Some("accepted" | "effect_pending")
            ) && value["forget_pending"] != true
            {
                return value;
            }
            assert!(Instant::now() < deadline, "cleanup did not settle: {value}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    fn reset(&self, workspace: &str, confirm: Option<&str>) -> Result<Value> {
        self.call(Action::DataReset {
            workspace: workspace.into(),
            confirm: confirm.map(str::to_owned),
            request_id: id().unwrap(),
        })
    }
    fn recover(&self, operation: &Value) -> Result<Value> {
        self.call(Action::Recover {
            operation: operation["operation"]["id"].as_str().unwrap().into(),
            generation: operation["operation"]["generation_id"]
                .as_str()
                .unwrap()
                .into(),
            settle_compose_creation: false,
        })
    }
}

fn populate(data: &Path, label: &str) {
    for root in ["data", "config", "cache"] {
        fs::write(data.join(root).join("value"), label).unwrap();
    }
    fs::create_dir_all(data.join("data/nested/deeper")).unwrap();
    fs::write(data.join("data/nested/deeper/file"), label).unwrap();
}

#[test]
fn removal_accepts_names_addresses_and_ids_and_identifies_retired_records() {
    let f = Fixture::new();
    for selector in ["trial", "project#trial"] {
        let workspace = f.attach("trial", &f.checkout(selector));
        let removed = f
            .call(Action::Remove {
                workspace: selector.into(),
                delete_checkout: false,
                discard_changes: false,
                confirm: None,
                request_id: id().unwrap(),
            })
            .unwrap();
        assert_eq!(removed["workspace"]["id"], workspace);
        for retired_selector in ["trial", "project#trial", workspace.as_str()] {
            let error = f
                .call(Action::Remove {
                    workspace: retired_selector.into(),
                    delete_checkout: false,
                    discard_changes: false,
                    confirm: None,
                    request_id: id().unwrap(),
                })
                .unwrap_err();
            assert_eq!(error.code, "workspace_removed");
            assert!(
                error
                    .message
                    .contains(&format!("hub workspace remove -w {workspace} --forget"))
            );
        }
        let forgotten = f
            .call(Action::Forget {
                workspace: selector.into(),
            })
            .unwrap();
        assert_eq!(forgotten["workspace_id"], workspace);
    }
}

#[test]
fn forgetting_reused_names_requires_an_exact_id() {
    let f = Fixture::new();
    let first = f.attach("trial", &f.checkout("first"));
    f.call(Action::Remove {
        workspace: first.clone(),
        delete_checkout: false,
        discard_changes: false,
        confirm: None,
        request_id: id().unwrap(),
    })
    .unwrap();
    let second = f.attach("trial", &f.checkout("second"));
    for selector in ["trial", "project#trial"] {
        assert_eq!(
            f.call(Action::Forget {
                workspace: selector.into()
            })
            .unwrap_err()
            .code,
            "workspace_selection"
        );
    }
    // Ordinary removal still chooses the live registration over the retired one.
    let removed = f
        .call(Action::Remove {
            workspace: "project#trial".into(),
            delete_checkout: false,
            discard_changes: false,
            confirm: None,
            request_id: id().unwrap(),
        })
        .unwrap();
    assert_eq!(removed["workspace"]["id"], second);
    for selector in ["trial", "project#trial"] {
        assert_eq!(
            f.call(Action::Remove {
                workspace: selector.into(),
                delete_checkout: false,
                discard_changes: false,
                confirm: None,
                request_id: id().unwrap(),
            })
            .unwrap_err()
            .code,
            "workspace_selection"
        );
        assert_eq!(
            f.call(Action::Forget {
                workspace: selector.into()
            })
            .unwrap_err()
            .code,
            "workspace_selection"
        );
    }
    f.call(Action::Forget { workspace: first }).unwrap();
    assert_eq!(
        f.call(Action::Status { workspace: second }).unwrap()["state"],
        "removed"
    );
}

#[test]
fn a_selector_without_one_workspace_says_why() {
    let f = Fixture::new();
    let status = |selector: &str| {
        f.call(Action::Status {
            workspace: selector.into(),
        })
    };
    let retire = |workspace: &str| {
        f.call(Action::Remove {
            workspace: workspace.into(),
            delete_checkout: false,
            discard_changes: false,
            confirm: None,
            request_id: id().unwrap(),
        })
        .unwrap();
    };
    let unknown = status("trial").unwrap_err();
    assert_eq!(unknown.code, "workspace_not_found");
    assert!(unknown.message.contains("\"trial\""), "{unknown}");

    let first = f.attach("trial", &f.checkout("first"));
    retire(&first);
    for selector in ["trial", "project#trial"] {
        let removed = status(selector).unwrap_err();
        assert_eq!(removed.code, "workspace_removed");
        assert!(removed.message.contains(&first), "{removed}");
        assert_eq!(removed.context["matches"][0]["workspace_id"], first);
    }

    // A live workspace that reuses the name is selected over the removed one.
    let second = f.attach("trial", &f.checkout("second"));
    assert_eq!(status("trial").unwrap()["id"], second);
    // Forgetting never chooses between them.
    let several = f
        .call(Action::Forget {
            workspace: "trial".into(),
        })
        .unwrap_err();
    assert_eq!(several.code, "workspace_selection");
    assert!(
        several.message.contains(&format!("{second} (registered)")),
        "{several}"
    );
    assert!(
        several.message.contains(&format!("{first} (removed)")),
        "{several}"
    );

    retire(&second);
    let several = status("trial").unwrap_err();
    assert_eq!(several.code, "workspace_selection");
    assert_eq!(several.context["matches"].as_array().unwrap().len(), 2);
    assert_eq!(status(&first).unwrap()["state"], "removed");
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "One lifecycle verifies retirement, retry identity, name reuse and resource preservation across a manager restart"
)]
fn retirement_frees_name_and_checkout_while_keeping_every_resource() {
    let mut f = Fixture::new();
    let a_checkout = f.checkout("a");
    let b_checkout = f.checkout("b");
    let a = f.attach("acme", &a_checkout);
    let b = f.attach("beta", &b_checkout);
    populate(&f.data(&a), "a");
    let request = id().unwrap();
    let remove = |request: &str, delete_checkout: bool| Action::Remove {
        discard_changes: false,
        workspace: "acme".into(),
        delete_checkout,
        confirm: None,
        request_id: request.into(),
    };
    let removed = f.call(remove(&request, false)).unwrap();
    assert_eq!(removed["operation"]["phase"], "succeeded");
    assert_eq!(removed["workspace"]["state"], "removed");
    assert_eq!(removed["workspace"]["removal"]["checkout"], "retained");
    // A retry returns the recorded operation; other arguments conflict.
    assert_eq!(
        f.call(remove(&request, false)).unwrap()["operation"]["id"],
        request.as_str()
    );
    assert_eq!(
        f.call(remove(&request, true)).unwrap_err().code,
        "request_conflict"
    );
    assert_eq!(
        f.call(Action::Status {
            workspace: "acme".into()
        })
        .unwrap_err()
        .code,
        "workspace_removed"
    );
    let tombstone = f
        .call(Action::Status {
            workspace: a.clone(),
        })
        .unwrap();
    assert_eq!(tombstone["state"], "removed");
    assert_eq!(
        f.call(Action::TargetInputs {
            workspace: a.clone(),
            targets: vec!["worker".into()],
            config: None,
        })
        .unwrap_err()
        .code,
        "workspace_removed"
    );
    assert_eq!(
        f.call(Action::Remove {
            workspace: a.clone(),
            delete_checkout: false,
            discard_changes: false,
            confirm: None,
            request_id: id().unwrap(),
        })
        .unwrap_err()
        .code,
        "workspace_removed"
    );
    let listed = f.call(Action::List { removed: true }).unwrap();
    let active = listed["workspaces"].as_array().unwrap();
    assert_eq!(active.len(), 2);
    assert!(active.iter().any(|workspace| workspace["name"] == "main"));
    assert_eq!(listed["tombstones"][0]["id"], a.as_str());
    // Removed-workspace records are built only when asked for.
    let live = f.call(Action::List { removed: false }).unwrap();
    assert_eq!(live["workspaces"], listed["workspaces"]);
    assert_eq!(live["tombstones"], serde_json::json!([]));
    // The name and checkout are free; the old data keeps its own identity.
    let again = f.attach("acme", &a_checkout);
    assert_ne!(again, a);
    assert_eq!(
        fs::read_to_string(f.data(&a).join("data/value")).unwrap(),
        "a"
    );
    assert_eq!(
        fs::read_to_string(a_checkout.join("sentinel")).unwrap(),
        "user changes"
    );
    f.restart();
    assert_eq!(
        f.call(Action::Status {
            workspace: b.clone()
        })
        .unwrap()["state"],
        "stopped"
    );
    assert_eq!(
        f.call(Action::Status { workspace: a }).unwrap()["state"],
        "removed"
    );
    assert_eq!(
        f.call(Action::Remove {
            workspace: "beta".into(),
            delete_checkout: true,
            discard_changes: false,
            confirm: None,
            request_id: id().unwrap(),
        })
        .unwrap_err()
        .code,
        "checkout_borrowed"
    );
}

#[test]
#[cfg(unix)]
fn data_reset_deletes_only_the_confirmed_inventory() {
    let f = Fixture::new();
    let a = f.attach("acme", &f.checkout("a"));
    let b = f.attach("beta", &f.checkout("b"));
    populate(&f.data(&a), "a");
    populate(&f.data(&b), "b");
    // A symlink is deleted as an entry; its target in workspace B is untouched.
    std::os::unix::fs::symlink(
        f.data(&b).join("data/value"),
        f.data(&a).join("data/neighbor"),
    )
    .unwrap();
    let identities: Vec<_> = ["data", "config", "cache"]
        .iter()
        .map(|root| storage::identity(&f.data(&a).join(root)).unwrap())
        .collect();
    let plan = f.reset("acme", None).unwrap();
    assert_eq!(plan["confirmation_required"], true);
    assert_eq!(plan["targets"]["data"]["entries"], 3);
    assert_eq!(plan["targets"]["temporary"]["generations"], 0);
    let digest = plan["digest"].as_str().unwrap().to_owned();
    // The confirmed digest no longer matches once the inventory changes.
    fs::write(f.data(&a).join("cache/late"), "late").unwrap();
    assert_eq!(
        f.reset("acme", Some(&digest)).unwrap_err().code,
        "inventory_changed"
    );
    let plan = f.reset("acme", None).unwrap();
    let operation = f
        .reset("acme", Some(plan["digest"].as_str().unwrap()))
        .unwrap();
    let done = f.settle(operation["operation"]["id"].as_str().unwrap());
    assert_eq!(done["operation"]["phase"], "succeeded", "{done}");
    assert_eq!(
        done["operation"]["cleanup"]["results"]["cache"]["deleted"],
        2
    );
    for (root, identity) in ["data", "config", "cache"].iter().zip(identities) {
        let path = f.data(&a).join(root);
        assert_eq!(fs::read_dir(&path).unwrap().count(), 0);
        assert_eq!(storage::identity(&path).unwrap(), identity);
    }
    assert_eq!(
        fs::read_to_string(f.data(&b).join("data/value")).unwrap(),
        "b"
    );
    assert_eq!(
        fs::read_to_string(f.data(&b).join("data/nested/deeper/file")).unwrap(),
        "b"
    );
    // A retired workspace's retained data stays resettable by its exact ID only.
    populate(&f.data(&a), "a");
    f.call(Action::Remove {
        workspace: "acme".into(),
        delete_checkout: false,
        discard_changes: false,
        confirm: None,
        request_id: id().unwrap(),
    })
    .unwrap();
    assert_eq!(f.reset("acme", None).unwrap_err().code, "workspace_removed");
    let plan = f.reset(&a, None).unwrap();
    let operation = f.reset(&a, Some(plan["digest"].as_str().unwrap())).unwrap();
    let done = f.settle(operation["operation"]["id"].as_str().unwrap());
    assert_eq!(done["operation"]["phase"], "succeeded");
    assert_eq!(done["workspace"]["state"], "removed");
    assert_eq!(fs::read_dir(f.data(&a).join("data")).unwrap().count(), 0);
}

#[test]
fn interrupted_reset_resumes_only_through_explicit_recovery() {
    for point in ["reset_before_effects", "reset_after_files"] {
        let mut f = Fixture::new();
        let a = f.attach("acme", &f.checkout("a"));
        let b = f.attach("beta", &f.checkout("b"));
        populate(&f.data(&a), "a");
        populate(&f.data(&b), "b");
        let plan = f.reset("acme", None).unwrap();
        f.crash_at(point);
        let operation = f
            .reset("acme", Some(plan["digest"].as_str().unwrap()))
            .unwrap();
        f.wait_crash(point);
        f.restart();
        let id = operation["operation"]["id"].as_str().unwrap();
        let listed = f.call(Action::Recovery).unwrap();
        assert_eq!(listed["operations"][0]["id"], id);
        let interrupted = f
            .call(Action::Operation {
                operation: id.into(),
            })
            .unwrap();
        assert_eq!(interrupted["operation"]["phase"], "recovery_required");
        // The unfinished cleanup holds the workspace against other removals.
        assert_eq!(
            f.call(Action::Remove {
                workspace: "acme".into(),
                delete_checkout: false,
                discard_changes: false,
                confirm: None,
                request_id: crate::workspaces::model::id().unwrap(),
            })
            .unwrap_err()
            .code,
            "cleanup_pending"
        );
        let mut stale = operation.clone();
        stale["operation"]["generation_id"] = crate::workspaces::model::id().unwrap().into();
        assert_eq!(f.recover(&stale).unwrap_err().code, "stale_generation");
        f.recover(&operation).unwrap();
        let done = f.settle(id);
        assert_eq!(done["operation"]["phase"], "succeeded", "{done}");
        let data = &done["operation"]["cleanup"]["results"]["data"];
        if point == "reset_after_files" {
            assert_eq!(data["deleted"], 0);
            assert_eq!(data["absent"], 2);
        } else {
            assert_eq!(data["deleted"], 2);
        }
        assert_eq!(fs::read_dir(f.data(&a).join("data")).unwrap().count(), 0);
        assert_eq!(
            fs::read_to_string(f.data(&b).join("data/value")).unwrap(),
            "b"
        );
    }
}

#[test]
fn replaced_entries_and_cancellation_keep_partial_results_retryable() {
    let mut f = Fixture::new();
    let a = f.attach("acme", &f.checkout("a"));
    populate(&f.data(&a), "a");
    let plan = f.reset("acme", None).unwrap();
    f.crash_at("reset_before_effects");
    let operation = f
        .reset("acme", Some(plan["digest"].as_str().unwrap()))
        .unwrap();
    f.wait_crash("reset_before_effects");
    f.restart();
    // An inventoried file replaced after confirmation is not the confirmed entry.
    let value = f.data(&a).join("config/value");
    fs::remove_file(&value).unwrap();
    fs::write(&value, "replacement").unwrap();
    f.recover(&operation).unwrap();
    let done = f.settle(operation["operation"]["id"].as_str().unwrap());
    assert_eq!(done["operation"]["phase"], "failed");
    assert_eq!(done["operation"]["detail"], "reset_partial");
    assert_eq!(
        done["operation"]["cleanup"]["results"]["config"]["failed"][0],
        "path_replaced"
    );
    assert_eq!(fs::read_to_string(&value).unwrap(), "replacement");
    assert_eq!(fs::read_dir(f.data(&a).join("data")).unwrap().count(), 0);
    // Cancellation before effects deletes nothing and is reported as such.
    let plan = f.reset("acme", None).unwrap();
    f.crash_at("reset_before_effects");
    let operation = f
        .reset("acme", Some(plan["digest"].as_str().unwrap()))
        .unwrap();
    f.wait_crash("reset_before_effects");
    f.restart();
    f.call(Action::cancel(
        operation["operation"]["id"].as_str().unwrap(),
        operation["operation"]["generation_id"]
            .as_str()
            .map(str::to_owned),
    ))
    .unwrap();
    f.recover(&operation).unwrap();
    let done = f.settle(operation["operation"]["id"].as_str().unwrap());
    assert_eq!(done["operation"]["phase"], "cancelled");
    assert_eq!(fs::read_to_string(&value).unwrap(), "replacement");
    // A fresh plan retries what remains.
    let plan = f.reset("acme", None).unwrap();
    assert_eq!(plan["targets"]["config"]["entries"], 1);
    let operation = f
        .reset("acme", Some(plan["digest"].as_str().unwrap()))
        .unwrap();
    let done = f.settle(operation["operation"]["id"].as_str().unwrap());
    assert_eq!(done["operation"]["phase"], "succeeded");
    assert!(!value.exists());
}

/// Inventory identities persist from confirmation to effect, so they need
/// evidence that outlives a reused inode number.
mod identity {
    use super::super::{inventoried_identity, remove_entry};
    use super::*;

    fn born(nanoseconds: u64) -> Identity {
        Identity {
            device: 1,
            inode: 2,
            volume: None,
            birth: std::num::NonZeroU64::new(nanoseconds),
        }
    }

    #[test]
    fn matches_compares_birth_times_only_when_both_sides_have_one() {
        let original = born(100);
        assert!(original.matches(&born(100)));
        // A recreated entry at the reused inode differs only in its birth time.
        assert!(!original.matches(&born(101)));
        // Runtime guards keep their device-and-inode comparison without one.
        let unborn = Identity {
            birth: None,
            ..born(100)
        };
        assert!(original.matches(&unborn) && unborn.matches(&original));
        assert!(!original.matches(&Identity {
            inode: 3,
            ..born(100)
        }));
        assert!(original.matches(&Identity::default()));
    }

    #[test]
    fn verifiable_needs_a_set_identity_and_a_birth_time_on_every_host() {
        assert!(born(100).verifiable());
        // An unset identity constrains nothing at runtime but never confirms a deletion.
        assert!(!Identity::default().verifiable());
        // A volume UUID names the volume, not the entry: macOS volumes other
        // than APFS, such as NFS or exFAT, can hand a freed inode number on.
        for volume in [None, Some([7; 16])] {
            let unborn = Identity {
                volume,
                birth: None,
                ..born(100)
            };
            assert!(!unborn.verifiable());
        }
    }

    #[test]
    fn inventories_written_without_birth_times_still_decode() {
        let older: Identity = serde_json::from_str(r#"{"device":1,"inode":2}"#).unwrap();
        assert_eq!(older.birth, None);
        assert_eq!(
            serde_json::to_string(&older).unwrap(),
            r#"{"device":1,"inode":2}"#
        );
        let current = serde_json::to_string(&born(100)).unwrap();
        assert_eq!(current, r#"{"device":1,"inode":2,"birth":100}"#);
        assert_eq!(
            serde_json::from_str::<Identity>(&current).unwrap(),
            born(100)
        );
        // A zero birth time, which some file systems report, is unavailable.
        assert_eq!(Identity::birth_of(std::time::UNIX_EPOCH), None);
        assert!(serde_json::from_str::<Identity>(r#"{"device":1,"inode":2,"birth":0}"#).is_err());
        let moment = std::time::UNIX_EPOCH + Duration::new(1_700_000_000, 5);
        assert_eq!(
            Identity::birth_of(moment).map(std::num::NonZeroU64::get),
            Some(1_700_000_000_000_000_005)
        );
    }

    #[test]
    fn an_entry_recreated_at_its_inventoried_identity_is_kept() {
        let directory = TempDir::new().unwrap();
        let path = directory.path().join("value");
        fs::write(&path, "confirmed").unwrap();
        let recorded = match inventoried_identity(&path) {
            Ok((recorded, false)) => recorded,
            Ok((_, true)) => panic!("a file inventoried as a directory"),
            Err(error) => {
                // A file system without birth times refuses before confirmation.
                // APFS reports them, so macOS test folders always have one.
                #[cfg(target_os = "macos")]
                panic!("APFS reports birth times: {error:?}");
                #[cfg(not(target_os = "macos"))]
                {
                    assert_eq!(error.code, "identity_unverifiable");
                    return;
                }
            }
        };
        let birth = recorded
            .birth
            .expect("inventoried entries carry a birth time");
        // The same inode with another birth time is a recreated entry.
        let recreated = Identity {
            birth: birth.checked_add(1),
            ..recorded.clone()
        };
        let error = remove_entry(directory.path(), "value", &recreated, false).unwrap_err();
        assert_eq!(error.code, "path_replaced");
        assert_eq!(fs::read_to_string(&path).unwrap(), "confirmed");
        // An inventory recorded without a birth time cannot confirm, even with
        // the volume UUID macOS records.
        let older = Identity {
            birth: None,
            ..recorded.clone()
        };
        let error = remove_entry(directory.path(), "value", &older, false).unwrap_err();
        assert_eq!(error.code, "identity_unverifiable");
        assert_eq!(fs::read_to_string(&path).unwrap(), "confirmed");
        // Remove-then-write gives the path a new entry, even at a reused inode.
        // Linux stamps birth times from a clock that advances once per tick;
        // recreation within the same tick is the documented residual limit.
        let recorded = inventoried_identity(&path).unwrap().0;
        std::thread::sleep(Duration::from_millis(50));
        fs::remove_file(&path).unwrap();
        fs::write(&path, "replacement").unwrap();
        let error = remove_entry(directory.path(), "value", &recorded, false).unwrap_err();
        assert_eq!(error.code, "path_replaced");
        assert_eq!(fs::read_to_string(&path).unwrap(), "replacement");
        // The confirmed entry itself is deleted.
        let current = inventoried_identity(&path).unwrap().0;
        assert!(remove_entry(directory.path(), "value", &current, false).unwrap());
        assert!(!path.exists());
    }
}

mod git {
    use super::*;
    use canonic_hub_checkout::test_support::{Fixture as Repository, git};

    #[test]
    fn forgetting_deleted_history_preserves_a_reused_checkout_path() {
        for selected in [false, true] {
            let f = Fixture::new();
            let repository = Repository::new();
            let old = create(&f, &repository, "alpha");
            let preview = remove(&f, None).unwrap();
            let started = remove(&f, preview["digest"].as_str()).unwrap();
            let done = f.settle(started["operation"]["id"].as_str().unwrap());
            assert_eq!(done["workspace"]["removal"]["checkout"], "deleted");
            let path = repository.path("alpha");
            let (replacement, _) = f
                .engine()
                .reserve_git(
                    "alpha".into(),
                    &repository.source,
                    &path,
                    "alpha",
                    false,
                    None,
                    &id().unwrap(),
                )
                .unwrap();
            f.engine()
                .work(&replacement.id, &replacement.generation_id, false)
                .unwrap();
            fs::write(path.join("draft"), "replacement work").unwrap();
            if selected {
                let selection = CleanupSelection {
                    history: true,
                    ..Default::default()
                };
                let preview = clean(&f, &old, selection.clone(), None).unwrap();
                let started = clean(&f, &old, selection, preview["digest"].as_str()).unwrap();
                let done = f.settle(started["operation"]["id"].as_str().unwrap());
                assert_eq!(done["operation"]["phase"], "succeeded", "{done}");
                assert_eq!(done["forgotten"]["forgotten"], true, "{done}");
            } else {
                assert_eq!(
                    f.call(Action::Forget {
                        workspace: old.clone()
                    })
                    .unwrap()["forgotten"],
                    true
                );
            }
            let state = storage::Store::snapshot(&f.root).unwrap();
            assert!(!state.workspaces.contains_key(&old));
            assert!(state.workspaces.contains_key(&replacement.workspace_id));
            assert_eq!(
                fs::read_to_string(path.join("draft")).unwrap(),
                "replacement work"
            );
            assert_eq!(git(&path, &["rev-parse", "HEAD"]), repository.commit);
        }
    }

    #[test]
    fn forgetting_history_recognizes_external_git_worktree_removal() {
        let f = Fixture::new();
        let repository = Repository::new();
        let workspace = create(&f, &repository, "alpha");
        f.call(Action::Remove {
            workspace: workspace.clone(),
            delete_checkout: false,
            discard_changes: false,
            confirm: None,
            request_id: id().unwrap(),
        })
        .unwrap();
        git(
            &repository.source,
            &[
                "worktree",
                "remove",
                repository.path("alpha").to_str().unwrap(),
            ],
        );
        assert_eq!(
            f.call(Action::Forget {
                workspace: workspace.clone()
            })
            .unwrap()["forgotten"],
            true
        );
        assert!(
            !storage::Store::snapshot(&f.root)
                .unwrap()
                .workspaces
                .contains_key(&workspace)
        );
        assert_eq!(
            git(&repository.source, &["rev-parse", "alpha"]),
            repository.commit
        );
    }

    #[test]
    fn discard_refuses_a_nested_repository_added_after_preview() {
        let f = Fixture::new();
        let repository = Repository::new();
        let workspace = create(&f, &repository, "alpha");
        let root = repository.path("alpha");
        fs::write(root.join("tracked"), "uncommitted\n").unwrap();
        let remove = |confirm: Option<&str>| {
            f.call(Action::Remove {
                workspace: workspace.clone(),
                delete_checkout: true,
                discard_changes: true,
                confirm: confirm.map(str::to_owned),
                request_id: id().unwrap(),
            })
        };
        let plan = remove(None).unwrap();
        let nested = root.join("nested");
        fs::create_dir(&nested).unwrap();
        git(&nested, &["init", "-b", "main"]);
        fs::write(nested.join("draft"), "unconfirmed work\n").unwrap();
        assert_eq!(
            remove(plan["digest"].as_str()).unwrap_err().code,
            "checkout_inventory_type"
        );
        assert_eq!(remove(None).unwrap_err().code, "checkout_inventory_type");
        assert_eq!(
            fs::read_to_string(nested.join("draft")).unwrap(),
            "unconfirmed work\n"
        );
        assert_eq!(
            fs::read_to_string(root.join("tracked")).unwrap(),
            "uncommitted\n"
        );
    }

    #[test]
    fn discard_requires_exact_confirmation_and_preserves_neighbors() {
        let f = Fixture::new();
        let repository = Repository::new();
        let workspace = create(&f, &repository, "alpha");
        create(&f, &repository, "beta");
        let root = repository.path("alpha");
        fs::write(root.join("tracked"), "staged\n").unwrap();
        git(&root, &["add", "tracked"]);
        fs::write(root.join("tracked"), "working\n").unwrap();
        fs::write(root.join("new draft.txt"), "draft\n").unwrap();
        let remove = |discard_changes, confirm: Option<&str>, request_id| {
            f.call(Action::Remove {
                workspace: workspace.clone(),
                delete_checkout: true,
                discard_changes,
                confirm: confirm.map(str::to_owned),
                request_id,
            })
        };
        assert_eq!(
            remove(false, None, id().unwrap()).unwrap_err().code,
            "checkout_dirty"
        );
        let plan = remove(true, None, id().unwrap()).unwrap();
        assert_eq!(plan["targets"]["checkout"]["discard_changes"], true);
        assert_eq!(plan["targets"]["checkout"]["changes"]["count"], 2);
        assert!(root.exists());
        let digest = plan["digest"].as_str().unwrap();
        fs::write(root.join("new draft.txt"), "edited draft\n").unwrap();
        assert_eq!(
            remove(true, Some(digest), id().unwrap()).unwrap_err().code,
            "inventory_changed"
        );
        fs::write(root.join("new draft.txt"), "draft\n").unwrap();
        git(&root, &["add", "tracked"]);
        assert_eq!(
            remove(true, Some(digest), id().unwrap()).unwrap_err().code,
            "inventory_changed"
        );
        let plan = remove(true, None, id().unwrap()).unwrap();
        let request = id().unwrap();
        let operation = remove(true, plan["digest"].as_str(), request.clone()).unwrap();
        let done = f.settle(operation["operation"]["id"].as_str().unwrap());
        assert_eq!(done["operation"]["phase"], "succeeded", "{done}");
        assert_eq!(
            remove(false, plan["digest"].as_str(), request)
                .unwrap_err()
                .code,
            "request_conflict"
        );
        assert!(!root.exists());
        assert!(repository.path("beta").join("tracked").exists());
        assert_eq!(
            fs::read_to_string(repository.source.join("tracked")).unwrap(),
            "committed\n"
        );
        assert_ne!(
            git(&repository.source, &["rev-parse", "refs/heads/alpha"]),
            ""
        );
    }

    #[test]
    fn discard_selected_cleanup_recovers_without_widening_consent() {
        for point in ["remove_before_checkout", "remove_after_checkout"] {
            let mut f = Fixture::new();
            let repository = Repository::new();
            let workspace = create(&f, &repository, "alpha");
            let selector = if point == "remove_after_checkout" {
                let store = f.engine().store.lock().unwrap();
                let address = store.state.address(&store.state.workspaces[&workspace]);
                drop(store);
                f.call(Action::Remove {
                    workspace: workspace.clone(),
                    delete_checkout: false,
                    discard_changes: false,
                    confirm: None,
                    request_id: id().unwrap(),
                })
                .unwrap();
                address
            } else {
                workspace.clone()
            };
            fs::write(
                repository.path("alpha").join("draft"),
                "keep until confirmed",
            )
            .unwrap();
            let selection = CleanupSelection {
                discard_changes: true,
                worktree: true,
                ..Default::default()
            };
            let plan = clean(&f, &selector, selection.clone(), None).unwrap();
            f.crash_at(point);
            let operation = clean(&f, &selector, selection, plan["digest"].as_str()).unwrap();
            f.wait_crash(point);
            f.restart();
            f.recover(&operation).unwrap();
            let done = f.settle(operation["operation"]["id"].as_str().unwrap());
            assert_eq!(done["operation"]["phase"], "succeeded", "{done}");
            assert_eq!(done["operation"]["cleanup"]["discard_changes"], true);
            assert!(!repository.path("alpha").exists());
        }
    }

    #[test]
    fn discard_abandons_only_a_receipted_preparation_directory() {
        let f = Fixture::new();
        let repository = Repository::new();
        let destination = repository.path("alpha");
        let (op, _) = f
            .engine()
            .reserve_git(
                "alpha".into(),
                &repository.source,
                &destination,
                "alpha",
                true,
                None,
                &id().unwrap(),
            )
            .unwrap();
        fs::create_dir(&destination).unwrap();
        let mut store = f.engine().store.lock().unwrap();
        let mut state = store.state.clone();
        state.operations.get_mut(&op.id).unwrap().phase = Phase::RecoveryRequired;
        let workspace = state.workspaces.get_mut(&op.workspace_id).unwrap();
        workspace.state = RuntimeState::RecoveryRequired;
        let directory = storage::binding(&destination).unwrap();
        workspace.checkout = directory.clone();
        workspace.git_directory = Some(directory);
        store.commit(state).unwrap();
        drop(store);
        fs::write(destination.join("draft"), "abandoned work").unwrap();
        let remove = |discard_changes, confirm: Option<&str>| {
            f.call(Action::Remove {
                workspace: op.workspace_id.clone(),
                delete_checkout: true,
                discard_changes,
                confirm: confirm.map(str::to_owned),
                request_id: id().unwrap(),
            })
        };
        assert_eq!(remove(false, None).unwrap_err().code, "checkout_dirty");
        let preview = remove(true, None).unwrap();
        assert_eq!(preview["targets"]["checkout"]["discard_changes"], true);
        let operation = remove(true, preview["digest"].as_str()).unwrap();
        let done = f.settle(operation["operation"]["id"].as_str().unwrap());
        assert_eq!(done["operation"]["phase"], "succeeded", "{done}");
        assert!(!destination.exists());
        assert!(repository.source.join("tracked").exists());
    }

    fn create(f: &Fixture, repository: &Repository, name: &str) -> String {
        let (op, _) = f
            .engine()
            .reserve_git(
                name.into(),
                &repository.source,
                &repository.path(name),
                name,
                true,
                None,
                &id().unwrap(),
            )
            .unwrap();
        f.engine().work(&op.id, &op.generation_id, false).unwrap();
        op.workspace_id
    }

    fn clean(
        f: &Fixture,
        workspace: &str,
        selection: CleanupSelection,
        confirm: Option<&str>,
    ) -> Result<Value> {
        f.call(Action::Cleanup {
            workspace: workspace.into(),
            selection,
            confirm: confirm.map(str::to_owned),
            request_id: id().unwrap(),
        })
    }

    fn all() -> CleanupSelection {
        CleanupSelection {
            discard_changes: false,
            worktree: true,
            branches: true,
            data: true,
            history: true,
        }
    }

    #[test]
    fn missing_git_checkout_cleanup_removes_only_its_stale_registration() {
        for externally_deregistered in [false, true] {
            let f = Fixture::new();
            let repository = Repository::new();
            let workspace = create(&f, &repository, "alpha");
            create(&f, &repository, "beta");
            let receipt = f.engine().store.lock().unwrap().state.workspaces[&workspace]
                .git_receipt
                .clone()
                .unwrap();
            fs::remove_dir_all(repository.path("alpha")).unwrap();
            if externally_deregistered {
                git(
                    &repository.source,
                    &[
                        "worktree",
                        "remove",
                        "--force",
                        repository.path("alpha").to_str().unwrap(),
                    ],
                );
            }
            let plan = remove(&f, None).unwrap();
            assert_eq!(plan["targets"]["checkout"]["present"], false);
            assert_eq!(
                receipt.administration.path.exists(),
                !externally_deregistered
            );
            let admitted = remove(&f, plan["digest"].as_str()).unwrap();
            let done = f.settle(admitted["operation"]["id"].as_str().unwrap());
            assert_eq!(done["operation"]["phase"], "succeeded", "{done}");
            assert_eq!(done["workspace"]["removal"]["checkout"], "deleted");
            assert!(!receipt.administration.path.exists());
            assert!(repository.path("beta").join("tracked").exists());
            assert_ne!(git(&repository.source, &["branch", "--list", "alpha"]), "");
        }
    }

    #[test]
    fn a_moved_git_checkout_with_a_detached_commit_keeps_its_registration() {
        let f = Fixture::new();
        let repository = Repository::new();
        let workspace = create(&f, &repository, "alpha");
        let receipt = f.engine().store.lock().unwrap().state.workspaces[&workspace]
            .git_receipt
            .clone()
            .unwrap();
        let checkout = repository.path("alpha");
        git(&checkout, &["checkout", "--detach"]);
        git(&checkout, &["commit", "--allow-empty", "-m", "only here"]);
        let stranded = git(&checkout, &["rev-parse", "HEAD"]);
        // Looks deleted to Hub, like a folder on an unmounted volume.
        fs::rename(&checkout, checkout.with_file_name("moved")).unwrap();
        assert_eq!(remove(&f, None).unwrap_err().code, "head_unreachable");
        assert!(receipt.administration.path.exists());
        assert_eq!(
            git(&repository.source, &["cat-file", "-t", &stranded]),
            "commit"
        );
    }

    #[test]
    fn missing_git_checkout_preview_never_authorizes_a_replacement_folder() {
        let f = Fixture::new();
        let repository = Repository::new();
        create(&f, &repository, "alpha");
        fs::remove_dir_all(repository.path("alpha")).unwrap();
        let plan = remove(&f, None).unwrap();
        fs::create_dir(repository.path("alpha")).unwrap();
        fs::write(repository.path("alpha").join("replacement"), "preserve").unwrap();
        assert!(remove(&f, plan["digest"].as_str()).is_err());
        assert_eq!(
            fs::read_to_string(repository.path("alpha").join("replacement")).unwrap(),
            "preserve"
        );
    }

    #[test]
    fn selected_cleanup_binds_confirmation_and_retry_identity_to_the_selection() {
        let f = Fixture::new();
        let repository = Repository::new();
        let workspace = create(&f, &repository, "alpha");
        let plan = clean(&f, &workspace, all(), None).unwrap();
        fs::write(f.data(&workspace).join("data/new"), "new data").unwrap();
        assert_eq!(
            clean(&f, &workspace, all(), plan["digest"].as_str())
                .unwrap_err()
                .code,
            "inventory_changed"
        );
        let plan = clean(&f, &workspace, all(), None).unwrap();
        let selection = CleanupSelection {
            worktree: true,
            ..CleanupSelection::default()
        };
        assert_eq!(
            clean(&f, &workspace, selection, plan["digest"].as_str())
                .unwrap_err()
                .code,
            "inventory_changed"
        );
        let request = id().unwrap();
        let action = Action::Cleanup {
            workspace: workspace.clone(),
            selection: all(),
            confirm: plan["digest"].as_str().map(str::to_owned),
            request_id: request.clone(),
        };
        f.call(action.clone()).unwrap();
        f.settle(&request);
        assert_eq!(f.call(action).unwrap()["operation"]["id"], request);
        let changed = Action::Cleanup {
            workspace,
            selection: CleanupSelection {
                data: true,
                ..CleanupSelection::default()
            },
            confirm: plan["digest"].as_str().map(str::to_owned),
            request_id: request,
        };
        assert_eq!(f.call(changed).unwrap_err().code, "request_conflict");
    }

    #[test]
    fn a_confirmed_removal_admits_its_review_less_entries_that_are_gone() {
        let f = Fixture::new();
        let checkout = f.checkout("borrowed");
        let workspace = f.attach("borrowed", &checkout);
        populate(&f.data(&workspace), "owned");
        let selection = CleanupSelection {
            data: true,
            ..CleanupSelection::default()
        };
        let plan = clean(&f, &workspace, selection.clone(), None).unwrap();
        // Stopping the workspace's work deleted an entry the review listed.
        fs::remove_file(f.data(&workspace).join("cache/value")).unwrap();
        let admitted = clean(&f, &workspace, selection, plan["digest"].as_str()).unwrap();
        let done = f.settle(admitted["operation"]["id"].as_str().unwrap());
        assert_eq!(done["operation"]["phase"], "succeeded", "{done}");
        assert!(done["operation"]["detail"].is_null(), "{done}");
        assert!(!f.data(&workspace).join("data/value").exists());
        // An entry the review never listed still needs a new review.
        populate(&f.data(&workspace), "again");
        let selection = CleanupSelection {
            data: true,
            ..CleanupSelection::default()
        };
        let plan = clean(&f, &workspace, selection.clone(), None).unwrap();
        fs::write(f.data(&workspace).join("data/new"), "new").unwrap();
        assert_eq!(
            clean(&f, &workspace, selection, plan["digest"].as_str())
                .unwrap_err()
                .code,
            "inventory_changed"
        );
    }

    #[test]
    fn selected_cleanup_all_keeps_borrowed_directories() {
        let f = Fixture::new();
        let checkout = f.checkout("borrowed");
        let workspace = f.attach("borrowed", &checkout);
        populate(&f.data(&workspace), "owned");
        let plan = clean(&f, &workspace, all(), None).unwrap();
        assert!(plan["targets"]["checkout"].is_null());
        assert_eq!(plan["targets"]["branches"], serde_json::json!([]));
        let admitted = clean(&f, &workspace, all(), plan["digest"].as_str()).unwrap();
        let done = f.settle(admitted["operation"]["id"].as_str().unwrap());
        assert!(done["operation"]["detail"].is_null(), "{done}");
        assert_eq!(done["forgotten"]["forgotten"], true, "{done}");
        assert_eq!(
            fs::read_to_string(checkout.join("sentinel")).unwrap(),
            "user changes"
        );
    }

    #[test]
    fn a_quick_removal_never_mistakes_its_own_admission_for_a_running_shell() {
        let f = Fixture::new();
        // Nothing to delete, so forgetting races the end of the admission.
        for name in ["a", "b", "c", "d", "e", "f", "g", "h"] {
            let workspace = f.attach(name, &f.checkout(name));
            let plan = clean(&f, &workspace, all(), None).unwrap();
            let admitted = clean(&f, &workspace, all(), plan["digest"].as_str()).unwrap();
            let done = f.settle(admitted["operation"]["id"].as_str().unwrap());
            assert!(done["forget_error"].is_null(), "{done}");
            assert_eq!(done["forgotten"]["forgotten"], true, "{done}");
        }
    }

    #[test]
    fn a_batch_review_reads_its_shared_snapshot_and_later_reviews_read_live_state() {
        use crate::workspaces::{manager::transport::Review, request};
        let f = Fixture::new();
        f.attach("early", &f.checkout("early"));
        let snapshot = Arc::new(Engine::inspection(&f.root).unwrap());
        let later = f.attach("later", &f.checkout("later"));
        let review = |workspace: &str| {
            let action = Action::Cleanup {
                workspace: workspace.into(),
                selection: all(),
                confirm: None,
                request_id: id().unwrap(),
            };
            request(&f.root, action, false)
        };
        let shared = Review::share(&f.root, &snapshot).unwrap();
        assert!(review("early").unwrap()["digest"].is_string());
        assert_eq!(review(&later).unwrap_err().code, "workspace_not_found");
        drop(shared);
        assert!(review(&later).unwrap()["digest"].is_string());
    }

    #[test]
    fn selected_cleanup_can_reset_old_data_after_the_checkout_is_reattached() {
        let f = Fixture::new();
        let checkout = f.checkout("borrowed");
        let workspace = f.attach("old", &checkout);
        populate(&f.data(&workspace), "old data");
        f.call(Action::Remove {
            workspace: workspace.clone(),
            delete_checkout: false,
            discard_changes: false,
            confirm: None,
            request_id: id().unwrap(),
        })
        .unwrap();
        let next = f.attach("next", &checkout);
        let selection = CleanupSelection {
            data: true,
            history: true,
            ..CleanupSelection::default()
        };
        let plan = clean(&f, &workspace, selection.clone(), None).unwrap();
        let admitted = clean(&f, &workspace, selection, plan["digest"].as_str()).unwrap();
        let done = f.settle(admitted["operation"]["id"].as_str().unwrap());
        assert!(done["operation"]["detail"].is_null(), "{done}");
        assert_eq!(done["forgotten"]["forgotten"], true, "{done}");
        assert_eq!(
            fs::read_to_string(checkout.join("sentinel")).unwrap(),
            "user changes"
        );
        assert_eq!(
            f.call(Action::Status { workspace: next }).unwrap()["state"],
            "stopped"
        );
    }

    #[test]
    fn selected_cleanup_previews_then_deletes_worktree_branches_and_data() {
        let f = Fixture::new();
        let repository = Repository::new();
        let workspace = create(&f, &repository, "alpha");
        populate(&f.data(&workspace), "owned");
        let plan = clean(&f, &workspace, all(), None).unwrap();
        assert!(repository.path("alpha").exists());
        assert!(f.data(&workspace).join("data/value").exists());
        assert_eq!(plan["targets"]["branches"][0]["branch"], "alpha");
        assert_eq!(plan["targets"]["history"]["delete"], true);
        assert_eq!(
            clean(&f, &workspace, all(), Some("wrong"))
                .unwrap_err()
                .code,
            "inventory_changed"
        );
        let admitted = clean(&f, &workspace, all(), plan["digest"].as_str()).unwrap();
        let done = f.settle(admitted["operation"]["id"].as_str().unwrap());
        assert_eq!(done["operation"]["phase"], "succeeded", "{done}");
        assert!(done["operation"]["detail"].is_null(), "{done}");
        assert_eq!(done["workspace"]["removal"]["checkout"], "deleted");
        assert!(!repository.path("alpha").exists());
        assert_eq!(git(&repository.source, &["branch", "--list", "alpha"]), "");
        assert!(!f.data(&workspace).join("data/value").exists());
        assert_eq!(done["forgotten"]["forgotten"], true, "{done}");
        assert!(f.call(Action::Forget { workspace }).is_err());
        assert_eq!(
            fs::read_to_string(repository.source.join("tracked")).unwrap(),
            "committed\n"
        );
    }

    #[test]
    fn selected_cleanup_keeps_unselected_resources_and_cleans_retired_workspaces_later() {
        let f = Fixture::new();
        let repository = Repository::new();
        let workspace = create(&f, &repository, "alpha");
        populate(&f.data(&workspace), "owned");
        let worktree = CleanupSelection {
            worktree: true,
            ..CleanupSelection::default()
        };
        let plan = clean(&f, &workspace, worktree.clone(), None).unwrap();
        let admitted = clean(&f, &workspace, worktree, plan["digest"].as_str()).unwrap();
        let done = f.settle(admitted["operation"]["id"].as_str().unwrap());
        assert_eq!(
            done["workspace"]["removal"]["checkout"], "deleted",
            "{done}"
        );
        assert_eq!(
            git(&repository.source, &["branch", "--list", "alpha"]),
            "  alpha"
        );
        assert!(f.data(&workspace).join("data/value").exists());
        let later = CleanupSelection {
            branches: true,
            data: true,
            ..CleanupSelection::default()
        };
        let plan = clean(&f, &workspace, later.clone(), None).unwrap();
        let admitted = clean(&f, &workspace, later, plan["digest"].as_str()).unwrap();
        let done = f.settle(admitted["operation"]["id"].as_str().unwrap());
        assert_eq!(done["operation"]["phase"], "succeeded", "{done}");
        assert_eq!(done["workspace"]["removal"]["checkout"], "deleted");
        assert_eq!(git(&repository.source, &["branch", "--list", "alpha"]), "");
        assert!(!f.data(&workspace).join("data/value").exists());
    }

    #[test]
    fn selected_cleanup_preserves_unmerged_branches_and_dirty_worktrees() {
        let f = Fixture::new();
        let repository = Repository::new();
        let workspace = create(&f, &repository, "alpha");
        let checkout = repository.path("alpha");
        fs::write(checkout.join("draft"), "valuable").unwrap();
        assert_eq!(
            clean(&f, &workspace, all(), None).unwrap_err().code,
            "checkout_dirty"
        );
        assert!(checkout.join("draft").exists());
        git(&checkout, &["add", "draft"]);
        git(&checkout, &["commit", "-m", "workspace work"]);
        let plan = clean(&f, &workspace, all(), None).unwrap();
        assert!(
            plan["targets"]["branches"][0]["retained_reason"]
                .as_str()
                .unwrap()
                .contains("branch_unmerged")
        );
        let admitted = clean(&f, &workspace, all(), plan["digest"].as_str()).unwrap();
        let done = f.settle(admitted["operation"]["id"].as_str().unwrap());
        // Keeping an unmerged branch is the plan, not a partial removal.
        assert_eq!(done["operation"]["phase"], "succeeded", "{done}");
        assert!(done["operation"]["detail"].is_null(), "{done}");
        let branch = &done["operation"]["cleanup"]["results"]["branch/0"];
        assert!(
            branch["kept"]
                .as_str()
                .is_some_and(|reason| reason.starts_with("branch_unmerged")),
            "{done}"
        );
        assert!(branch.get("failed").is_none(), "{done}");
        assert!(!checkout.exists());
        assert_ne!(git(&repository.source, &["branch", "--list", "alpha"]), "");
        assert_eq!(
            git(&repository.source, &["show", "alpha:draft"]),
            "valuable"
        );
        assert_eq!(done["workspace"]["removal"]["checkout"], "deleted");
    }

    #[test]
    fn selected_cleanup_deletes_an_unmerged_branch_a_remote_tracking_branch_holds() {
        let f = Fixture::new();
        let repository = Repository::new();
        let workspace = create(&f, &repository, "alpha");
        let checkout = repository.path("alpha");
        fs::write(checkout.join("feature"), "pushed").unwrap();
        git(&checkout, &["add", "feature"]);
        git(&checkout, &["commit", "-m", "workspace work"]);
        git(
            &repository.source,
            &["update-ref", "refs/remotes/origin/alpha", "alpha"],
        );
        let plan = clean(&f, &workspace, all(), None).unwrap();
        assert!(
            plan["targets"]["branches"][0]["retained_reason"].is_null(),
            "{plan}"
        );
        let admitted = clean(&f, &workspace, all(), plan["digest"].as_str()).unwrap();
        let done = f.settle(admitted["operation"]["id"].as_str().unwrap());
        assert_eq!(done["operation"]["phase"], "succeeded", "{done}");
        assert_eq!(git(&repository.source, &["branch", "--list", "alpha"]), "");
        assert_eq!(
            git(&repository.source, &["show", "origin/alpha:feature"]),
            "pushed",
            "the remote-tracking branch is never deleted"
        );
    }

    #[test]
    fn selected_cleanup_keeps_a_merged_branch_the_user_already_had() {
        let f = Fixture::new();
        let repository = Repository::new();
        git(&repository.source, &["branch", "release"]);
        let (op, _) = f
            .engine()
            .reserve_git(
                "acme".into(),
                &repository.source,
                &repository.path("acme"),
                "release",
                false,
                None,
                &id().unwrap(),
            )
            .unwrap();
        f.engine().work(&op.id, &op.generation_id, false).unwrap();
        let plan = clean(&f, &op.workspace_id, all(), None).unwrap();
        assert!(
            plan["targets"]["branches"][0]["retained_reason"]
                .as_str()
                .unwrap()
                .starts_with("branch_preexisting"),
            "{plan}"
        );
        let admitted = clean(&f, &op.workspace_id, all(), plan["digest"].as_str()).unwrap();
        let done = f.settle(admitted["operation"]["id"].as_str().unwrap());
        assert_eq!(done["operation"]["phase"], "succeeded", "{done}");
        assert_ne!(done["operation"]["detail"], "cleanup_partial", "{done}");
        assert!(!repository.path("acme").exists());
        assert_ne!(
            git(&repository.source, &["branch", "--list", "release"]),
            ""
        );
    }

    /// Commits `feature` on the workspace branch and squash-merges it into the source.
    fn squash_merged(f: &Fixture, repository: &Repository) -> String {
        let workspace = create(f, repository, "alpha");
        let checkout = repository.path("alpha");
        fs::write(checkout.join("feature"), "first").unwrap();
        git(&checkout, &["add", "feature"]);
        git(&checkout, &["commit", "-m", "workspace work"]);
        git(&repository.source, &["merge", "--squash", "alpha"]);
        git(&repository.source, &["commit", "-m", "squashed work"]);
        workspace
    }

    #[test]
    fn selected_cleanup_recognizes_remote_default_squash() {
        let f = Fixture::new();
        let repository = Repository::new();
        let workspace = squash_merged(&f, &repository);
        let source = &repository.source;
        git(source, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        git(
            source,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/main",
            ],
        );
        git(source, &["switch", "-c", "unrelated", "HEAD^"]);
        fs::write(source.join("local"), "keep").unwrap();
        let plan = clean(&f, &workspace, all(), None).unwrap();
        assert!(
            plan["targets"]["branches"][0]["retained_reason"].is_null(),
            "{plan}"
        );
        let admitted = clean(&f, &workspace, all(), plan["digest"].as_str()).unwrap();
        let done = f.settle(admitted["operation"]["id"].as_str().unwrap());
        assert_eq!(done["operation"]["phase"], "succeeded", "{done}");
        assert_eq!(git(source, &["branch", "--list", "alpha"]), "");
        assert_eq!(fs::read_to_string(source.join("local")).unwrap(), "keep");
    }

    #[test]
    fn selected_cleanup_recognizes_a_squash_the_source_has_fetched_but_not_pulled() {
        let f = Fixture::new();
        let repository = Repository::new();
        let workspace = squash_merged(&f, &repository);
        let source = &repository.source;
        let main = git(source, &["symbolic-ref", "--short", "HEAD"]);
        git(source, &["reset", "--hard", "HEAD^"]);
        let kept = clean(&f, &workspace, all(), None).unwrap();
        let reason = kept["targets"]["branches"][0]["retained_reason"]
            .as_str()
            .unwrap();
        assert!(reason.starts_with("branch_unmerged"), "{reason}");
        assert!(reason.contains("fetch the source repository"), "{reason}");
        // No refs/remotes/origin/HEAD: only the branch's own upstream has it.
        git(source, &["config", "remote.origin.url", "/unused"]);
        git(
            source,
            &[
                "config",
                "remote.origin.fetch",
                "+refs/heads/*:refs/remotes/origin/*",
            ],
        );
        git(
            source,
            &["update-ref", "refs/remotes/origin/main", "ORIG_HEAD"],
        );
        git(source, &["branch", "--set-upstream-to=origin/main", &main]);
        let plan = clean(&f, &workspace, all(), None).unwrap();
        assert!(
            plan["targets"]["branches"][0]["retained_reason"].is_null(),
            "{plan}"
        );
    }

    #[test]
    fn an_unmerged_branch_names_where_its_work_was_searched_from_a_branch_or_detached_source() {
        let f = Fixture::new();
        let repository = Repository::new();
        let workspace = create(&f, &repository, "alpha");
        let checkout = repository.path("alpha");
        fs::write(checkout.join("feature"), "unmerged").unwrap();
        git(&checkout, &["add", "feature"]);
        git(&checkout, &["commit", "-m", "workspace work"]);
        let source = &repository.source;
        let main = git(source, &["symbolic-ref", "--short", "HEAD"]);
        git(source, &["config", "remote.origin.url", "/unused"]);
        git(
            source,
            &[
                "config",
                "remote.origin.fetch",
                "+refs/heads/*:refs/remotes/origin/*",
            ],
        );
        git(source, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        git(source, &["branch", "--set-upstream-to=origin/main", &main]);
        git(
            source,
            &["update-ref", "refs/remotes/upstream/trunk", "HEAD"],
        );
        git(
            source,
            &[
                "symbolic-ref",
                "refs/remotes/upstream/HEAD",
                "refs/remotes/upstream/trunk",
            ],
        );
        let searched = || {
            let kept = clean(&f, &workspace, all(), None).unwrap();
            let reason = kept["targets"]["branches"][0]["retained_reason"]
                .as_str()
                .unwrap()
                .to_owned();
            assert!(reason.starts_with("branch_unmerged"), "{reason}");
            reason
        };
        // The source branch's upstream and each remote's default.
        let reason = searched();
        assert!(
            reason.contains("not found in the source HEAD, origin/main, upstream/trunk,"),
            "{reason}"
        );
        // A detached source has no upstream of its own.
        git(source, &["switch", "--detach"]);
        let reason = searched();
        assert!(
            reason.contains("not found in the source HEAD, upstream/trunk,"),
            "{reason}"
        );
    }

    #[test]
    fn a_deletion_preview_names_a_live_process_working_in_the_checkout() {
        let f = Fixture::new();
        let repository = Repository::new();
        let workspace = create(&f, &repository, "alpha");
        let unused = clean(&f, &workspace, all(), None).unwrap();
        assert!(unused.get("checkout_users").is_none(), "{unused}");
        let mut session = std::process::Command::new("sleep")
            .arg("60")
            .current_dir(repository.path("alpha"))
            .spawn()
            .unwrap();
        let plan = clean(&f, &workspace, all(), None);
        session.kill().unwrap();
        session.wait().unwrap();
        let plan = plan.unwrap();
        assert_eq!(plan["checkout_users"]["count"], 1, "{plan}");
        let user = &plan["checkout_users"]["processes"][0];
        assert_eq!(user["pid"], session.id());
        assert_eq!(user["name"], "sleep");
        assert_eq!(
            plan["digest"], unused["digest"],
            "a warning needs no review"
        );
    }

    #[test]
    fn selected_cleanup_deletes_a_squash_merged_branch() {
        let f = Fixture::new();
        let repository = Repository::new();
        let workspace = squash_merged(&f, &repository);
        assert_eq!(
            git(
                &repository.source,
                &["branch", "--merged", "HEAD", "--list", "alpha"]
            ),
            "",
            "ancestry alone must not see the squash merge"
        );
        let plan = clean(&f, &workspace, all(), None).unwrap();
        assert!(
            plan["targets"]["branches"][0]["retained_reason"].is_null(),
            "{plan}"
        );
        let admitted = clean(&f, &workspace, all(), plan["digest"].as_str()).unwrap();
        let done = f.settle(admitted["operation"]["id"].as_str().unwrap());
        assert_eq!(done["operation"]["phase"], "succeeded", "{done}");
        assert_eq!(git(&repository.source, &["branch", "--list", "alpha"]), "");
    }

    #[test]
    fn selected_cleanup_deletes_a_squash_merged_branch_the_target_changed_again() {
        let f = Fixture::new();
        let repository = Repository::new();
        let workspace = squash_merged(&f, &repository);
        fs::write(repository.source.join("feature"), "revised").unwrap();
        git(&repository.source, &["commit", "-am", "later change"]);
        fs::write(repository.source.join("other"), "source").unwrap();
        git(&repository.source, &["add", "other"]);
        git(&repository.source, &["commit", "-m", "unrelated change"]);
        let plan = clean(&f, &workspace, all(), None).unwrap();
        assert!(
            plan["targets"]["branches"][0]["retained_reason"].is_null(),
            "the squash commit in HEAD's history has the work: {plan}"
        );
        let admitted = clean(&f, &workspace, all(), plan["digest"].as_str()).unwrap();
        let done = f.settle(admitted["operation"]["id"].as_str().unwrap());
        assert_eq!(done["operation"]["phase"], "succeeded", "{done}");
        assert_eq!(git(&repository.source, &["branch", "--list", "alpha"]), "");
    }

    #[test]
    fn selected_cleanup_keeps_a_branch_the_target_wrote_differently() {
        let f = Fixture::new();
        let repository = Repository::new();
        let workspace = create(&f, &repository, "alpha");
        let checkout = repository.path("alpha");
        fs::write(checkout.join("feature"), "first").unwrap();
        git(&checkout, &["add", "feature"]);
        git(&checkout, &["commit", "-m", "workspace work"]);
        fs::write(repository.source.join("feature"), "different").unwrap();
        git(&repository.source, &["add", "feature"]);
        git(&repository.source, &["commit", "-m", "source work"]);
        let plan = clean(&f, &workspace, all(), None).unwrap();
        assert!(
            plan["targets"]["branches"][0]["retained_reason"]
                .as_str()
                .is_some_and(|reason| reason.starts_with("branch_unmerged")),
            "{plan}"
        );
    }

    #[test]
    fn selected_cleanup_keeps_a_branch_only_a_merge_driver_would_integrate() {
        let f = Fixture::new();
        let repository = Repository::new();
        let source = &repository.source;
        // The driver would resolve the conflict on `feature` as the source's
        // version, so the source would look as if it had the branch's work.
        let attributes = git(
            source,
            &[
                "rev-parse",
                "--path-format=absolute",
                "--git-path",
                "info/attributes",
            ],
        );
        let attributes = std::path::Path::new(&attributes);
        fs::create_dir_all(attributes.parent().unwrap()).unwrap();
        fs::write(attributes, "feature merge=keep\n").unwrap();
        git(source, &["config", "merge.keep.driver", "true"]);
        let workspace = create(&f, &repository, "alpha");
        let checkout = repository.path("alpha");
        fs::write(checkout.join("feature"), "branch").unwrap();
        git(&checkout, &["add", "feature"]);
        git(&checkout, &["commit", "-m", "workspace work"]);
        fs::write(source.join("feature"), "source").unwrap();
        git(source, &["add", "feature"]);
        git(source, &["commit", "-m", "source work"]);
        let plan = clean(&f, &workspace, all(), None).unwrap();
        assert!(
            plan["targets"]["branches"][0]["retained_reason"]
                .as_str()
                .is_some_and(|reason| reason.starts_with("branch_unmerged")),
            "{plan}"
        );
    }

    #[test]
    fn a_cleanup_preview_writes_no_objects_into_the_repository() {
        let f = Fixture::new();
        let repository = Repository::new();
        let workspace = create(&f, &repository, "alpha");
        let checkout = repository.path("alpha");
        fs::write(checkout.join("feature"), "workspace").unwrap();
        git(&checkout, &["add", "feature"]);
        git(&checkout, &["commit", "-m", "workspace work"]);
        // A different source change makes the trial merge's tree new.
        fs::write(repository.source.join("other"), "source").unwrap();
        git(&repository.source, &["add", "other"]);
        git(&repository.source, &["commit", "-m", "source work"]);
        let objects = git(&repository.source, &["count-objects", "-v"]);
        let plan = clean(&f, &workspace, all(), None).unwrap();
        assert!(
            plan["targets"]["branches"][0]["retained_reason"]
                .as_str()
                .is_some_and(|reason| reason.starts_with("branch_unmerged")),
            "{plan}"
        );
        assert_eq!(
            git(&repository.source, &["count-objects", "-v"]),
            objects,
            "the preview's trial merge writes nothing into the repository"
        );
    }

    /// Creates a branch as it would have been some time ago, so its reflog
    /// entry cannot share a second with one the test makes now.
    fn earlier_branch(root: &Path, name: &str) {
        let status = std::process::Command::new("git")
            .current_dir(root)
            .env("GIT_COMMITTER_NAME", "Acme")
            .env("GIT_COMMITTER_EMAIL", "dev@example.com")
            .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z")
            .args(["branch", name])
            .status()
            .unwrap();
        assert!(status.success());
    }

    /// Reviews and applies a full removal, returning the reviewed branches by
    /// name with their kept reasons, and the finished removal.
    fn remove_all(f: &Fixture, workspace: &str) -> (Vec<(String, Option<String>)>, Value) {
        let plan = clean(f, workspace, all(), None).unwrap();
        let branches = plan["targets"]["branches"]
            .as_array()
            .unwrap()
            .iter()
            .map(|branch| {
                (
                    branch["branch"].as_str().unwrap().to_owned(),
                    branch["retained_reason"].as_str().map(|reason| {
                        reason
                            .split_once(':')
                            .map_or(reason, |(code, _)| code)
                            .to_owned()
                    }),
                )
            })
            .collect();
        let admitted = clean(f, workspace, all(), plan["digest"].as_str()).unwrap();
        let done = f.settle(admitted["operation"]["id"].as_str().unwrap());
        assert_eq!(done["operation"]["phase"], "succeeded", "{done}");
        assert!(done["operation"]["detail"].is_null(), "{done}");
        (branches, done)
    }

    #[test]
    fn selected_cleanup_deletes_branches_created_or_renamed_in_the_workspace() {
        for steps in [
            &[["switch", "-c", "topic"].as_slice()] as &[&[&str]],
            &[&["branch", "-m", "alpha", "topic"]],
            &[
                &["switch", "-c", "draft"],
                &["branch", "-m", "draft", "next"],
                &["branch", "-m", "next", "topic"],
            ],
        ] {
            let f = Fixture::new();
            let repository = Repository::new();
            let workspace = create(&f, &repository, "alpha");
            let checkout = repository.path("alpha");
            for step in steps {
                git(&checkout, step);
            }
            let (branches, done) = remove_all(&f, &workspace);
            assert!(branches.contains(&("topic".into(), None)), "{branches:?}");
            assert!(done.get("kept_branches").is_none(), "{done}");
            assert!(!checkout.exists());
            for branch in ["alpha", "topic"] {
                assert_eq!(
                    git(&repository.source, &["branch", "--list", branch]),
                    "",
                    "{steps:?}"
                );
            }
        }
    }

    #[test]
    fn selected_cleanup_keeps_and_names_a_created_branch_with_local_only_commits() {
        let f = Fixture::new();
        let repository = Repository::new();
        let workspace = create(&f, &repository, "alpha");
        let checkout = repository.path("alpha");
        git(&checkout, &["switch", "-c", "topic"]);
        fs::write(checkout.join("draft"), "valuable").unwrap();
        git(&checkout, &["add", "draft"]);
        git(&checkout, &["commit", "-m", "topic work"]);
        let (branches, done) = remove_all(&f, &workspace);
        assert_eq!(
            branches,
            [
                ("alpha".into(), None),
                ("topic".into(), Some("branch_unmerged".into()))
            ]
        );
        assert_eq!(done["kept_branches"][0]["branch"], "topic", "{done}");
        assert_eq!(done["forgotten"]["forgotten"], true, "{done}");
        // A poll that read the operation just before its record was forgotten
        // looks for the kept branches just after, and finds none.
        let mut overtaken = done.clone();
        for key in ["kept_branches", "forgotten"] {
            overtaken.as_object_mut().unwrap().remove(key);
        }
        let operation = done["operation"]["id"].as_str().unwrap();
        assert_eq!(
            super::super::with_forget_outcome(f.engine(), operation, Ok(overtaken)).unwrap(),
            done
        );
        assert_eq!(
            git(&repository.source, &["show", "topic:draft"]),
            "valuable"
        );
    }

    #[test]
    fn a_failed_forget_adds_its_error_to_the_live_view() {
        use serde_json::json;
        let f = Fixture::new();
        let error = json!({"code":"data_retained","message":"inspect the retained files"});
        f.engine().set_forget(super::super::Forget {
            operation: "removal".into(),
            attempt: 0,
            selection: all(),
            view: Some(json!({"workspace":"before","forget_error":error})),
            done: true,
            pending: false,
        });
        let live = json!({"workspace":"after"});
        assert_eq!(
            super::super::with_forget_outcome(f.engine(), "removal", Ok(live)).unwrap(),
            json!({"workspace":"after","forget_error":error})
        );
    }

    #[test]
    fn selected_cleanup_deletes_a_pushed_created_branch_unless_it_moves_after_review() {
        for moved in [false, true] {
            let f = Fixture::new();
            let repository = Repository::new();
            let workspace = create(&f, &repository, "alpha");
            let checkout = repository.path("alpha");
            git(&checkout, &["switch", "-c", "topic"]);
            git(&checkout, &["commit", "--allow-empty", "-m", "topic work"]);
            git(
                &checkout,
                &["update-ref", "refs/remotes/origin/topic", "HEAD"],
            );
            let plan = clean(&f, &workspace, all(), None).unwrap();
            assert!(plan["targets"]["branches"][1]["retained_reason"].is_null());
            if moved {
                git(&checkout, &["commit", "--allow-empty", "-m", "later work"]);
            }
            let applied = clean(&f, &workspace, all(), plan["digest"].as_str());
            let kept = git(&repository.source, &["branch", "--list", "topic"]);
            if moved {
                assert_eq!(applied.unwrap_err().code, "inventory_changed");
                assert_ne!(kept, "");
            } else {
                f.settle(applied.unwrap()["operation"]["id"].as_str().unwrap());
                assert_eq!(git(&repository.source, &["branch", "--list", "topic"]), "");
            }
        }
    }

    #[test]
    fn selected_cleanup_keeps_and_names_a_branch_the_workspace_only_switched_to() {
        for steps in [
            &[["switch", "develop"].as_slice()] as &[&[&str]],
            &[&["switch", "develop"], &["branch", "-D", "alpha"]],
            // Renaming a branch that existed before doesn't make it the workspace's.
            &[
                &["switch", "develop"],
                &["branch", "-m", "develop", "mainline"],
            ],
            // Nor does passing through the name the workspace was created with.
            &[
                &["switch", "develop"],
                &["branch", "-D", "alpha"],
                &["branch", "-m", "develop", "alpha"],
                &["branch", "-m", "alpha", "mainline"],
            ],
            &[
                &["switch", "develop"],
                &["branch", "-D", "alpha"],
                &["branch", "-c", "develop", "alpha"],
                &["switch", "alpha"],
                &["branch", "-m", "alpha", "mainline"],
            ],
            // The workspace once created this name; another worktree made today's branch.
            &[
                &["switch", "-c", "develop-next"],
                &["switch", "alpha"],
                &["branch", "-D", "develop-next"],
            ],
        ] {
            let f = Fixture::new();
            let repository = Repository::new();
            earlier_branch(&repository.source, "develop");
            let workspace = create(&f, &repository, "alpha");
            let checkout = repository.path("alpha");
            for step in steps {
                git(&checkout, step);
            }
            if steps[0][1] == "-c" {
                earlier_branch(&repository.source, "develop-next");
                git(&checkout, &["switch", "develop-next"]);
            }
            let current = git(&checkout, &["branch", "--show-current"]);
            let (branches, done) = remove_all(&f, &workspace);
            assert!(
                branches.contains(&(current.clone(), Some("branch_switched".into()))),
                "{branches:?}"
            );
            assert_eq!(done["kept_branches"][0]["branch"], current, "{done}");
            assert!(!checkout.exists());
            assert_ne!(
                git(&repository.source, &["branch", "--list", &current]),
                "",
                "{steps:?}"
            );
        }
    }

    #[test]
    fn selected_cleanup_keeps_a_switched_branch_without_reflog_evidence() {
        let f = Fixture::new();
        let repository = Repository::new();
        let workspace = create(&f, &repository, "alpha");
        let checkout = repository.path("alpha");
        git(&checkout, &["switch", "-c", "topic"]);
        fs::remove_file(repository.source.join(".git/logs/refs/heads/topic")).unwrap();
        let (branches, _) = remove_all(&f, &workspace);
        assert!(
            branches.contains(&("topic".into(), Some("branch_switched".into()))),
            "{branches:?}"
        );
        assert_ne!(git(&repository.source, &["branch", "--list", "topic"]), "");
    }

    #[test]
    fn branch_planning_ignores_a_checkout_folder_that_is_no_longer_a_worktree() {
        let f = Fixture::new();
        let repository = Repository::new();
        let workspace = create(&f, &repository, "alpha");
        let checkout = repository.path("alpha");
        fs::remove_file(checkout.join(".git")).unwrap();
        git(
            &repository.source,
            &["update-ref", "-d", "refs/heads/alpha"],
        );
        let branches = CleanupSelection {
            branches: true,
            ..CleanupSelection::default()
        };
        let plan = clean(&f, &workspace, branches, None).unwrap();
        let branch = &plan["targets"]["branches"][0];
        assert_eq!(branch["branch"], "alpha", "{plan}");
        assert!(branch["retained_reason"].is_null(), "{plan}");
    }

    #[test]
    fn selected_cleanup_recovery_resumes_after_worktree_deletion_and_keeps_moved_branches() {
        let mut f = Fixture::new();
        let repository = Repository::new();
        let workspace = create(&f, &repository, "alpha");
        populate(&f.data(&workspace), "owned");
        let plan = clean(&f, &workspace, all(), None).unwrap();
        f.crash_at("cleanup_after_checkout");
        let admitted = clean(&f, &workspace, all(), plan["digest"].as_str()).unwrap();
        f.wait_crash("cleanup_after_checkout");
        assert!(!repository.path("alpha").exists());
        // The deleted checkout reads as a running removal, live and saved, not
        // as a broken workspace to repair, set up or prepare again.
        let status = Action::Status {
            workspace: workspace.clone(),
        };
        let live = f.call(status.clone()).unwrap();
        let saved = crate::workspaces::inspection::inspect(&f.root, &status).unwrap();
        let list = f.call(Action::List { removed: false }).unwrap();
        let listed = list["workspaces"]
            .as_array()
            .unwrap()
            .iter()
            .find(|listed| listed["id"] == workspace.as_str())
            .unwrap()
            .clone();
        for view in [&live, &saved, &listed] {
            let removing = &view["removing"];
            assert_eq!(
                removing["operation_id"], admitted["operation"]["id"],
                "{view}"
            );
            assert_eq!(removing["step"], "Finishing the removal", "{removing}");
            assert_eq!(removing["next_actions"][0]["tool"], "operation_show");
            assert_eq!(view["state"], "stopped", "{view}");
            assert_eq!(view["checkout_observation"], "unobserved", "{view}");
            for fault in [
                "checkout_problem",
                "agent_setup",
                "diagnostics",
                "preparation",
            ] {
                assert!(view.get(fault).is_none(), "{fault}: {view}");
            }
        }
        let summary = crate::checkout::preparation::view::summary(&live).unwrap();
        assert!(summary.contains("is being removed"), "{summary}");
        let mut state = storage::Store::snapshot(&f.root).unwrap();
        let record = state.workspaces.get(&workspace).unwrap().clone();
        let broken = |removing: Value| {
            let mut view = serde_json::json!({"id":workspace,"state":"recovery_required",
                "checkout_problem":{"code":"gate_changed"}});
            crate::workspaces::removal::show_unfinished(&mut view, &record, Some(removing));
            view
        };
        // A removal that keeps the checkout did not cause the checkout's fault.
        let mut keeping = live["removing"].clone();
        keeping["deletes_checkout"] = false.into();
        let kept = broken(keeping);
        assert_eq!(kept["checkout_problem"]["code"], "gate_changed", "{kept}");
        assert_eq!(kept["state"], "recovery_required", "{kept}");
        assert!(kept["removing"]["step"].is_string(), "{kept}");
        // One that needs recovery is named beside the faults it left.
        let id = admitted["operation"]["id"].as_str().unwrap();
        state.operations.get_mut(id).unwrap().phase = Phase::RecoveryRequired;
        let removing = crate::workspaces::removal::unfinished(&f.root, &state, &workspace).unwrap();
        assert_eq!(removing["operation_id"], id);
        assert_eq!(removing["phase"], "recovery_required");
        let stuck = broken(removing);
        assert!(stuck.get("checkout_problem").is_some(), "{stuck}");
        let summary = crate::checkout::preparation::view::summary(&stuck).unwrap();
        assert!(summary.contains("did not finish"), "{summary}");
        git(
            &repository.source,
            &["commit", "--allow-empty", "-m", "new source commit"],
        );
        git(&repository.source, &["branch", "-f", "alpha", "HEAD"]);
        f.restart();
        f.recover(&admitted).unwrap();
        let done = f.settle(admitted["operation"]["id"].as_str().unwrap());
        assert_eq!(done["operation"]["detail"], "cleanup_partial", "{done}");
        assert!(
            done["operation"]["cleanup"]["results"]["branch/0"]["failed"][0]
                .as_str()
                .unwrap()
                .contains("branch_changed")
        );
        assert!(!f.data(&workspace).join("data/value").exists());
        assert_ne!(git(&repository.source, &["branch", "--list", "alpha"]), "");
    }

    #[test]
    fn other_options_never_join_an_interrupted_removal() {
        let mut f = Fixture::new();
        let repository = Repository::new();
        let workspace = create(&f, &repository, "alpha");
        populate(&f.data(&workspace), "owned");
        let keep_data = CleanupSelection {
            data: false,
            history: false,
            ..all()
        };
        let plan = clean(&f, &workspace, keep_data.clone(), None).unwrap();
        let digest = plan["digest"].as_str().unwrap().to_owned();
        f.crash_at("cleanup_after_checkout");
        let admitted = clean(&f, &workspace, keep_data.clone(), Some(&digest)).unwrap();
        f.wait_crash("cleanup_after_checkout");
        f.restart();
        let keep_branches = CleanupSelection {
            branches: false,
            history: false,
            ..all()
        };
        // Neither a preview nor the saved digest applies the old selection to
        // a request that chose differently; the refusal says how to resume it.
        for confirm in [None, Some(digest.as_str())] {
            let refused = clean(&f, &workspace, keep_branches.clone(), confirm).unwrap_err();
            assert_eq!(refused.code, "cleanup_pending");
            assert!(
                refused
                    .message
                    .contains(admitted["operation"]["id"].as_str().unwrap()),
                "{}",
                refused.message
            );
            assert!(
                refused
                    .message
                    .contains(&format!("hub workspace remove -w {workspace} --keep data")),
                "{}",
                refused.message
            );
        }
        assert!(f.data(&workspace).join("data/value").exists());
        // Repeating the original options continues the same removal.
        let joined = clean(&f, &workspace, keep_data, Some(&digest)).unwrap();
        assert_eq!(joined["operation"]["id"], admitted["operation"]["id"]);
        let done = f.settle(joined["operation"]["id"].as_str().unwrap());
        assert_eq!(done["operation"]["phase"], "succeeded", "{done}");
        assert!(f.data(&workspace).join("data/value").exists());
    }

    #[test]
    fn forgetting_never_joins_an_interrupted_removal_that_keeps_the_record() {
        let mut f = Fixture::new();
        let repository = Repository::new();
        let workspace = create(&f, &repository, "alpha");
        let keep_record = CleanupSelection {
            history: false,
            ..all()
        };
        let plan = clean(&f, &workspace, keep_record.clone(), None).unwrap();
        let digest = plan["digest"].as_str().unwrap().to_owned();
        f.crash_at("cleanup_after_checkout");
        let admitted = clean(&f, &workspace, keep_record.clone(), Some(&digest)).unwrap();
        f.wait_crash("cleanup_after_checkout");
        f.restart();
        // The interrupted review kept the record, so a forget request can
        // neither preview nor confirm it.
        for confirm in [None, Some(digest.as_str())] {
            assert_eq!(
                clean(&f, &workspace, all(), confirm).unwrap_err().code,
                "cleanup_pending"
            );
        }
        // The same selection still joins and finishes it, keeping the record.
        let preview = clean(&f, &workspace, keep_record.clone(), None).unwrap();
        assert_eq!(preview["pending_operation"], admitted["operation"]["id"]);
        let joined = clean(&f, &workspace, keep_record, Some(&digest)).unwrap();
        assert_eq!(joined["operation"]["id"], admitted["operation"]["id"]);
        let done = f.settle(joined["operation"]["id"].as_str().unwrap());
        assert_eq!(done["operation"]["phase"], "succeeded", "{done}");
        // Forgetting afterwards is its own reviewed removal.
        let forget = clean(&f, &workspace, all(), None).unwrap();
        assert!(forget.get("pending_operation").is_none(), "{forget}");
        assert_ne!(forget["digest"], digest.as_str());
    }

    #[test]
    fn selected_cleanup_cancellation_reconciles_deletion_before_its_checkpoint() {
        let mut f = Fixture::new();
        let repository = Repository::new();
        let workspace = create(&f, &repository, "alpha");
        populate(&f.data(&workspace), "owned");
        let plan = clean(&f, &workspace, all(), None).unwrap();
        f.crash_at("remove_after_checkout");
        let admitted = clean(&f, &workspace, all(), plan["digest"].as_str()).unwrap();
        f.wait_crash("remove_after_checkout");
        f.call(Action::cancel(
            admitted["operation"]["id"].as_str().unwrap(),
            admitted["operation"]["generation_id"]
                .as_str()
                .map(str::to_owned),
        ))
        .unwrap();
        f.restart();
        f.recover(&admitted).unwrap();
        let done = f.settle(admitted["operation"]["id"].as_str().unwrap());
        assert_eq!(done["operation"]["detail"], "cleanup_cancelled", "{done}");
        assert_eq!(done["workspace"]["removal"]["checkout"], "deleted");
        assert!(f.data(&workspace).join("data/value").exists());
        assert_ne!(git(&repository.source, &["branch", "--list", "alpha"]), "");
    }

    #[test]
    fn selected_cleanup_cancelled_before_any_effect_does_not_retire_the_workspace() {
        let mut f = Fixture::new();
        let repository = Repository::new();
        let workspace = create(&f, &repository, "alpha");
        git(&repository.path("alpha"), &["checkout", "--detach"]);
        populate(&f.data(&workspace), "owned");
        let selection = CleanupSelection {
            discard_changes: false,
            worktree: false,
            branches: true,
            data: true,
            history: false,
        };
        let plan = clean(&f, &workspace, selection.clone(), None).unwrap();
        f.crash_at("reset_before_effects");
        let admitted = clean(&f, &workspace, selection, plan["digest"].as_str()).unwrap();
        f.wait_crash("reset_before_effects");
        f.call(Action::cancel(
            admitted["operation"]["id"].as_str().unwrap(),
            admitted["operation"]["generation_id"]
                .as_str()
                .map(str::to_owned),
        ))
        .unwrap();
        f.restart();
        f.recover(&admitted).unwrap();
        let done = f.settle(admitted["operation"]["id"].as_str().unwrap());
        assert_eq!(done["operation"]["phase"], "cancelled", "{done}");
        assert!(done["workspace"]["removal"].is_null(), "{done}");
        assert!(f.data(&workspace).join("data/value").exists());
        assert_ne!(git(&repository.source, &["branch", "--list", "alpha"]), "");
    }

    #[test]
    fn selected_cleanup_recovers_after_data_effects_without_forgetting_ownership() {
        let mut f = Fixture::new();
        let repository = Repository::new();
        let workspace = create(&f, &repository, "alpha");
        populate(&f.data(&workspace), "owned");
        let plan = clean(&f, &workspace, all(), None).unwrap();
        f.crash_at("reset_after_files");
        let admitted = clean(&f, &workspace, all(), plan["digest"].as_str()).unwrap();
        f.wait_crash("reset_after_files");
        f.restart();
        assert!(!repository.path("alpha").exists());
        assert_eq!(git(&repository.source, &["branch", "--list", "alpha"]), "");
        f.recover(&admitted).unwrap();
        let done = f.settle(admitted["operation"]["id"].as_str().unwrap());
        assert_eq!(done["operation"]["phase"], "succeeded", "{done}");
        assert!(done["operation"]["detail"].is_null(), "{done}");
        // The next manager finishes the removal and then forgets the record.
        assert_eq!(done["forgotten"]["forgotten"], true, "{done}");
        assert!(f.call(Action::Forget { workspace }).is_err());
    }

    fn remove(f: &Fixture, confirm: Option<&str>) -> Result<Value> {
        f.call(Action::Remove {
            workspace: "alpha".into(),
            delete_checkout: true,
            discard_changes: false,
            confirm: confirm.map(str::to_owned),
            request_id: id().unwrap(),
        })
    }

    #[test]
    fn retired_managed_checkout_remains_deletable_and_cannot_be_forgotten_first() {
        let mut f = Fixture::new();
        let repository = Repository::new();
        let workspace = create(&f, &repository, "alpha");
        create(&f, &repository, "beta");
        f.call(Action::Remove {
            workspace: workspace.clone(),
            delete_checkout: false,
            discard_changes: false,
            confirm: None,
            request_id: id().unwrap(),
        })
        .unwrap();
        assert_eq!(
            f.call(Action::Forget {
                workspace: workspace.clone()
            })
            .unwrap_err()
            .code,
            "checkout_retained"
        );
        let plan = f
            .call(Action::Remove {
                workspace: workspace.clone(),
                delete_checkout: true,
                discard_changes: false,
                confirm: None,
                request_id: id().unwrap(),
            })
            .unwrap();
        assert!(repository.path("alpha").exists());
        f.crash_at("remove_before_checkout");
        let operation = f
            .call(Action::Remove {
                workspace: workspace.clone(),
                delete_checkout: true,
                discard_changes: false,
                confirm: Some(plan["digest"].as_str().unwrap().into()),
                request_id: id().unwrap(),
            })
            .unwrap();
        f.wait_crash("remove_before_checkout");
        assert_eq!(
            f.engine()
                .reserve(
                    "replacement".into(),
                    &f.project,
                    &repository.path("alpha"),
                    &id().unwrap()
                )
                .unwrap_err()
                .code,
            "cleanup_pending"
        );
        f.restart();
        f.recover(&operation).unwrap();
        let done = f.settle(operation["operation"]["id"].as_str().unwrap());
        assert_eq!(done["operation"]["phase"], "succeeded", "{done}");
        assert!(!repository.path("alpha").exists());
        assert!(repository.path("beta").join("tracked").exists());
        assert_eq!(
            git(&repository.source, &["rev-parse", "alpha"]),
            repository.commit
        );
        f.call(Action::Forget { workspace }).unwrap();
    }

    #[test]
    fn repeating_an_interrupted_removal_continues_it() {
        let mut f = Fixture::new();
        let repository = Repository::new();
        let workspace = create(&f, &repository, "alpha");
        let plan = remove(&f, None).unwrap();
        let digest = plan["digest"].as_str().unwrap().to_owned();
        f.crash_at("remove_before_checkout");
        let first = remove(&f, Some(&digest)).unwrap();
        f.wait_crash("remove_before_checkout");
        f.restart();
        // The repeated preview shows the confirmed removal instead of refusing.
        let preview = remove(&f, None).unwrap();
        assert_eq!(preview["digest"], digest.as_str(), "{preview}");
        assert_eq!(preview["pending_operation"], first["operation"]["id"]);
        // A stale digest asks for a fresh review.
        assert_eq!(
            remove(&f, Some(&"0".repeat(64))).unwrap_err().code,
            "inventory_changed"
        );
        // Confirming it again takes over and finishes the same operation.
        let joined = remove(&f, Some(&digest)).unwrap();
        assert_eq!(joined["operation"]["id"], first["operation"]["id"]);
        let done = f.settle(joined["operation"]["id"].as_str().unwrap());
        assert_eq!(done["operation"]["phase"], "succeeded", "{done}");
        assert!(!repository.path("alpha").exists());
        // Once removed, a repeat by its ID reports that removal.
        let again = f
            .call(Action::Remove {
                workspace,
                delete_checkout: true,
                discard_changes: false,
                confirm: Some(digest),
                request_id: id().unwrap(),
            })
            .unwrap();
        assert_eq!(again["operation"]["id"], first["operation"]["id"]);
    }

    #[test]
    fn retired_checkout_cleanup_cannot_delete_a_new_live_attachment() {
        let f = Fixture::new();
        let repository = Repository::new();
        let workspace = create(&f, &repository, "alpha");
        f.call(Action::Remove {
            workspace: workspace.clone(),
            delete_checkout: false,
            discard_changes: false,
            confirm: None,
            request_id: id().unwrap(),
        })
        .unwrap();
        let (attachment, _) = f
            .engine()
            .reserve(
                "replacement".into(),
                &repository.source,
                &repository.path("alpha"),
                &id().unwrap(),
            )
            .unwrap();
        f.engine()
            .work(&attachment.id, &attachment.generation_id, false)
            .unwrap();
        let attached = attachment.workspace_id;
        assert_eq!(
            f.call(Action::Remove {
                workspace,
                delete_checkout: true,
                discard_changes: false,
                confirm: None,
                request_id: id().unwrap()
            })
            .unwrap_err()
            .code,
            "checkout_bound"
        );
        assert!(repository.path("alpha").exists());
        assert_eq!(
            f.call(Action::Status {
                workspace: attached
            })
            .unwrap()["state"],
            "stopped"
        );
    }

    #[test]
    fn pending_checkout_cleanup_reserves_its_path_against_new_creation() {
        let f = Fixture::new();
        let repository = Repository::new();
        let workspace = create(&f, &repository, "alpha");
        f.call(Action::Remove {
            workspace: workspace.clone(),
            delete_checkout: false,
            discard_changes: false,
            confirm: None,
            request_id: id().unwrap(),
        })
        .unwrap();
        let plan = f
            .call(Action::Remove {
                workspace: workspace.clone(),
                delete_checkout: true,
                discard_changes: false,
                confirm: None,
                request_id: id().unwrap(),
            })
            .unwrap();
        f.crash_at("remove_after_checkout");
        f.call(Action::Remove {
            workspace,
            delete_checkout: true,
            discard_changes: false,
            confirm: Some(plan["digest"].as_str().unwrap().into()),
            request_id: id().unwrap(),
        })
        .unwrap();
        f.wait_crash("remove_after_checkout");
        assert!(!repository.path("alpha").exists());
        let refused = f
            .engine()
            .reserve_git(
                "replacement".into(),
                &repository.source,
                &repository.path("alpha"),
                "replacement",
                true,
                None,
                &id().unwrap(),
            )
            .unwrap_err();
        assert_eq!(refused.code, "cleanup_pending");
        assert!(!repository.path("alpha").exists());
    }

    #[test]
    fn abandoned_git_preparation_deletes_only_proven_resources_without_finishing_creation() {
        for allocated in [false, true] {
            let f = Fixture::new();
            let repository = Repository::new();
            let destination = repository.path("alpha");
            let (op, _) = f
                .engine()
                .reserve_git(
                    "alpha".into(),
                    &repository.source,
                    &destination,
                    "alpha",
                    true,
                    None,
                    &id().unwrap(),
                )
                .unwrap();
            let mut store = f.engine().store.lock().unwrap();
            let mut state = store.state.clone();
            state.operations.get_mut(&op.id).unwrap().phase = Phase::RecoveryRequired;
            let workspace = state.workspaces.get_mut(&op.workspace_id).unwrap();
            workspace.state = RuntimeState::RecoveryRequired;
            if allocated {
                fs::create_dir(&destination).unwrap();
                let directory = storage::binding(&destination).unwrap();
                workspace.checkout = directory.clone();
                workspace.git_directory = Some(directory);
            }
            store.commit(state).unwrap();
            drop(store);
            let plan = remove(&f, None).unwrap();
            assert_eq!(plan["targets"]["checkout"]["preparation"], true);
            assert!(!f.data(&op.workspace_id).exists());
            let cleanup = remove(&f, Some(plan["digest"].as_str().unwrap())).unwrap();
            let done = f.settle(cleanup["operation"]["id"].as_str().unwrap());
            assert_eq!(done["operation"]["phase"], "succeeded", "{done}");
            assert!(!destination.exists());
            assert_eq!(git(&repository.source, &["branch", "--list", "alpha"]), "");
            f.call(Action::Forget {
                workspace: op.workspace_id,
            })
            .unwrap();
        }
    }

    #[test]
    fn removal_abandons_a_failed_git_preparation_deleting_only_its_proven_directory() {
        for (forget, new_branch) in [(false, false), (true, false), (false, true)] {
            let f = Fixture::new();
            let repository = Repository::new();
            let destination = repository.path("alpha");
            if !new_branch {
                git(&repository.source, &["branch", "alpha"]);
            }
            let reserve = |new_branch: bool| {
                f.engine().reserve_git(
                    "alpha".into(),
                    &repository.source,
                    &destination,
                    "alpha",
                    new_branch,
                    None,
                    &id().unwrap(),
                )
            };
            let (op, _) = reserve(new_branch).unwrap();
            // Git refuses the worktree after Hub reserved its destination folder.
            let intent = op.attach().git.clone().unwrap();
            let blocker = intent.common.path.join("worktrees");
            fs::write(&blocker, "owned fixture blocker").unwrap();
            let failure = f
                .engine()
                .work(&op.id, &op.generation_id, false)
                .unwrap_err();
            f.engine()
                .record_failure(&op.id, &op.generation_id, &failure)
                .unwrap();
            fs::remove_file(&blocker).unwrap();
            let refused = f
                .call(Action::Operation {
                    operation: op.id.clone(),
                })
                .unwrap();
            assert_ne!(refused["operation"]["phase"], "succeeded", "{refused}");
            let selection = CleanupSelection {
                history: forget,
                ..all()
            };
            let plan = clean(&f, "alpha", selection.clone(), None).unwrap();
            assert_eq!(plan["targets"]["checkout"]["preparation"], true, "{plan}");
            assert_eq!(plan["targets"]["branches"], serde_json::json!([]));
            let started = clean(&f, "alpha", selection, plan["digest"].as_str()).unwrap();
            let done = f.settle(started["operation"]["id"].as_str().unwrap());
            assert_eq!(done["operation"]["phase"], "succeeded", "{done}");
            assert!(done["operation"]["detail"].is_null(), "{done}");
            assert!(!destination.exists());
            // Neither the user's branch nor one Git created before failing has a
            // receipt proving it is Hub's, so both stay.
            assert_eq!(
                git(&repository.source, &["branch", "--list", "alpha"]),
                "  alpha"
            );
            // The manager forgets the record once the removal finished cleanly,
            // and answers for the removal it no longer registers.
            assert_eq!(done["forgotten"]["forgotten"] == true, forget, "{done}");
            if forget {
                let later = f
                    .call(Action::Operation {
                        operation: started["operation"]["id"].as_str().unwrap().into(),
                    })
                    .unwrap();
                assert_eq!(later["forgotten"]["forgotten"], true, "{later}");
                assert!(
                    f.call(Action::Forget {
                        workspace: op.workspace_id.clone(),
                    })
                    .is_err()
                );
            }
            // The name and destination are free for a new workspace on that branch.
            let (again, _) = reserve(false).unwrap();
            assert_ne!(again.workspace_id, op.workspace_id);
            f.engine()
                .work(&again.id, &again.generation_id, false)
                .unwrap();
            assert!(destination.join("tracked").exists());
        }
    }

    #[test]
    fn a_cancellation_after_cleanup_starts_keeps_the_abandoned_preparation() {
        let f = Fixture::new();
        let repository = Repository::new();
        let destination = repository.path("alpha");
        let (op, _) = f
            .engine()
            .reserve_git(
                "alpha".into(),
                &repository.source,
                &destination,
                "alpha",
                true,
                None,
                &id().unwrap(),
            )
            .unwrap();
        {
            let mut store = f.engine().store.lock().unwrap();
            let mut state = store.state.clone();
            state.operations.get_mut(&op.id).unwrap().phase = Phase::RecoveryRequired;
            let workspace = state.workspaces.get_mut(&op.workspace_id).unwrap();
            workspace.state = RuntimeState::RecoveryRequired;
            fs::create_dir(&destination).unwrap();
            let directory = storage::binding(&destination).unwrap();
            workspace.checkout = directory.clone();
            workspace.git_directory = Some(directory);
            store.commit(state).unwrap();
        }
        let plan = remove(&f, None).unwrap();
        // Stop after the cleanup's start-of-run cancellation check.
        f.crash_at("reset_before_effects");
        let cleanup = remove(&f, Some(plan["digest"].as_str().unwrap())).unwrap();
        f.wait_crash("reset_before_effects");
        let id = cleanup["operation"]["id"].as_str().unwrap();
        let (cancelled, workspace) = {
            let mut store = f.engine().store.lock().unwrap();
            let mut state = store.state.clone();
            state.operations.get_mut(id).unwrap().cancellation_requested = true;
            store.commit(state).unwrap();
            (
                store.state.operations[id].clone(),
                store.state.workspaces[&op.workspace_id].clone(),
            )
        };
        let inventory =
            super::super::read_inventory(cancelled.cleanup.as_ref().unwrap(), &workspace).unwrap();
        f.engine()
            .preparation_effects(&cancelled, &workspace, &inventory)
            .unwrap();
        let done = f.settle(id);
        assert_eq!(done["operation"]["phase"], "cancelled", "{done}");
        assert!(destination.exists());
    }

    #[test]
    fn abandoned_git_preparation_adopts_reciprocal_receipts_but_preserves_foreign_files() {
        let f = Fixture::new();
        let repository = Repository::new();
        let workspace = create(&f, &repository, "alpha");
        let mut store = f.engine().store.lock().unwrap();
        let mut state = store.state.clone();
        let registration = state.workspaces[&workspace].operation_id.clone();
        state.workspaces.get_mut(&workspace).unwrap().git_receipt = None;
        state.workspaces.get_mut(&workspace).unwrap().state = RuntimeState::RecoveryRequired;
        state.operations.get_mut(&registration).unwrap().phase = Phase::RecoveryRequired;
        store.commit(state).unwrap();
        drop(store);
        fs::write(repository.path("alpha").join("untracked"), "valuable").unwrap();
        assert_eq!(remove(&f, None).unwrap_err().code, "checkout_dirty");
        fs::remove_file(repository.path("alpha").join("untracked")).unwrap();
        let plan = remove(&f, None).unwrap();
        let cleanup = remove(&f, Some(plan["digest"].as_str().unwrap())).unwrap();
        let done = f.settle(cleanup["operation"]["id"].as_str().unwrap());
        assert_eq!(done["operation"]["phase"], "succeeded", "{done}");
        assert!(!repository.path("alpha").exists());
    }

    #[test]
    fn a_rebase_started_after_confirmation_blocks_checkout_recovery() {
        let mut f = Fixture::new();
        let repository = Repository::new();
        create(&f, &repository, "alpha");
        let checkout = repository.path("alpha");
        let plan = remove(&f, None).unwrap();
        f.crash_at("remove_before_checkout");
        let operation = remove(&f, Some(plan["digest"].as_str().unwrap())).unwrap();
        f.wait_crash("remove_before_checkout");
        canonic_hub_checkout::test_support::pause_rebase(&checkout);
        f.restart();
        f.recover(&operation).unwrap();
        let done = f.settle(operation["operation"]["id"].as_str().unwrap());
        assert_eq!(done["operation"]["phase"], "failed", "{done}");
        assert_eq!(done["operation"]["detail"], "checkout_in_progress");
        assert_eq!(remove(&f, None).unwrap_err().code, "checkout_in_progress");
        git(&checkout, &["rebase", "--abort"]);
        assert_eq!(
            fs::read_to_string(checkout.join("tracked")).unwrap(),
            "uncommitted work\n"
        );
        assert_eq!(remove(&f, None).unwrap_err().code, "checkout_dirty");
    }

    #[test]
    fn checkout_deletion_survives_manager_loss_on_both_sides_of_the_effect() {
        let mut f = Fixture::new();
        let repository = Repository::new();
        let alpha = create(&f, &repository, "alpha");
        create(&f, &repository, "beta");
        let checkout = repository.path("alpha");
        fs::write(repository.source.join("tracked"), "source edit\n").unwrap();
        // Ignored files never block deletion; untracked work does.
        fs::write(checkout.join(".env"), "ignored secret").unwrap();
        fs::write(checkout.join("draft"), "untracked work").unwrap();
        assert_eq!(remove(&f, None).unwrap_err().code, "checkout_dirty");
        fs::remove_file(checkout.join("draft")).unwrap();
        let plan = remove(&f, None).unwrap();
        assert_eq!(plan["targets"]["checkout"]["retained_branch"], "alpha");
        // Interrupted before Git ran, then the user started new work: refuse.
        f.crash_at("remove_before_checkout");
        let operation = remove(&f, Some(plan["digest"].as_str().unwrap())).unwrap();
        f.wait_crash("remove_before_checkout");
        f.restart();
        fs::write(checkout.join("draft"), "new work").unwrap();
        f.recover(&operation).unwrap();
        let done = f.settle(operation["operation"]["id"].as_str().unwrap());
        assert_eq!(done["operation"]["phase"], "failed");
        assert_eq!(done["operation"]["detail"], "checkout_changed");
        assert_eq!(
            fs::read_to_string(checkout.join("draft")).unwrap(),
            "new work"
        );
        fs::remove_file(checkout.join("draft")).unwrap();
        // Interrupted after Git removed the worktree: recovery verifies absence.
        let plan = remove(&f, None).unwrap();
        f.crash_at("remove_after_checkout");
        let operation = remove(&f, Some(plan["digest"].as_str().unwrap())).unwrap();
        f.wait_crash("remove_after_checkout");
        f.restart();
        assert!(!checkout.exists());
        f.recover(&operation).unwrap();
        let done = f.settle(operation["operation"]["id"].as_str().unwrap());
        assert_eq!(done["operation"]["phase"], "succeeded", "{done}");
        assert_eq!(done["workspace"]["removal"]["checkout"], "deleted");
        assert_eq!(
            done["operation"]["cleanup"]["results"]["checkout"]["absent"],
            1
        );
        assert_eq!(
            git(&repository.source, &["rev-parse", "alpha"]),
            repository.commit
        );
        assert_eq!(
            fs::read_to_string(repository.source.join("tracked")).unwrap(),
            "source edit\n"
        );
        assert!(repository.path("beta").join("tracked").exists());
        assert_eq!(
            f.call(Action::Status {
                workspace: "beta".into()
            })
            .unwrap()["checkout_observation"],
            "verified"
        );
        // A locked worktree refuses before an inventory exists.
        let beta = repository.path("beta");
        git(&beta, &["worktree", "lock", beta.to_str().unwrap()]);
        assert_eq!(
            f.call(Action::Remove {
                workspace: "beta".into(),
                delete_checkout: true,
                discard_changes: false,
                confirm: None,
                request_id: id().unwrap(),
            })
            .unwrap_err()
            .code,
            "checkout_locked"
        );
        git(&beta, &["worktree", "unlock", beta.to_str().unwrap()]);
        // The destination is free for a new registration.
        let (op, _) = f
            .engine()
            .reserve_git(
                "alpha".into(),
                &repository.source,
                &checkout,
                "alpha-again",
                true,
                None,
                &id().unwrap(),
            )
            .unwrap();
        assert_ne!(op.workspace_id, alpha);
        f.engine().work(&op.id, &op.generation_id, false).unwrap();
        assert!(checkout.join("tracked").exists());
    }

    #[test]
    fn forgotten_removal_outcome_survives_manager_exit_and_offline_operation_show() {
        let mut f = Fixture::new();
        let repository = Repository::new();
        let checkout = f.root.parent().unwrap().join("alpha");
        let (reg, _) = f
            .engine()
            .reserve_git(
                "alpha".into(),
                &repository.source,
                &checkout,
                "alpha",
                true,
                None,
                &id().unwrap(),
            )
            .unwrap();
        f.engine().work(&reg.id, &reg.generation_id, false).unwrap();
        let workspace = reg.workspace_id;
        let (_, done) = remove_all(&f, &workspace);
        let operation = done["operation"]["id"].as_str().unwrap().to_owned();
        assert_eq!(done["forgotten"]["forgotten"], true, "{done}");
        let forgets_path = f.root.join(super::super::forgets::FILE);
        assert!(forgets_path.is_file());
        // Stored outcomes freeze state-root and sibling-checkout paths.
        let raw = fs::read_to_string(&forgets_path).unwrap();
        let canonical_root = f.root.canonicalize().unwrap();
        assert!(
            !raw.contains(canonical_root.to_str().unwrap())
                && !raw.contains(f.root.to_str().unwrap())
                && !raw.contains(checkout.to_str().unwrap()),
            "persisted forgets should freeze state and sibling checkout paths: {raw}"
        );

        // Simulate idle manager exit: release the live Engine without deleting TempDir.
        super::super::super::engine::release(f.engine.take().unwrap());
        let snapshot = super::super::super::storage::Store::snapshot(&f.root).unwrap();
        let offline = super::super::super::inspection::inspect_state(
            &f.root,
            &snapshot,
            &super::super::super::Action::Operation {
                operation: operation.clone(),
            },
        )
        .unwrap();
        assert_eq!(offline["operation"]["id"], operation);
        assert_eq!(offline["operation"]["phase"], "succeeded");
        assert_eq!(offline["forgotten"]["forgotten"], true);
        assert_eq!(offline["live"], false);
        assert_eq!(offline["observation"], "offline");
        assert!(
            offline["forgotten"]["data_root"]
                .as_str()
                .unwrap()
                .starts_with(f.root.to_str().unwrap()),
            "thawed outcome should restore current paths: {offline}"
        );

        // Offline view satisfies the published operation_show MCP output schema.
        let catalog = crate::interface::mcp::catalog::catalog().unwrap();
        let contract = catalog.result_schema("operation_show").unwrap();
        let envelope = serde_json::json!({"version": 2, "ok": true, "data": offline});
        contract
            .validate(&canonic_mcp_kit::ToolResult::structured(envelope, false))
            .unwrap();

        // A freshly opened manager also answers operation_show and request retries.
        f.engine = Some(Arc::new(Engine::open(&f.root).unwrap()));
        let online = f.engine().operation(&operation).unwrap();
        assert_eq!(online["operation"]["id"], operation);
        assert_eq!(online["forgotten"]["forgotten"], true);
        let retried = f
            .engine()
            .cleanup_selected(&workspace, &all(), Some("any"), &operation)
            .unwrap();
        assert_eq!(retried["forgotten"]["forgotten"], true);
        assert_eq!(
            f.engine()
                .cleanup_selected(
                    &workspace,
                    &CleanupSelection {
                        history: false,
                        ..all()
                    },
                    Some("any"),
                    &operation
                )
                .unwrap_err()
                .code,
            "request_conflict"
        );
    }

    #[test]
    fn preserved_or_pending_forgotten_outcomes_survive_subsequent_removals_and_restarts() {
        let mut f = Fixture::new();
        let repository = Repository::new();
        let first = create(&f, &repository, "alpha");
        let (_, done) = remove_all(&f, &first);
        let first_op = done["operation"]["id"].as_str().unwrap().to_owned();
        let path = f.root.join(super::super::forgets::FILE);

        // Simulate a crash after forget committed but before the post-forget write:
        // a pending entry without `forgotten` still recovers offline and on restart.
        let mut stored: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        stored["entries"][0]["pending"] = serde_json::json!(true);
        stored["entries"][0]["view"]
            .as_object_mut()
            .unwrap()
            .remove("forgotten");
        fs::write(&path, serde_json::to_vec(&stored).unwrap()).unwrap();
        let pending_temp = f.root.join("removal-forgets.deadbeef.pending");
        fs::write(&pending_temp, "interrupted").unwrap();

        super::super::super::engine::release(f.engine.take().unwrap());
        let snapshot = super::super::super::storage::Store::snapshot(&f.root).unwrap();
        let recovered_offline = super::super::super::inspection::inspect_state(
            &f.root,
            &snapshot,
            &super::super::super::Action::Operation {
                operation: first_op.clone(),
            },
        )
        .unwrap();
        assert_eq!(recovered_offline["forgotten"]["forgotten"], true);

        f.engine = Some(Arc::new(Engine::open(&f.root).unwrap()));
        assert!(!pending_temp.exists(), "interrupted pending write cleaned");
        let recovered_online = f.engine().operation(&first_op).unwrap();
        assert_eq!(recovered_online["forgotten"]["forgotten"], true);

        // Corrupt and unrecognized future-version files are preserved even across
        // subsequent forgetting removals, and report outcome_not_persisted.
        for (name, content) in [
            ("beta", "{broken".to_owned()),
            (
                "gamma",
                serde_json::json!({"version": 2, "root_id": "future", "entries": []}).to_string(),
            ),
        ] {
            fs::write(&path, &content).unwrap();
            f.restart();
            assert_eq!(fs::read_to_string(&path).unwrap(), content);
            let ws = create(&f, &repository, name);
            let (_, removed) = remove_all(&f, &ws);
            assert_eq!(removed["forgotten"]["forgotten"], true, "{name}: {removed}");
            assert!(
                removed["outcome_not_persisted"].is_object(),
                "{name}: {removed}"
            );
            assert_eq!(
                fs::read_to_string(&path).unwrap(),
                content,
                "{name} must not overwrite preserved bytes"
            );
        }
    }

    fn write_task_goal(f: &Fixture, workspace: &str) {
        let _ = f
            .engine()
            .planning(
                "task_update",
                &crate::features::task::model::Input {
                    workspace: workspace.to_owned(),
                    if_revision: Some(0),
                    changes: vec![crate::features::task::model::Change {
                        op: "update".into(),
                        fields: serde_json::json!({"goal": "Finish work"}),
                        key: None,
                    }],
                    ..Default::default()
                },
            )
            .unwrap();
    }

    #[test]
    fn corrupt_or_missing_task_body_warns_instead_of_blocking_workspace_removal() {
        for (corrupt_kind, expected_check) in [
            ("digest", "digest"),
            ("missing", "body_missing"),
            ("symlink", "body_read"),
            ("missing_content_dir", "content_directory"),
        ] {
            let f = Fixture::new();
            let repository = Repository::new();
            let workspace = create(&f, &repository, "alpha");
            write_task_goal(&f, &workspace);
            let reference = f.engine().store.lock().unwrap().state.planning[&workspace].clone();
            let body_path = reference
                .directory
                .path
                .join(format!("{}.json", reference.digest));
            match corrupt_kind {
                "digest" => fs::write(&body_path, "{}").unwrap(),
                "missing" => fs::remove_file(&body_path).unwrap(),
                "symlink" => {
                    fs::remove_file(&body_path).unwrap();
                    let target = f.project.join("decoy.json");
                    fs::write(&target, "{}").unwrap();
                    std::os::unix::fs::symlink(&target, &body_path).unwrap();
                }
                "missing_content_dir" => {
                    fs::remove_dir_all(f.root.join("workspace-content")).unwrap();
                }
                _ => unreachable!(),
            }

            let Err(read_err) = f.engine().content_read(&workspace) else {
                panic!("{corrupt_kind}: expected corrupt_state refusal");
            };
            assert_eq!(read_err.code, "corrupt_state", "{corrupt_kind}");
            assert_eq!(read_err.context["check"], expected_check, "{corrupt_kind}");
            assert_eq!(
                read_err.context["next_actions"][0]["tool"],
                "workspace_remove"
            );

            let plan = clean(&f, &workspace, all(), None).unwrap();
            assert_eq!(plan["confirmation_required"], true);
            assert_eq!(
                plan["agent_usage"]["observations"][0]["task_unreadable"],
                true
            );
            let remove_cmd = crate::interface::cli::Command::Workspace {
                command: crate::interface::cli::WorkspaceCommand::Remove {
                    workspace: vec![workspace.clone()],
                    workspaces: Vec::new(),
                    removal: crate::interface::cli::RemovalOptions::default(),
                    confirm: None,
                    request_id: None,
                    dry_run: false,
                    no_wait: false,
                    allow_self_stop: false,
                },
            };
            let review = crate::interface::output::cleanup_review(
                &remove_cmd,
                &plan,
                crate::interface::output::Style::plain(true),
            );
            assert!(
                review.contains("Committed task record could not be read"),
                "{review}"
            );

            let applied = clean(&f, &workspace, all(), plan["digest"].as_str()).unwrap();
            let op_id = applied["operation"]["id"].as_str().unwrap().to_owned();
            let done = f.settle(&op_id);
            assert_eq!(done["operation"]["phase"], "succeeded", "{done}");
            assert_eq!(done["forgotten"]["forgotten"], true, "{done}");
            assert!(!repository.path("alpha").exists());
        }
    }

    #[test]
    fn task_becoming_unreadable_after_confirmation_refuses_without_deleting_checkout() {
        let f = Fixture::new();
        let repository = Repository::new();
        let workspace = create(&f, &repository, "alpha");
        write_task_goal(&f, &workspace);
        let plan = clean(&f, &workspace, all(), None).unwrap();
        let reference = f.engine().store.lock().unwrap().state.planning[&workspace].clone();
        let body_path = reference
            .directory
            .path
            .join(format!("{}.json", reference.digest));
        // Corrupt the task body after previewing with a healthy task.
        fs::write(&body_path, "{}").unwrap();
        assert_eq!(
            clean(&f, &workspace, all(), plan["digest"].as_str())
                .unwrap_err()
                .code,
            "inventory_changed"
        );
        assert!(repository.path("alpha").exists());
    }
}

#[test]
fn busy_tampered_and_misdirected_cleanups_refuse_without_effects() {
    let mut f = Fixture::new();
    let a = f.attach("acme", &f.checkout("a"));
    populate(&f.data(&a), "a");
    assert_eq!(
        f.call(Action::DataReset {
            workspace: "acme".into(),
            confirm: Some("0".repeat(64)),
            request_id: "not-an-id".into(),
        })
        .unwrap_err()
        .code,
        "request_id"
    );
    assert_eq!(
        f.call(Action::Remove {
            workspace: "acme".into(),
            delete_checkout: false,
            discard_changes: false,
            confirm: None,
            request_id: "not-an-id".into(),
        })
        .unwrap_err()
        .code,
        "request_id"
    );
    let plan = f.reset("acme", None).unwrap();
    f.crash_at("reset_before_effects");
    let operation = f
        .reset("acme", Some(plan["digest"].as_str().unwrap()))
        .unwrap();
    f.wait_crash("reset_before_effects");
    // The owning manager is still responsible for its own pending cleanup.
    assert_eq!(f.recover(&operation).unwrap_err().code, "cleanup_active");
    // Reconciliation's Compose settlement applies only to runtime generations;
    // it never turns a cleanup into an invocation error.
    assert_eq!(
        f.call(Action::Recover {
            operation: operation["operation"]["id"].as_str().unwrap().into(),
            generation: operation["operation"]["generation_id"]
                .as_str()
                .unwrap()
                .into(),
            settle_compose_creation: true,
        })
        .unwrap_err()
        .code,
        "cleanup_active"
    );
    f.restart();
    // A changed inventory file is never executed; the operation stays unresolved.
    let file = f.data(&a).join("cleanup").join(format!(
        "{}.json",
        operation["operation"]["id"].as_str().unwrap()
    ));
    let mut inventory: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    inventory["items"] = serde_json::json!([]);
    storage::atomic(&file, &serde_json::to_vec(&inventory).unwrap()).unwrap();
    f.recover(&operation).unwrap();
    let done = f.settle(operation["operation"]["id"].as_str().unwrap());
    assert_eq!(done["operation"]["phase"], "recovery_required");
    assert_eq!(done["operation"]["detail"], "corrupt_state");
    assert_eq!(
        fs::read_to_string(f.data(&a).join("data/value")).unwrap(),
        "a"
    );
    // A resolved operation is returned unchanged by a later recovery request.
    let retired = f
        .call(Action::Remove {
            workspace: "acme".into(),
            delete_checkout: false,
            discard_changes: false,
            confirm: None,
            request_id: id().unwrap(),
        })
        .unwrap_err();
    assert_eq!(retired.code, "cleanup_pending");
    // Cancelling and recovering resolves it without reading the inventory again.
    f.call(Action::cancel(
        operation["operation"]["id"].as_str().unwrap(),
        operation["operation"]["generation_id"]
            .as_str()
            .map(str::to_owned),
    ))
    .unwrap();
    f.recover(&operation).unwrap();
    let done = f.settle(operation["operation"]["id"].as_str().unwrap());
    assert_eq!(done["operation"]["phase"], "cancelled");
    assert_eq!(
        fs::read_to_string(f.data(&a).join("data/value")).unwrap(),
        "a"
    );
    assert_eq!(
        f.call(Action::Remove {
            workspace: "acme".into(),
            delete_checkout: false,
            discard_changes: false,
            confirm: None,
            request_id: id().unwrap(),
        })
        .unwrap()["workspace"]["state"],
        "removed"
    );
}

#[test]
fn admission_refuses_unreconciled_states() {
    let f = Fixture::new();
    let a = f.attach("acme", &f.checkout("a"));
    let state = f.engine().store.lock().unwrap().state.clone();
    let code = |state: &Registry, kind: &str, destructive: bool| {
        super::admissible(state, &f.engine().manager_id, &a, None, kind, destructive)
            .unwrap_err()
            .code
    };
    let mut removed = state.clone();
    removed.workspaces.get_mut(&a).unwrap().removal = Some(Tombstone {
        operation_id: id().unwrap(),
        removed_at: 0,
        checkout: "retained".into(),
    });
    assert_eq!(code(&removed, "remove", false), "workspace_removed");
    let mut unreconciled = state.clone();
    let registration = unreconciled.workspaces[&a].operation_id.clone();
    unreconciled
        .operations
        .get_mut(&registration)
        .unwrap()
        .phase = Phase::RecoveryRequired;
    assert_eq!(code(&unreconciled, "reset", true), "recovery_required");
    let mut unresolved = state.clone();
    unresolved.workspaces.get_mut(&a).unwrap().state = RuntimeState::RecoveryRequired;
    assert_eq!(code(&unresolved, "reset", true), "recovery_required");
    let mut active = state.clone();
    active.workspaces.get_mut(&a).unwrap().state = RuntimeState::Running;
    assert_eq!(code(&active, "reset", true), "runtime_active");
    let mut unprovisioned = state.clone();
    unprovisioned.workspaces.get_mut(&a).unwrap().data_receipt = None;
    assert_eq!(code(&unprovisioned, "reset", true), "runtime_state");
    super::admissible(
        &unprovisioned,
        &f.engine().manager_id,
        &a,
        None,
        "remove",
        false,
    )
    .unwrap();
    let template = state.operations[&registration].clone();
    // A cleanup that lost its generation or owner cannot publish results.
    let mut op = template;
    op.phase = Phase::EffectPending;
    assert_eq!(
        super::owned(&state, &op, &f.engine().manager_id)
            .unwrap_err()
            .code,
        "stale_generation"
    );
    // Planning refuses a workspace whose pinned paths name other folders.
    let mut workspace = state.workspaces[&a].clone();
    let mut pinned =
        crate::execution::process::plan::owned_paths(&f.data(&a).canonicalize().unwrap()).unwrap();
    let data = pinned.get_mut("data").unwrap();
    data.path = data.path.with_file_name("elsewhere");
    workspace.paths = pinned;
    assert_eq!(
        f.engine().reset_inventory(&workspace).unwrap_err().code,
        "path_replaced"
    );
    let empty = super::Inventory {
        before_remove: None,
        task_unreadable: false,
        version: RECEIPT_VERSION,
        workspace_id: a.clone(),
        kind: "remove".into(),
        roots: std::collections::BTreeMap::new(),
        items: Vec::new(),
    };
    assert_eq!(
        f.engine()
            .checkout_effects(&op, &state.workspaces[&a], &empty)
            .unwrap_err()
            .code,
        "corrupt_state"
    );
}

#[test]
fn workers_and_recovery_requests_respect_generations_owners_and_outcomes() {
    let mut f = Fixture::new();
    let a = f.attach("acme", &f.checkout("a"));
    populate(&f.data(&a), "a");
    let attach_request = f.engine().store.lock().unwrap().state.workspaces[&a]
        .operation_id
        .clone();
    assert_eq!(
        f.call(Action::Remove {
            workspace: "acme".into(),
            delete_checkout: false,
            discard_changes: false,
            confirm: None,
            request_id: attach_request,
        })
        .unwrap_err()
        .code,
        "request_conflict"
    );
    assert_eq!(
        f.call(Action::Recover {
            operation: id().unwrap(),
            generation: id().unwrap(),
            settle_compose_creation: false,
        })
        .unwrap_err()
        .code,
        "operation_missing"
    );
    let plan = f.reset("acme", None).unwrap();
    let digest = plan["digest"].as_str().unwrap().to_owned();
    f.crash_at("reset_before_effects");
    let request = id().unwrap();
    let confirm = |request: &str| Action::DataReset {
        workspace: "acme".into(),
        confirm: Some(digest.clone()),
        request_id: request.into(),
    };
    let operation = f.call(confirm(&request)).unwrap();
    let op_id = operation["operation"]["id"].as_str().unwrap().to_owned();
    let generation = operation["operation"]["generation_id"]
        .as_str()
        .unwrap()
        .to_owned();
    f.wait_crash("reset_before_effects");
    // A retry with the same request and digest returns the recorded operation.
    assert_eq!(
        f.call(confirm(&request)).unwrap()["operation"]["id"],
        op_id.as_str()
    );
    assert_eq!(
        f.engine()
            .run_cleanup(&op_id, &id().unwrap())
            .unwrap_err()
            .code,
        "stale_generation"
    );
    f.restart();
    assert_eq!(
        f.engine()
            .run_cleanup(&op_id, &generation)
            .unwrap_err()
            .code,
        "recovery_required"
    );
    // A replaced root is reported and kept; the other roots are still reset.
    let cache = f.data(&a).join("cache");
    fs::rename(&cache, f.data(&a).join("moved-cache")).unwrap();
    fs::create_dir(&cache).unwrap();
    fs::write(cache.join("replacement"), "kept").unwrap();
    f.recover(&operation).unwrap();
    let done = f.settle(&op_id);
    assert_eq!(done["operation"]["phase"], "failed");
    assert_eq!(
        done["operation"]["cleanup"]["results"]["cache"]["failed"][0],
        "path_replaced"
    );
    assert_eq!(
        fs::read_to_string(cache.join("replacement")).unwrap(),
        "kept"
    );
    assert_eq!(fs::read_dir(f.data(&a).join("data")).unwrap().count(), 0);
    // Finished operations are returned unchanged and never rerun.
    assert_eq!(
        f.recover(&operation).unwrap()["operation"]["phase"],
        "failed"
    );
    f.engine().run_cleanup(&op_id, &generation).unwrap();
}

#[test]
fn a_refused_removal_is_retried_with_the_resources_it_kept() {
    let project = Path::new("/acme/project");
    let selection = crate::workspaces::model::CleanupSelection {
        discard_changes: false,
        worktree: false,
        branches: true,
        data: false,
        history: false,
    };
    let retry = super::retry_action(project, "acme", "remove", Some(&selection));
    assert_eq!(retry["tool"], "workspace_remove");
    assert_eq!(
        retry["arguments"]["keep"],
        serde_json::json!(["checkout", "data"])
    );
    assert!(retry["arguments"].get("forget").is_none());
    assert!(
        retry["command"]
            .as_str()
            .unwrap()
            .ends_with("workspace remove -w acme --keep checkout --keep data"),
        "{retry}"
    );
    let everything = crate::workspaces::model::CleanupSelection {
        discard_changes: true,
        worktree: true,
        branches: true,
        data: true,
        history: true,
    };
    let retry = super::retry_action(project, "acme", "remove", Some(&everything));
    assert!(retry["arguments"].get("keep").is_none(), "{retry}");
    assert_eq!(retry["arguments"]["discard_changes"], true);
    assert!(
        retry["arguments"].get("forget").is_none(),
        "forgetting is the default"
    );
    let record = crate::workspaces::model::CleanupSelection {
        history: false,
        ..everything
    };
    let retry = super::retry_action(project, "acme", "remove", Some(&record));
    assert_eq!(retry["arguments"]["keep"], serde_json::json!(["record"]));
    assert!(
        retry["command"]
            .as_str()
            .unwrap()
            .ends_with("--keep record --discard-changes"),
        "{retry}"
    );
}

#[test]
fn a_remove_before_stopping_refuses_only_what_stopping_cannot_fix() {
    let f = Fixture::new();
    let a = f.attach("acme", &f.checkout("a"));
    let state = storage::Store::snapshot(&f.root).unwrap();
    let mut active = state.clone();
    active.workspaces.get_mut(&a).unwrap().state = RuntimeState::Running;
    // Running work is for the stop to end, and checked again afterwards.
    super::removable_once_stopped(&active, &a, false).unwrap();
    let refused = super::removable(&active, &a).unwrap_err();
    assert_eq!(refused.code, "runtime_active");
    // The refusal names what blocks it and how to unblock it.
    assert_eq!(refused.context["executions"], serde_json::json!([]));
    let next = &refused.context["next_actions"];
    assert_eq!(next[0]["tool"], "process_stop");
    assert_eq!(next[0]["arguments"]["workspace"], a.as_str());
    assert_eq!(next[1]["tool"], "workspace_remove");
    assert_eq!(next[1]["confirmation_required"], true);
    // A refused data reset is retried as a data reset, never as a removal.
    let reset = super::admissible(&active, "", &a, None, "reset", true).unwrap_err();
    assert_eq!(reset.code, "runtime_active");
    assert_eq!(
        reset.context["next_actions"][1]["tool"],
        "workspace_data_reset"
    );
    let registration = active.workspaces[&a].operation_id.clone();
    active.operations.get_mut(&registration).unwrap().phase = Phase::RecoveryRequired;
    assert_eq!(
        super::removable_once_stopped(&active, &a, false)
            .unwrap_err()
            .code,
        "recovery_required"
    );
    let mut removed = state;
    removed.workspaces.get_mut(&a).unwrap().removal = Some(Tombstone {
        operation_id: id().unwrap(),
        removed_at: 0,
        checkout: "retained".into(),
    });
    assert_eq!(
        super::removable_once_stopped(&removed, &a, false)
            .unwrap_err()
            .code,
        "workspace_removed"
    );
}

#[test]
#[cfg(unix)]
fn forgetting_removes_legacy_recovery_controls_and_preserves_other_workspaces_on_replay() {
    let mut f = Fixture::new();
    let a = f.attach("acme", &f.checkout("a"));
    let b = f.attach("other", &f.checkout("b"));
    let (a_run, a_control) = retained_runtime_recovery(&f, &a);
    let (b_run, b_control) = retained_runtime_recovery(&f, &b);
    storage::Store::snapshot(&f.root).unwrap();
    f.call(Action::Remove {
        workspace: a.clone(),
        delete_checkout: false,
        discard_changes: false,
        confirm: None,
        request_id: id().unwrap(),
    })
    .unwrap();
    assert_eq!(f.engine().forget_workspace(&a).unwrap()["forgotten"], true);
    // A commit alone does not validate references; replay must remain usable.
    let state = storage::Store::snapshot(&f.root).unwrap();
    assert!(!state.workspaces.contains_key(&a));
    assert!(!state.runs.contains_key(&a_run));
    assert!(!state.controls.contains_key(&a_control));
    assert!(state.runs.contains_key(&b_run));
    assert!(state.controls.contains_key(&b_control));
    f.restart();
    assert_eq!(
        f.call(Action::Status { workspace: b }).unwrap()["state"],
        "stopped"
    );
    assert!(
        f.engine()
            .store
            .lock()
            .unwrap()
            .state
            .controls
            .contains_key(&b_control)
    );
}

/// Reproduce a valid retained workspace-wide runtime outside the execution book,
/// then record recovery through the real control API without launching work.
#[cfg(unix)]
fn retained_runtime_recovery(f: &Fixture, workspace: &str) -> (String, String) {
    use crate::workspaces::manager::control;

    let generation = id().unwrap();
    let operation_id = id().unwrap();
    {
        let mut store = f.engine().store.lock().unwrap();
        let mut state = store.state.clone();
        let mut operation = state.operations[&state.workspaces[workspace].operation_id].clone();
        operation.id.clone_from(&operation_id);
        operation.generation_id.clone_from(&generation);
        operation.runtime_id = Some(generation.clone());
        operation.runtime_command = Some("start".into());
        state.workspaces.get_mut(workspace).unwrap().runtime_id = Some(generation.clone());
        state.operations.insert(operation_id.clone(), operation);
        state
            .requests
            .insert(operation_id.clone(), operation_id.clone());
        let run = serde_json::from_value(serde_json::json!({
            "id":generation,"workspace_id":workspace,"operation_id":operation_id,
            "manager_id":f.engine().manager_id,"plan_path":"/unused/acme/plan.json",
            "plan_digest":"digest","inputs_digest":"digest","environment_digest":"digest",
            "environment_keys":[],"state":"stopped","stop_requested":false,
            "failure":null,"cleanup_errors":[],"storage":null,"services":{},"ports_released":true
        }))
        .unwrap();
        state.runs.insert(generation.clone(), run);
        store.commit(state).unwrap();
    }
    let request = id().unwrap();
    f.engine()
        .control(&control::Request {
            control_version: control::VERSION,
            request_id: request.clone(),
            action: control::Action::RecoverGeneration {
                generation: generation.clone(),
                operation: operation_id,
            },
        })
        .unwrap();
    (generation, request)
}

#[test]
fn forgetting_keeps_a_shared_project_and_drops_one_left_without_workspaces() {
    let f = Fixture::new();
    let root = f.attach("source", &f.project);
    let a = f.attach("acme", &f.checkout("a"));
    let b = f.attach("other", &f.checkout("b"));
    let mut store = f.engine().store.lock().unwrap();
    let project = store.state.workspaces[&a].project_id.clone();
    let mut state = store.state.clone();
    let registration = state.workspaces[&a].operation_id.clone();
    let workspace = state.workspaces[&a].clone();
    super::forget(&mut state, &workspace);
    assert!(!state.workspaces.contains_key(&a));
    assert!(!state.operations.contains_key(&registration));
    assert!(!state.requests.values().any(|op| op == &registration));
    assert!(
        state.projects.contains_key(&project),
        "b still belongs to it"
    );
    // The registry's own validation accepts each result.
    store.commit(state.clone()).unwrap();
    let workspace = state.workspaces[&b].clone();
    super::forget(&mut state, &workspace);
    assert!(
        state.projects.contains_key(&project),
        "root still belongs to it"
    );
    store.commit(state.clone()).unwrap();
    let workspace = state.workspaces[&root].clone();
    super::forget(&mut state, &workspace);
    assert!(state.projects.is_empty());
    store.commit(state).unwrap();
}

#[test]
fn forgetting_finds_temporary_files_that_data_reset_leaves_out() {
    let f = Fixture::new();
    let a = f.attach("acme", &f.checkout("a"));
    let tmp = f.root.parent().unwrap().join("generation-tmp");
    fs::create_dir(&tmp).unwrap();
    let binding = storage::binding(&tmp).unwrap();
    let run = |errors: &[&str]| -> crate::execution::process::model::Run {
        let mut run: crate::execution::process::model::Run = serde_json::from_value(serde_json::json!({
            "id":"generation","workspace_id":a,"operation_id":"operation","manager_id":"manager",
            "plan_path":"/unused","plan_digest":"digest","inputs_digest":"digest","environment_digest":"digest","environment_keys":[],
            "state":"stopped","stop_requested":false,"failure":"command_failed","cleanup_errors":errors,"storage":null,"services":{}
        }))
        .unwrap();
        run.storage = Some(crate::execution::process::model::GenerationReceipt {
            root_id: "root".into(),
            workspace_id: a.clone(),
            generation_id: "generation".into(),
            plan_digest: "digest".into(),
            root: binding.clone(),
            data: binding.clone(),
            directory: binding.clone(),
            services: std::collections::BTreeMap::new(),
            paths: std::collections::BTreeMap::from([("tmp".into(), binding.clone())]),
        });
        run
    };
    let workspace = f.engine().store.lock().unwrap().state.workspaces[&a].clone();
    let unlisted = |run: crate::execution::process::model::Run| {
        f.engine()
            .store
            .lock()
            .unwrap()
            .state
            .runs
            .insert(run.id.clone(), run);
        f.engine().unlisted_temporary(&workspace).unwrap()
    };
    // An empty folder, or one that data reset covers, is not reported.
    assert_eq!(unlisted(run(&["route_withdrawal"])), None);
    fs::write(tmp.join("partial"), "unconfirmed").unwrap();
    assert_eq!(unlisted(run(&[])), None);
    // Files left by a generation whose cleanup reported errors are named.
    assert_eq!(unlisted(run(&["route_withdrawal"])), Some(binding.path));
}

#[test]
fn retained_volume_receipts_skip_released_objects_and_refuse_conflicts() {
    let object = |created: &str| serde_json::json!({"id":"acme_data","name":"acme_data","created":created,"labels":{}});
    let run = |id: &str, created: &str| -> crate::execution::process::model::Run {
        serde_json::from_value(serde_json::json!({
            "id":id,"workspace_id":"workspace","operation_id":"operation","manager_id":"manager",
            "plan_path":"/unused","plan_digest":"digest","inputs_digest":"digest","environment_digest":"digest","environment_keys":[],
            "state":"stopped","stop_requested":false,"failure":null,"cleanup_errors":[],"storage":null,
            "services":{"infra":{"guard":null,"phase":"stopped","report":{
                "compose":{"engine":"engine","containers":{},"networks":{},"volumes":{"acme_data":object(created)}},
                "generation_id":id,"service":"infra","guard":{"pid":0,"birth_seconds":0,"birth_micros":0},
                "phase":"cleaned","application":null,"members":[],"exit_code":null,"signal":null,"healthy":false,"cleaned":true,"issues":[]
            }}}
        }))
        .unwrap()
    };
    let f = Fixture::new();
    let a = f.attach("acme", &f.checkout("a"));
    let mut workspace = f.engine().store.lock().unwrap().state.workspaces[&a].clone();
    let runs = [run("old", "first"), run("new", "second")];
    assert_eq!(
        super::retained_volumes(&runs, &workspace).unwrap_err().code,
        "compose_volume_changed"
    );
    workspace
        .released_volumes
        .push(crate::execution::compose::Released {
            engine: "engine".into(),
            object: serde_json::from_value(object("first")).unwrap(),
        });
    let retained = super::retained_volumes(&runs, &workspace).unwrap();
    assert_eq!(retained.len(), 1);
    assert_eq!(retained[0].0, "new");
    // An inspection view reports an unreadable inventory instead of failing.
    let mut state = f.engine().store.lock().unwrap().state.clone();
    workspace.released_volumes.clear();
    for run in runs {
        state.runs.insert(
            run.id.clone(),
            crate::execution::process::model::Run {
                workspace_id: a.clone(),
                ..run
            },
        );
    }
    let view = super::tombstone_view(&f.root, &state, &workspace);
    assert_eq!(view["retained_volumes"]["error"], "compose_volume_changed");
}
