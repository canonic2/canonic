//! Real file recovery with host-controlled eligibility, grants and results.
#![cfg(feature = "relay")]

use canonic_agent_kit::dispatch::{Acknowledgement, Binding, Recovery, TaskStore, Tasks};
use serde_json::{Value, json};

#[path = "task_recovery/followups.rs"]
mod followups;
#[path = "task_recovery/restart.rs"]
mod restart;
#[path = "task_recovery/starts.rs"]
mod starts;
#[path = "task_recovery/unread.rs"]
mod unread;
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

fn binding(agent: &str) -> Binding {
    Binding {
        agent: agent.into(),
        account: "acme".into(),
        workspace: "project".into(),
        environment: "local".into(),
    }
}

fn tree() -> Tasks {
    Tasks::new(binding("parent"), BTreeSet::from(["read".into()]))
}

fn setup() -> (tempfile::TempDir, PathBuf, TaskStore) {
    let root = tempfile::tempdir().expect("private directory");
    let path = root
        .path()
        .canonicalize()
        .expect("resolve directory")
        .join("group.json");
    let store = TaskStore::create(path.clone(), "one", tree()).expect("new task store");
    (root, path, store)
}

fn reopen(path: &Path) -> TaskStore {
    TaskStore::open(path.to_owned(), "one", |_, task| {
        task.binding.account == "acme"
    })
    .expect("restore authorized group")
}

fn child(tasks: &mut Tasks) -> u64 {
    tasks
        .delegate(0, binding("worker"), BTreeSet::new())
        .expect("admit worker")
}

#[test]
fn a_restarted_child_only_wakes_its_parent_with_the_continuation_result() {
    let (_root, path, mut store) = setup();
    let (id, first) = store
        .update(|tasks| {
            let id = child(tasks);
            Ok((id, tasks.begin_turn(id)?))
        })
        .unwrap();
    drop(store);
    let mut store = reopen(&path);
    let old = store.tasks().get(id).unwrap().turn().unwrap();
    assert_eq!(old.key(), first.key());
    let retry = store
        .update(|tasks| tasks.recover_turn(id, old, Recovery::Continue { limit: 3 }))
        .unwrap();
    assert!(!retry.waiting());
    assert_ne!(retry.key(), old.key());
    assert!(store.update(|tasks| tasks.end_turn(id, old)).is_err());
    assert!(
        store
            .update(|tasks| tasks.finish_with_result(id, "interrupted".into()))
            .is_err()
    );
    assert_eq!(store.tasks().get(0).unwrap().pending_results(), 0);
    store
        .update(|tasks| {
            tasks.end_turn(id, retry)?;
            tasks.finish_with_result(id, "finished".into())
        })
        .unwrap();
    let mut store = reopen(&path);
    store
        .update(|tasks| {
            let batch = tasks.claim_results(0, 0)?.unwrap();
            assert_eq!(batch.results.len(), 1);
            assert_eq!(batch.results[0].text, "finished");
            let receipt = batch.receipt;
            tasks.acknowledge(0, receipt, Acknowledgement::Accepted)
        })
        .unwrap();
    assert!(reopen(&path).update(|tasks| Ok(child(tasks))).unwrap() > id);
}

#[test]
fn consecutive_restart_limit_waits_for_fresh_input_and_preserves_an_explicit_wait() {
    let (_root, path, mut store) = setup();
    let mut turn = store.update(|tasks| tasks.begin_turn(0)).unwrap();
    let retry = Recovery::Continue { limit: 3 };
    for count in 1..=3 {
        store = reopen(&path);
        turn = store
            .update(|tasks| tasks.recover_turn(0, turn, retry))
            .unwrap();
        assert_eq!(turn.retries(), count);
        assert!(!turn.waiting());
    }
    let wait = store
        .update(|tasks| tasks.recover_turn(0, turn, retry))
        .unwrap();
    store = reopen(&path);
    assert!(store.tasks().get(0).unwrap().turn().unwrap().waiting());
    assert!(
        store
            .update(|tasks| tasks.recover_turn(0, wait, retry))
            .is_err()
    );
    assert!(store.update(|tasks| tasks.finish(0)).is_err());
    assert!(
        store
            .update(|tasks| tasks.delegate(0, binding("worker"), BTreeSet::new()))
            .is_err()
    );
    let input = store
        .update(|tasks| tasks.recover_turn(0, wait, Recovery::Input))
        .unwrap();
    assert!(!input.waiting());
    assert_eq!(input.retries(), 0);
    let approval = store
        .update(|tasks| tasks.recover_turn(0, input, Recovery::Wait))
        .unwrap();
    assert!(
        reopen(&path)
            .update(|tasks| tasks.recover_turn(0, approval, retry))
            .is_err()
    );
}

#[test]
fn child_output_does_not_answer_a_waiting_parents_question() {
    let (_root, path, mut store) = setup();
    let wait = store
        .update(|tasks| {
            let id = child(tasks);
            let turn = tasks.begin_turn(0)?;
            let wait = tasks.recover_turn(0, turn, Recovery::Wait)?;
            tasks.finish_with_result(id, "a".repeat(256 * 1024))?;
            Ok(wait)
        })
        .unwrap();
    let mut store = reopen(&path);
    assert!(
        store
            .update(|tasks| tasks.claim_results(0, 1).map(|_| ()))
            .is_err()
    );
    store
        .update(|tasks| {
            tasks.recover_turn(0, wait, Recovery::Input)?;
            let later = child(tasks);
            assert!(tasks.finish_with_result(later, "b".into()).is_err());
            let batch = tasks.claim_results(0, 2)?.unwrap();
            assert_eq!(batch.results.len(), 1);
            assert_eq!(batch.results[0].text.len(), 256 * 1024);
            Ok(())
        })
        .unwrap();
}

#[test]
fn disabling_continuation_can_settle_cancellation_in_one_update() {
    let (_root, path, mut store) = setup();
    let id = store
        .update(|tasks| {
            let id = child(tasks);
            tasks.begin_turn(id)?;
            Ok(id)
        })
        .unwrap();
    let mut store = reopen(&path);
    let interrupted = store.tasks().get(id).unwrap().turn().unwrap();
    store
        .update(|tasks| {
            tasks.end_turn(id, interrupted)?;
            tasks.finish_with_result(id, "cancelled".into())
        })
        .unwrap();
    let store = reopen(&path);
    assert!(store.tasks().get(id).is_none());
    assert_eq!(store.tasks().get(0).unwrap().pending_results(), 1);
}

#[test]
fn a_lost_reply_preserves_the_exact_offer_and_a_later_result_across_restarts() {
    let (_root, path, mut store) = setup();
    let (sent, later) = store
        .update(|tasks| {
            let one = child(tasks);
            let two = child(tasks);
            tasks.finish_with_result(one, "one".into())?;
            Ok((tasks.claim_results(0, 1)?.unwrap().receipt, two))
        })
        .unwrap();
    store
        .update(|tasks| tasks.finish_with_result(later, "two".into()))
        .unwrap();
    let mut store = reopen(&path);
    assert!(
        store
            .update(|tasks| tasks.claim_results(0, u64::MAX).map(|_| ()))
            .is_err()
    );
    let offered = store.tasks().get(0).unwrap().offered().unwrap();
    assert_eq!(offered.receipt.key(), sent.key());
    assert_eq!(offered.results.len(), 1);
    assert_eq!(offered.results[0].text, "one");
    let receipt = offered.receipt;
    store
        .update(|tasks| tasks.acknowledge(0, receipt, Acknowledgement::Accepted))
        .unwrap();
    let mut store = reopen(&path);
    assert!(store.tasks().get(0).unwrap().offered().is_none());
    store
        .update(|tasks| {
            let batch = tasks.claim_results(0, 2)?.unwrap();
            assert_eq!(batch.results.len(), 1);
            assert_eq!(batch.results[0].child, later);
            let receipt = batch.receipt;
            tasks.acknowledge(0, receipt, Acknowledgement::RetryAt(32))
        })
        .unwrap();
    let mut store = reopen(&path);
    let (held, deadline) = store.tasks().get(0).unwrap().held().unwrap();
    assert_eq!(deadline, Some(32));
    store
        .update(|tasks| {
            assert!(tasks.claim_results(0, 31)?.is_none());
            tasks.parent_ready(0, held)?;
            let receipt = tasks.claim_results(0, 31)?.unwrap().receipt;
            tasks.acknowledge(0, receipt, Acknowledgement::Blocked)
        })
        .unwrap();
    let mut store = reopen(&path);
    assert!(store.update(|tasks| tasks.parent_ready(0, held)).is_err());
    assert!(
        store
            .update(|tasks| Ok(tasks.claim_results(0, u64::MAX)?.is_none()))
            .unwrap()
    );
}

#[test]
fn stale_writer_cannot_replay_the_same_tree_after_a_competing_turn_finished() {
    let (_root, path, mut store) = setup();
    let mut old = reopen(&path);
    let turn = store.update(|tasks| tasks.begin_turn(0)).unwrap();
    store.update(|tasks| tasks.end_turn(0, turn)).unwrap();
    let committed = fs::read(&path).unwrap();
    assert!(old.update(|tasks| tasks.begin_turn(0)).is_err());
    assert!(old.tasks().get(0).unwrap().turn().is_none());
    assert!(
        store
            .update(|tasks| {
                child(tasks);
                tasks.finish(0)
            })
            .is_err()
    );
    assert!(
        store
            .update(|tasks| {
                *tasks = tree();
                Ok(())
            })
            .is_err()
    );
    assert!(store.tasks().get(0).unwrap().children().is_empty());
    assert!(TaskStore::create(path.clone(), "one", tree()).is_err());
    assert_eq!(fs::read(&path).unwrap(), committed);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o077, 0);
    }
}

#[test]
fn restored_stop_rebuilds_descendants_and_revocation_refuses_the_group() {
    let (_root, path, mut store) = setup();
    let (parent, worker) = store
        .update(|tasks| {
            let parent = child(tasks);
            let worker = tasks.delegate(parent, binding("nested"), BTreeSet::new())?;
            tasks.begin_turn(worker)?;
            assert_eq!(tasks.stop(parent)?, [worker, parent]);
            Ok((parent, worker))
        })
        .unwrap();
    assert!(TaskStore::open(path.clone(), "two", |_, _| true).is_err());
    assert!(TaskStore::open(path.clone(), "one", |id, _| id != worker).is_err());
    let moved = path.with_extension("copy");
    fs::copy(&path, &moved).unwrap();
    assert!(TaskStore::open(moved, "one", |_, _| true).is_err());
    let mut store = reopen(&path);
    assert!(
        store
            .tasks()
            .get(parent)
            .unwrap()
            .children()
            .contains(&worker)
    );
    assert!(store.tasks().get(worker).unwrap().stopping());
    assert!(store.update(|tasks| tasks.finish(parent)).is_err());
    store
        .update(|tasks| {
            tasks.finish(worker)?;
            tasks.finish(parent)?;
            tasks.finish(0)
        })
        .unwrap();
    assert!(reopen(&path).tasks().get(0).is_none());
}

#[cfg(unix)]
#[test]
fn a_failed_status_reply_preserves_the_child_result_until_confirmed_delivery() {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;

    let (_root, path, mut store) = setup();
    let first = store
        .update(|tasks| {
            let id = child(tasks);
            tasks.finish_with_result(id, "first".into())?;
            Ok(id)
        })
        .unwrap();
    let read = |store: &TaskStore| store.tasks().get(0).unwrap().queued_results()[0].clone();
    let (mut writer, peer) = UnixStream::pair().unwrap();
    drop(peer);
    assert!(writer.write_all(read(&store).text.as_bytes()).is_err());
    drop(store);

    let mut store = reopen(&path);
    let result = read(&store);
    assert_eq!(result.child, first);
    let (mut writer, mut peer) = UnixStream::pair().unwrap();
    writer.write_all(result.text.as_bytes()).unwrap();
    drop(writer);
    let mut received = String::new();
    peer.read_to_string(&mut received).unwrap();
    assert_eq!(received, "first");

    let later = store
        .update(|tasks| {
            let id = child(tasks);
            tasks.finish_with_result(id, "later".into())?;
            Ok(id)
        })
        .unwrap();
    assert_eq!(store.tasks().get(0).unwrap().pending_results(), 2);
    store
        .update(|tasks| {
            assert!(tasks.acknowledge_queued(0, result.child)?);
            assert!(!tasks.acknowledge_queued(0, result.child)?);
            Ok(())
        })
        .unwrap();
    let recovered = reopen(&path);
    assert_eq!(recovered.tasks().get(0).unwrap().pending_results(), 1);
    assert_eq!(read(&recovered).child, later);
}

#[test]
fn partial_acknowledgement_rewrites_a_queued_wake_without_changing_an_offer() {
    let (_root, path, mut store) = setup();
    let (first, second) = store
        .update(|tasks| {
            let first = child(tasks);
            let second = child(tasks);
            tasks.finish_with_result(first, "one".into())?;
            let receipt = tasks.claim_results(0, 1)?.unwrap().receipt;
            tasks.acknowledge(0, receipt, Acknowledgement::Blocked)?;
            tasks.finish_with_result(second, "two".into())?;
            assert_eq!(tasks.get(0).unwrap().queued_results().len(), 2);
            assert!(tasks.acknowledge_queued(0, first)?);
            Ok((first, second))
        })
        .unwrap();
    let mut store = reopen(&path);
    let queued = store.tasks().get(0).unwrap().queued_results();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].text, "two");
    store
        .update(|tasks| {
            assert!(!tasks.acknowledge_queued(0, first)?);
            let receipt = tasks.claim_results(0, 2)?.unwrap().receipt;
            let later = child(tasks);
            tasks.finish_with_result(later, "later".into())?;
            assert!(tasks.acknowledge_queued(0, second).is_err());
            assert!(tasks.acknowledge_queued(0, later)?);
            assert_eq!(
                tasks.get(0).unwrap().offered().unwrap().results[0].child,
                second
            );
            tasks.acknowledge(0, receipt, Acknowledgement::Blocked)?;
            assert!(tasks.acknowledge_queued(0, second)?);
            assert!(tasks.get(0).unwrap().held().is_none());
            assert!(tasks.get(0).unwrap().queued_results().is_empty());
            Ok(())
        })
        .unwrap();
    assert_eq!(reopen(&path).tasks().get(0).unwrap().pending_results(), 0);
}

#[test]
fn invalid_graph_foreign_grants_and_unsupported_versions_fail_before_authorization() {
    let (_root, path, mut store) = setup();
    store
        .update(|tasks| {
            let done = child(tasks);
            child(tasks);
            tasks.finish_with_result(done, "private text".into())?;
            tasks.claim_results(0, 1)?;
            Ok(())
        })
        .unwrap();
    let snapshot: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    for (pointer, value) in [
        ("/live/1/0", json!(0)),
        ("/live/1/1/parent", json!(2)),
        ("/live/1/1/grants", json!(["write"])),
        ("/live/0/1/stopping", json!(true)),
        ("/live/0/1/inbox/results/0/child", json!(2)),
        ("/live/0/1/inbox/state/offered/count", json!(2)),
        ("/next", json!(1)),
        ("/schema", json!(5)),
    ] {
        let mut corrupted = snapshot.clone();
        *corrupted.pointer_mut(pointer).unwrap() = value;
        let bytes = serde_json::to_vec(&corrupted).unwrap();
        fs::write(&path, &bytes).unwrap();
        let error = TaskStore::open(path.clone(), "one", |_, _| panic!("invalid task"))
            .err()
            .unwrap();
        assert!(!error.message.contains("private text"));
        if pointer == "/schema" {
            assert_eq!(error.code, "agent_snapshot_version");
        }
        assert!(store.update(|tasks| tasks.finish(2)).is_err());
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }
}
