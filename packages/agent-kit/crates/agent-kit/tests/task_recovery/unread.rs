//! Receipt-aware steers survive restarts before parent consumption.
use super::{
    Acknowledgement, Path, Recovery, TaskStore, Tasks, Value, child, fs, json, reopen, setup,
};
use canonic_agent_kit::dispatch::{Consumption, PromptStart, Receipt, StartFailure, TaskTurn};

const FAILED: PromptStart = PromptStart::FailedBeforeDelivery(StartFailure::Transient);

fn snapshot(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).expect("task file")).expect("snapshot")
}

fn queue(tasks: &mut Tasks) -> u64 {
    let id = child(tasks);
    tasks
        .finish_with_result(id, format!("approved {id}"))
        .expect("queue");
    id
}

fn offer(store: &mut TaskStore) -> (TaskTurn, Receipt, u64) {
    store
        .update(|tasks| {
            let turn = tasks.begin_turn(0)?;
            let id = queue(tasks);
            let receipt = tasks.claim_results(0, 0)?.expect("initial result").receipt;
            Ok((turn, receipt, id))
        })
        .expect("commit before sending")
}

#[test]
fn queued_acceptance_survives_two_restarts_before_the_exact_reader_confirms() {
    let (_home, path, mut store) = setup();
    let (turn, receipt, id) = offer(&mut store);
    let mut stale = reopen(&path);
    store
        .update(|tasks| tasks.wait_for_read(0, turn, receipt))
        .unwrap();
    assert_eq!(snapshot(&path)["schema"], 3);
    assert!(
        stale
            .update(|tasks| tasks.acknowledge(0, receipt, Acknowledgement::Accepted))
            .is_err()
    );
    drop(store);
    let mut first = reopen(&path);
    let later = first
        .update(|tasks| {
            let later = queue(tasks);
            assert!(tasks.claim_results(0, 100).is_err());
            assert!(
                tasks
                    .acknowledge(0, receipt, Acknowledgement::Accepted)
                    .is_err()
            );
            assert!(tasks.acknowledge_queued(0, id).is_err());
            assert!(tasks.failed_delivery(0, receipt, FAILED, 0, &[1]).is_err());
            assert!(tasks.end_turn(0, turn).is_err());
            assert!(tasks.recover_turn(0, turn, Recovery::Wait).is_err());
            Ok(later)
        })
        .unwrap();
    drop(first);
    let mut restored = reopen(&path);
    let task = restored.tasks().get(0).unwrap();
    assert_eq!(task.pending_results(), 2);
    assert!(task.offered().is_none() && task.held().is_none());
    assert_eq!(task.queued_results()[0].child, later);
    let (parent, active, batch) = restored.tasks().unread_results().next().unwrap();
    assert_eq!(restored.tasks().unread_results().count(), 1);
    assert_eq!(parent, 0);
    assert_eq!(active.key(), turn.key());
    assert_eq!(batch.receipt.key(), receipt.key());
    assert_eq!(batch.results.len(), 1);
    assert_eq!(batch.results[0].child, id);
    let current = batch.receipt;
    restored
        .update(|tasks| {
            tasks.confirm_read(parent, active, current, Consumption::Read)?;
            assert!(
                tasks
                    .confirm_read(parent, active, current, Consumption::Read)
                    .is_err()
            );
            tasks.end_turn(parent, active)
        })
        .unwrap();
    assert_eq!(snapshot(&path)["schema"], 1);
    let restored = reopen(&path);
    let parent = restored.tasks().get(0).unwrap();
    assert!(parent.unread().is_none());
    assert_eq!(parent.pending_results(), 1);
    assert_eq!(parent.queued_results()[0].child, later);
}

#[test]
fn only_a_known_drop_releases_a_batch_with_a_fresh_receipt_and_prior_budget() {
    let (_home, path, mut store) = setup();
    let (turn, first, id) = offer(&mut store);
    let second = store
        .update(|tasks| {
            tasks.failed_delivery(0, first, FAILED, 0, &[1])?;
            let second = tasks.claim_results(0, 1)?.unwrap().receipt;
            tasks.wait_for_read(0, turn, second)?;
            Ok(second)
        })
        .unwrap();
    assert_eq!(snapshot(&path)["schema"], 3);
    let mut store = reopen(&path);
    store
        .update(|tasks| {
            assert!(
                tasks
                    .confirm_read(0, turn, first, Consumption::Read)
                    .is_err()
            );
            tasks.confirm_read(0, turn, second, Consumption::Dropped)?;
            tasks.end_turn(0, turn)
        })
        .unwrap();
    assert_eq!(snapshot(&path)["schema"], 2);
    let mut store = reopen(&path);
    store
        .update(|tasks| {
            assert_eq!(tasks.get(0).unwrap().delivery_failures()[0].count, 1);
            let batch = tasks.claim_results(0, 2)?.unwrap();
            let third = batch.receipt;
            assert_ne!(third.key(), second.key());
            assert_eq!(batch.results[0].child, id);
            let next = tasks.begin_turn(0)?;
            tasks.wait_for_read(0, next, third)?;
            assert!(
                tasks
                    .confirm_read(0, turn, third, Consumption::Read)
                    .is_err()
            );
            assert!(
                tasks
                    .confirm_read(0, next, second, Consumption::Read)
                    .is_err()
            );
            tasks.confirm_read(0, next, third, Consumption::Read)?;
            tasks.end_turn(0, next)
        })
        .unwrap();
    assert_eq!(snapshot(&path)["schema"], 1);
    assert_eq!(reopen(&path).tasks().get(0).unwrap().pending_results(), 0);
}

#[test]
fn a_stopped_parent_never_republishes_a_pending_notification() {
    let (_home, path, mut store) = setup();
    let (turn, receipt, _) = offer(&mut store);
    store
        .update(|tasks| {
            let other = child(tasks);
            let foreign = tasks.begin_turn(other)?;
            assert!(tasks.wait_for_read(0, foreign, receipt).is_err());
            tasks.wait_for_read(0, turn, receipt)?;
            assert!(
                tasks
                    .confirm_read(other, foreign, receipt, Consumption::Read)
                    .is_err()
            );
            tasks.stop(0)?;
            tasks.finish(other)?;
            Ok(())
        })
        .unwrap();
    let mut restored = reopen(&path);
    assert!(restored.tasks().unread_results().next().is_none());
    restored
        .update(|tasks| {
            assert!(
                tasks
                    .confirm_read(0, turn, receipt, Consumption::Dropped)
                    .is_err()
            );
            tasks.finish(0)?;
            Ok(())
        })
        .unwrap();
    assert!(reopen(&path).tasks().get(0).is_none());
}

#[test]
fn reject_inconsistent_unread_snapshots_before_authorization() {
    let (_home, path, mut store) = setup();
    let (turn, receipt, _) = offer(&mut store);
    store
        .update(|tasks| tasks.wait_for_read(0, turn, receipt))
        .unwrap();
    let saved = snapshot(&path);
    for (key, value) in [
        ("/schema", json!(2)),
        ("/live/0/1/turn", Value::Null),
        ("/live/0/1/turn/waiting", json!(true)),
        ("/live/0/1/inbox/state/unread/attempt", json!(receipt.key())),
        ("/live/0/1/inbox/state/unread/receipt", json!(turn.key())),
        ("/live/0/1/inbox/state/unread/count", json!(0)),
        ("/live/0/1/inbox/state/unread/count", json!(2)),
    ] {
        let mut corrupt = saved.clone();
        *corrupt.pointer_mut(key).unwrap() = value;
        fs::write(&path, serde_json::to_vec(&corrupt).unwrap()).unwrap();
        assert!(
            TaskStore::open(path.clone(), "one", |_, _| panic!(
                "unexpected authorization"
            ))
            .is_err()
        );
    }
}
