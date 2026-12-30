//! Parent wake-up delivery, scoped to one in-memory tree.
#![cfg(feature = "relay")]

use canonic_agent_kit::dispatch::{Acknowledgement, Binding, Receipt, Tasks};
use std::collections::BTreeSet;

fn binding(agent: &str) -> Binding {
    Binding {
        agent: agent.into(),
        account: "acme".into(),
        workspace: "project".into(),
        environment: "local".into(),
    }
}

fn tree() -> Tasks {
    Tasks::new(binding("parent"), BTreeSet::new())
}

fn child(tasks: &mut Tasks, parent: u64) -> u64 {
    tasks
        .delegate(parent, binding("reviewer"), BTreeSet::new())
        .expect("delegate to an active parent")
}

fn claim(tasks: &mut Tasks, parent: u64, now: u64) -> Receipt {
    tasks
        .claim_results(parent, now)
        .expect("live parent")
        .expect("pending result")
        .receipt
}

#[test]
fn time_never_acknowledges_a_parent_that_cannot_receive_the_result() {
    let mut tasks = tree();
    let worker = child(&mut tasks, 0);
    assert_eq!(
        tasks.finish_with_result(worker, "reviewed".into()).unwrap(),
        0
    );
    assert!(tasks.finish(0).is_err());
    let first = claim(&mut tasks, 0, 0);
    tasks
        .acknowledge(0, first, Acknowledgement::RetryAt(5))
        .unwrap();
    assert!(tasks.claim_results(0, 4).unwrap().is_none());
    let second = claim(&mut tasks, 0, 5);
    tasks
        .acknowledge(0, second, Acknowledgement::RetryAt(35))
        .unwrap();
    assert!(tasks.claim_results(0, 34).unwrap().is_none());
    let held = claim(&mut tasks, 0, 35);
    tasks
        .acknowledge(0, held, Acknowledgement::Blocked)
        .unwrap();
    assert!(tasks.claim_results(0, u64::MAX).unwrap().is_none());
    assert!(tasks.parent_ready(0, second).is_err());
    assert!(
        tasks
            .acknowledge(0, held, Acknowledgement::Accepted)
            .is_err()
    );
    assert_eq!(tasks.get(0).unwrap().pending_results(), 1);

    // A fresh probe can report readiness even if the host missed the transition.
    tasks.parent_ready(0, held).unwrap();
    assert!(tasks.parent_ready(0, held).is_err());
    let batch = tasks.claim_results(0, 36).unwrap().unwrap();
    assert_eq!(batch.results.len(), 1);
    assert_eq!(batch.results[0].child, worker);
    assert_eq!(batch.results[0].text, "reviewed");
    let accepted = batch.receipt;
    tasks
        .acknowledge(0, accepted, Acknowledgement::Accepted)
        .unwrap();
    assert!(
        tasks
            .acknowledge(0, accepted, Acknowledgement::Accepted)
            .is_err()
    );
    assert!(tasks.claim_results(0, 37).unwrap().is_none());
    assert_eq!(tasks.finish(0).unwrap(), None);
}

#[test]
fn a_sibling_arriving_before_or_after_refusal_releases_the_batch_once() {
    for early in [true, false] {
        let mut tasks = tree();
        let a = child(&mut tasks, 0);
        let b = child(&mut tasks, 0);
        tasks.finish_with_result(a, "first".into()).unwrap();
        let rejected = claim(&mut tasks, 0, 1);
        if early {
            tasks.finish_with_result(b, "second".into()).unwrap();
        }
        tasks
            .acknowledge(0, rejected, Acknowledgement::Blocked)
            .unwrap();
        if !early {
            assert!(tasks.claim_results(0, 2).unwrap().is_none());
            tasks.finish_with_result(b, "second".into()).unwrap();
        }
        let batch = tasks.claim_results(0, 3).unwrap().unwrap();
        assert_eq!(
            batch.results.iter().map(|v| v.child).collect::<Vec<_>>(),
            [a, b]
        );
        let delivered = batch.receipt;
        tasks
            .acknowledge(0, delivered, Acknowledgement::Accepted)
            .unwrap();
        assert_eq!(tasks.get(0).unwrap().pending_results(), 0);
    }
}

#[test]
fn ambiguous_delivery_and_cross_parent_receipts_never_release_other_results() {
    let mut tasks = tree();
    let parent = child(&mut tasks, 0);
    let one = child(&mut tasks, parent);
    let two = child(&mut tasks, parent);
    let another = child(&mut tasks, 0);
    tasks.finish_with_result(one, "one".into()).unwrap();
    let unresolved = claim(&mut tasks, parent, 1);
    tasks.finish_with_result(two, "two".into()).unwrap();
    tasks.finish_with_result(another, "other".into()).unwrap();
    let other = claim(&mut tasks, 0, 2);
    assert!(tasks.claim_results(parent, u64::MAX).is_err());
    assert!(
        tasks
            .acknowledge(0, unresolved, Acknowledgement::Accepted)
            .is_err()
    );
    assert!(
        tasks
            .acknowledge(parent, other, Acknowledgement::Accepted)
            .is_err()
    );
    tasks
        .acknowledge(parent, unresolved, Acknowledgement::Accepted)
        .unwrap();
    let remaining = tasks.claim_results(parent, 3).unwrap().unwrap();
    assert_eq!(remaining.results.len(), 1);
    assert_eq!(remaining.results[0].child, two);
    let stale = remaining.receipt;
    assert_eq!(tasks.stop(parent).unwrap(), [parent]);
    assert!(
        tasks
            .acknowledge(parent, stale, Acknowledgement::Accepted)
            .is_err()
    );
    assert!(tasks.claim_results(parent, 4).is_err());
    assert_eq!(tasks.finish(parent).unwrap(), Some(0));
    tasks
        .acknowledge(0, other, Acknowledgement::Accepted)
        .unwrap();
    assert_eq!(tasks.finish(0).unwrap(), None);
}

#[test]
fn exceeded_inbox_capacity_keeps_the_worker_attached_until_it_can_report() {
    let mut tasks = tree();
    let one = child(&mut tasks, 0);
    let two = child(&mut tasks, 0);
    tasks
        .finish_with_result(one, "a".repeat(256 * 1024))
        .unwrap();
    assert!(tasks.finish_with_result(two, "b".into()).is_err());
    assert!(tasks.get(0).unwrap().children().contains(&two));
    let prior = claim(&mut tasks, 0, 0);
    tasks
        .acknowledge(0, prior, Acknowledgement::Accepted)
        .unwrap();
    tasks.finish_with_result(two, "b".into()).unwrap();
    assert_eq!(
        tasks.claim_results(0, 0).unwrap().unwrap().results[0].text,
        "b"
    );
}
