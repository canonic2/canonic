use super::{Acknowledgement, Path, TaskStore, Tasks, Value, child, fs, json, reopen, setup, tree};
use canonic_agent_kit::dispatch::{DeliveryFailures, PromptStart, Receipt, StartFailure};

const FAILED: PromptStart = PromptStart::FailedBeforeDelivery(StartFailure::Transient);

fn finish(tasks: &mut Tasks) -> u64 {
    let id = child(tasks);
    tasks
        .finish_with_result(id, format!("review {id}"))
        .expect("queue child result");
    id
}

fn offer(tasks: &mut Tasks, now: u64, ids: &[u64]) -> Receipt {
    let batch = tasks.claim_results(0, now).expect("live").expect("ready");
    assert_eq!(
        batch.results.iter().map(|r| r.child).collect::<Vec<_>>(),
        ids
    );
    batch.receipt
}

fn read(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).expect("read snapshot")).expect("snapshot JSON")
}

#[test]
fn reading_a_failed_steer_preserves_a_sibling_in_either_arrival_order() {
    for sibling_first in [true, false] {
        let (_root, path, mut store) = setup();
        let (turn, first, second, running) = store
            .update(|tasks| {
                let turn = tasks.begin_turn(0)?;
                let first = child(tasks);
                let second = child(tasks);
                let worker = tasks.begin_turn(first)?;
                let running = tasks.begin_turn(second)?;
                tasks.end_turn(first, worker)?;
                tasks.finish_with_result(first, "one".into())?;
                Ok((turn, first, second, running))
            })
            .expect("running parent and sibling");
        for attempt in 0..5 {
            let now = attempt * 60;
            let receipt = reopen(&path)
                .update(|tasks| Ok(offer(tasks, now, &[first])))
                .expect("persist offer");
            reopen(&path)
                .update(|tasks| tasks.failed_delivery(0, receipt, FAILED, now, &[60; 4]))
                .expect("reject steer");
        }
        let held = reopen(&path);
        let parent = held.tasks().get(0).expect("parent");
        assert!(parent.delivery_failures()[0].suspended);
        let stale = parent.held().expect("held after final failure").0;
        let complete = || {
            reopen(&path)
                .update(|tasks| {
                    tasks.end_turn(second, running)?;
                    tasks.finish_with_result(second, "two".into())
                })
                .expect("sibling completes");
        };
        if sibling_first {
            complete();
        }
        reopen(&path)
            .update(|tasks| {
                assert!(tasks.acknowledge_queued(0, first)?);
                assert!(!tasks.acknowledge_queued(0, first)?);
                Ok(())
            })
            .expect("parent reads the first result directly");
        if !sibling_first {
            complete();
        }
        let receipt = reopen(&path)
            .update(|tasks| {
                assert!(tasks.parent_ready(0, stale).is_err());
                Ok(offer(tasks, 300, &[second]))
            })
            .expect("only the sibling can wake the parent");
        reopen(&path)
            .update(|tasks| {
                let parent = tasks.get(0).expect("parent");
                assert_eq!(parent.turn().expect("active turn").key(), turn.key());
                assert_eq!(parent.delivery_failures(), []);
                assert_eq!(parent.offered().expect("in flight").results[0].text, "two");
                assert!(
                    tasks
                        .acknowledge(0, stale, Acknowledgement::Accepted)
                        .is_err()
                );
                tasks.acknowledge(0, receipt, Acknowledgement::Accepted)?;
                tasks.end_turn(0, turn)
            })
            .expect("complete original turn");
        reopen(&path)
            .update(|tasks| {
                assert!(tasks.claim_results(0, u64::MAX)?.is_none());
                tasks.finish(0)
            })
            .expect("no further wake");
    }
}

#[test]
fn a_late_sibling_has_its_own_budget_and_suspended_results_remain_reviewable() {
    let (_root, path, mut store) = setup();
    let (a, b) = store
        .update(|t| {
            let a = finish(t);
            let first = offer(t, 0, &[a]);
            t.failed_delivery(0, first, FAILED, 1, &[5, 30])?;
            assert!(t.claim_results(0, 5)?.is_none());
            let b = finish(t);
            let second = offer(t, 5, &[a, b]);
            t.failed_delivery(0, second, FAILED, 5, &[5, 30])?;
            assert!(t.claim_results(0, 34)?.is_none());
            let third = offer(t, 35, &[a, b]);
            t.failed_delivery(0, third, FAILED, 35, &[5, 30])?;
            Ok((a, b))
        })
        .unwrap();
    let mut store = reopen(&path);
    let parent = store.tasks().get(0).unwrap();
    assert_eq!(parent.held().unwrap().1, Some(65));
    assert_eq!(
        parent.delivery_failures(),
        &[
            DeliveryFailures {
                child: a,
                count: 3,
                suspended: true
            },
            DeliveryFailures {
                child: b,
                count: 2,
                suspended: false
            },
        ]
    );
    let last = store
        .update(|t| {
            assert!(t.claim_results(0, 64)?.is_none());
            Ok(offer(t, 65, &[b]))
        })
        .unwrap();
    let mut store = reopen(&path);
    let parent = store.tasks().get(0).unwrap();
    assert_eq!(parent.offered().unwrap().results[0].child, b);
    assert_eq!(parent.queued_results()[0].child, a);
    store
        .update(|t| {
            assert!(t.resume_delivery(0, a).is_err());
            t.acknowledge(0, last, Acknowledgement::Accepted)?;
            assert!(t.claim_results(0, u64::MAX)?.is_none());
            assert!(t.finish(0).is_err());
            t.resume_delivery(0, a)?;
            assert!(t.resume_delivery(0, a).is_err());
            let receipt = offer(t, 66, &[a]);
            t.acknowledge(0, receipt, Acknowledgement::Accepted)
        })
        .unwrap();
    assert_eq!(reopen(&path).tasks().get(0).unwrap().pending_results(), 0);
}

#[test]
fn contention_waits_for_readiness_and_uncertain_sends_never_release_a_batch() {
    let mut t = tree();
    let a = finish(&mut t);
    let first = offer(&mut t, 0, &[a]);
    for state in [PromptStart::Delivered, PromptStart::Unknown] {
        assert!(t.failed_delivery(0, first, state, 1, &[5]).is_err());
    }
    assert!(t.failed_delivery(0, first, FAILED, u64::MAX, &[5]).is_err());
    let parent = t.get(0).unwrap();
    assert_eq!(parent.delivery_failures(), []);
    assert_eq!(parent.offered().unwrap().receipt.key(), first.key());
    t.failed_delivery(
        0,
        first,
        PromptStart::DroppedOnInterrupt(StartFailure::BackgroundBusy),
        2,
        &[],
    )
    .unwrap();
    assert!(t.claim_results(0, u64::MAX).unwrap().is_none());
    assert!(!t.get(0).unwrap().delivery_failures()[0].suspended);
    t.parent_ready(0, first).unwrap();
    let next = offer(&mut t, 3, &[a]);
    assert!(t.failed_delivery(0, first, FAILED, 3, &[5]).is_err());
    t.acknowledge(0, next, Acknowledgement::Accepted).unwrap();
    assert_eq!(t.get(0).unwrap().delivery_failures(), []);
}

#[test]
fn non_retryable_starts_never_block_an_unrelated_result() {
    for cause in [
        StartFailure::UsageLimit,
        StartFailure::Permission,
        StartFailure::Validation,
    ] {
        let mut t = tree();
        let a = finish(&mut t);
        let first = offer(&mut t, 0, &[a]);
        let b = finish(&mut t);
        let failure = PromptStart::FailedBeforeDelivery(cause);
        assert_eq!(failure.continuation_delay(0, &[60, 180]), None);
        t.failed_delivery(0, first, failure, 0, &[5]).unwrap();
        let other = offer(&mut t, 0, &[b]);
        t.failed_delivery(0, other, FAILED, 0, &[5]).unwrap();
        assert!(t.claim_results(0, 4).unwrap().is_none());
        assert!(t.acknowledge_queued(0, a).unwrap());
        let receipt = offer(&mut t, 5, &[b]);
        t.acknowledge(0, receipt, Acknowledgement::Accepted)
            .unwrap();
        assert_eq!(t.get(0).unwrap().delivery_failures(), []);
    }
    assert_eq!(FAILED.continuation_delay(0, &[60, 180]), Some(60));
    assert_eq!(FAILED.continuation_delay(1, &[60, 180]), Some(180));
    assert_eq!(FAILED.continuation_delay(2, &[60, 180]), None);
    let dropped = PromptStart::DroppedOnInterrupt(StartFailure::Transient);
    assert_eq!(dropped.continuation_delay(0, &[60]), None);
}

#[test]
fn old_snapshots_upgrade_only_for_tracked_failures_and_stale_writers_cannot_replace_them() {
    let (_root, path, store) = setup();
    drop(store);
    // The scope is bound to the temporary path. Use the original v1 payload
    // for the rest of the document, with one queued child.
    let prior = json!({"schema":1,"scope":read(&path)["scope"],"revision":4,"next":1,
        "live":[[0,{"binding":{"agent":"parent","account":"acme","workspace":"project","environment":"local"},
            "grants":["read"],"parent":null,"stopping":false,"turn":null,
            "inbox":{"results":[{"child":1,"text":"result"}],"state":"idle"}}]]});
    fs::write(&path, serde_json::to_vec(&prior).unwrap()).unwrap();
    let mut current = reopen(&path);
    let receipt = current.update(|t| Ok(offer(t, 0, &[1]))).unwrap();
    let mut stale = reopen(&path);
    assert_eq!(read(&path)["schema"], 1);
    current
        .update(|t| t.failed_delivery(0, receipt, FAILED, 0, &[7]))
        .unwrap();
    let upgraded = read(&path);
    // v1 readers reject a non-v1 header before decoding the body.
    assert_eq!(upgraded["schema"], 2);
    assert!(
        stale
            .update(|t| t.acknowledge(0, receipt, Acknowledgement::Accepted))
            .is_err()
    );
    assert_eq!(read(&path), upgraded);
    let mut current = reopen(&path);
    current
        .update(|t| {
            let second = offer(t, 7, &[1]);
            t.acknowledge(0, second, Acknowledgement::Accepted)
        })
        .unwrap();
    let settled = read(&path);
    assert_eq!(settled["schema"], 1);
    assert!(settled["live"][0][1]["inbox"].get("failures").is_none());
}

#[test]
fn invalid_counters_and_suspended_offers_are_refused_before_authorization() {
    let (_root, path, mut store) = setup();
    store
        .update(|t| {
            let a = finish(t);
            let first = offer(t, 0, &[a]);
            t.failed_delivery(0, first, FAILED, 0, &[5])?;
            offer(t, 5, &[a]);
            Ok(())
        })
        .unwrap();
    let original = read(&path);
    let entry = &original["live"][0][1]["inbox"]["failures"][0];
    for (pointer, value) in [
        ("/schema", json!(1)),
        ("/live/0/1/inbox/failures/0/count", json!(0)),
        ("/live/0/1/inbox/failures/0/child", json!(9)),
        ("/live/0/1/inbox/failures/0/suspended", json!(true)),
        ("/live/0/1/inbox/failures", json!([entry, entry])),
    ] {
        let mut invalid = original.clone();
        *invalid.pointer_mut(pointer).unwrap() = value;
        fs::write(&path, serde_json::to_vec(&invalid).unwrap()).unwrap();
        assert!(TaskStore::open(path.clone(), "one", |_, _| panic!("invalid snapshot")).is_err());
    }
}
