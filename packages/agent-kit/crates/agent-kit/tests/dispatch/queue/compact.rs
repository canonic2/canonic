use super::{Conversation, Schedule, claim, holds, idle, json, setup};
use canonic_agent_kit::{
    codex::accounts::Compacted,
    dispatch::{
        archive::{Group, Request},
        queue::compact::{Outcome, Policy, Retry, Trigger, Usage},
    },
};

fn conversation() -> Conversation {
    setup().0
}

fn restart(queue: &Schedule, thread: &Conversation) -> Schedule {
    let bytes = serde_json::to_vec(&queue.snapshot()).expect("save queue");
    assert!(!String::from_utf8_lossy(&bytes).contains("native"));
    let state = serde_json::from_slice(&bytes).expect("read queue");
    Schedule::recover(state, thread).expect("matching queue and journal")
}

#[test]
fn two_restarts_restore_the_reason_and_only_release_owned_drafts_in_order() {
    for trigger in [Trigger::Manual, Trigger::OnReturn, Trigger::BeforeExpiry] {
        let mut thread = conversation();
        let mut queue = Schedule::default();
        let held = queue.enqueue(10).unwrap();
        queue.pause();
        let waiting = queue.enqueue(10).unwrap();
        let first = queue.request_compaction(&thread, trigger).unwrap();
        let second = queue.submit(10).unwrap();
        let mut previous = first.id();
        for _ in 0..2 {
            (thread, _) = Conversation::recover(thread.snapshot()).unwrap();
            queue = restart(&queue, &thread);
            let saved = queue.compaction().unwrap();
            assert_eq!(saved.id(), previous);
            assert_eq!(saved.trigger(), trigger);
            let current = queue
                .retry_compaction(&thread, previous, Retry::Authorized)
                .unwrap()
                .unwrap();
            assert!(current.id() > previous);
            assert_eq!(current.original(), first.id());
            assert!(
                queue
                    .settle_compaction(&thread, previous, Outcome::Compacted)
                    .is_err()
            );
            idle(&mut queue, &mut thread);
            previous = current.id();
        }
        let last = queue.enqueue(20).unwrap();
        queue.move_before(last, Some(second)).unwrap();
        queue
            .settle_compaction(&thread, previous, Outcome::Compacted)
            .unwrap();
        assert!(queue.compaction().is_none());
        assert!(
            queue
                .settle_compaction(&thread, previous, Outcome::Compacted)
                .is_err()
        );
        queue = restart(&queue, &thread);
        assert_eq!(
            holds(&queue),
            [
                (held, true),
                (waiting, false),
                (last, false),
                (second, false)
            ]
        );
        for id in [waiting, last, second] {
            let turn = claim(&mut queue, &mut thread);
            assert_eq!(turn.draft.text, id.to_string());
            thread.finish(turn.id, None, None).unwrap();
        }
        idle(&mut queue, &mut thread);
        queue.resume().unwrap();
        assert_eq!(claim(&mut queue, &mut thread).draft.text, held.to_string());
    }
}

#[test]
fn failure_stop_and_a_completed_turn_without_a_marker_do_not_release_drafts() {
    let missing = Compacted {
        thread: "one".into(),
        turn: "turn".into(),
        status: "completed".into(),
        saw_compaction: false,
    };
    assert_eq!(Outcome::codex(&missing), Outcome::Failed);
    for outcome in [Outcome::Failed, Outcome::Cancelled, Outcome::Compacted] {
        let mut thread = conversation();
        let mut queue = Schedule::default();
        let first = queue.request_compaction(&thread, Trigger::Manual).unwrap();
        let draft = queue.enqueue(10).unwrap();
        let retry = queue
            .retry_compaction(&thread, first.id(), Retry::Authorized)
            .unwrap()
            .unwrap();
        if outcome == Outcome::Compacted {
            queue.pause();
            queue = restart(&queue, &thread);
            assert!(queue.compaction().unwrap().stopped());
            assert!(
                queue
                    .retry_compaction(&thread, retry.id(), Retry::Authorized)
                    .is_err()
            );
        }
        let later = queue.enqueue(20).unwrap();
        queue
            .settle_compaction(&thread, retry.id(), outcome)
            .unwrap();
        assert_eq!(holds(&queue), [(draft, true), (later, true)]);
        idle(&mut queue, &mut thread);
    }
}

#[test]
fn expired_automatic_retry_depends_on_liveness_and_waiting_input() {
    for (trigger, expires, waiting, expected) in [
        (Trigger::BeforeExpiry, None, false, false),
        (Trigger::BeforeExpiry, Some(100), false, false),
        (Trigger::BeforeExpiry, Some(101), false, true),
        (Trigger::BeforeExpiry, Some(99), true, true),
        (Trigger::OnReturn, None, false, true),
        (Trigger::Manual, None, false, true),
    ] {
        let thread = conversation();
        let mut queue = Schedule::default();
        let previous = queue.enqueue(10).unwrap();
        queue.pause();
        let first = queue.request_compaction(&thread, trigger).unwrap();
        if waiting {
            queue.enqueue(10).unwrap();
        }
        let retry = Retry::SkipColdTimer {
            now_ms: 100,
            expires_at_ms: expires,
        };
        let next = queue.retry_compaction(&thread, first.id(), retry).unwrap();
        assert_eq!(next.is_some(), expected);
        assert_eq!(queue.compaction().is_some(), expected);
        assert_eq!(holds(&queue)[0], (previous, true));
    }
}

#[test]
fn recheck_live_queue_and_last_usage_before_compacting_on_return() {
    let policy = Policy::t3();
    let usage = |tokens, warm_until_ms| Usage {
        tokens,
        warm_until_ms,
    };
    for (last, expected) in [
        (Some(usage(200_000, Some(101))), false),
        (Some(usage(199_999, None)), false),
        (Some(usage(200_000, Some(100))), true),
        (Some(usage(200_000, None)), true),
        (None, true),
    ] {
        let thread = conversation();
        let mut queue = Schedule::default();
        let request = queue.compact_on_return(&thread, policy, last, 100).unwrap();
        assert_eq!(request.is_some(), expected);
        if let Some(request) = request {
            assert_eq!(request.trigger(), Trigger::OnReturn);
            assert!(
                queue
                    .compact_on_return(&thread, policy, None, 100)
                    .unwrap()
                    .is_none()
            );
        }
    }
    let mut thread = conversation();
    let mut queue = Schedule::default();
    let original = queue.request_compaction(&thread, Trigger::Manual).unwrap();
    queue
        .settle_compaction(&thread, original.id(), Outcome::Failed)
        .unwrap();
    let retry = queue
        .compact_on_return(&thread, policy, None, 100)
        .unwrap()
        .unwrap();
    queue
        .settle_compaction(&thread, retry.id(), Outcome::Compacted)
        .unwrap();
    let id = queue.enqueue(10).unwrap();
    assert!(
        queue
            .compact_on_return(&thread, policy, None, 100)
            .unwrap()
            .is_none()
    );
    assert_eq!(claim(&mut queue, &mut thread).draft.text, id.to_string());
    assert!(
        queue
            .compact_on_return(&thread, policy, None, 100)
            .unwrap()
            .is_none()
    );
    let warm = usage(200_000, Some(150_000));
    assert_eq!(policy.window(warm, 0), Some(30_000..150_000));
    assert_eq!(policy.window(warm, 150_000), None);
    assert_eq!(policy.window(usage(199_999, Some(150_000)), 0), None);
    assert_eq!(policy.window(usage(500_000, None), 0), None);
}

#[test]
fn reservations_are_exclusive_and_bound_to_the_idle_journal() {
    let (mut thread, mut queue, first, _) = setup();
    assert!(queue.request_compaction(&thread, Trigger::Manual).is_err());
    queue.reset_limit(2, 10).unwrap();
    let request = queue.request_compaction(&thread, Trigger::Manual).unwrap();
    assert!(queue.request_compaction(&thread, Trigger::Manual).is_err());
    assert!(queue.request_rewind(&thread, 1).is_err());
    assert!(queue.limited(&thread, 2, 10).is_err());
    assert!(queue.send_now(first).is_err());
    assert!(queue.resume().is_err());
    assert!(
        thread
            .begin_archive(Group::new().unwrap(), Request::Idle, Some(&mut queue))
            .is_err()
    );
    let saved = serde_json::to_value(queue.snapshot()).unwrap();
    for (path, value) in [
        ("/version", json!(1)),
        ("/compact", json!(null)),
        ("/items/0/hold", json!("ready")),
        ("/compact/stopped", json!(true)),
        ("/compact/original", json!(first)),
        ("/compact/id", json!(first)),
        ("/compact/through", json!(1)),
        ("/compact/high_water", json!(9)),
    ] {
        let mut changed = saved.clone();
        *changed.pointer_mut(path).unwrap() = value;
        assert!(
            Schedule::recover(serde_json::from_value(changed).unwrap(), &thread).is_err(),
            "{path}"
        );
    }
    let mut changed = saved;
    changed["compact"]["trigger"] = json!("logout");
    assert!(
        serde_json::from_value::<canonic_agent_kit::dispatch::queue::Snapshot>(changed).is_err()
    );
    thread.rewind(1).unwrap();
    assert!(
        queue
            .settle_compaction(&thread, request.id(), Outcome::Compacted)
            .is_err()
    );
    assert!(Schedule::recover(queue.snapshot(), &thread).is_err());
}
