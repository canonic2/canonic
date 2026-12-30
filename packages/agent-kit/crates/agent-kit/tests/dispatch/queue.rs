//! Temporary rewind holds are distinct from explicit pauses and usage gates.
use super::{Thread, draft, target};
use canonic_agent_kit::dispatch::{Delivery, queue::Schedule};
use serde_json::{Value, json};

#[path = "queue/compact.rs"]
mod compact;
#[path = "queue/wake.rs"]
mod wake;

type Conversation = Thread<&'static str>;

fn setup() -> (Conversation, Schedule, u64, u64) {
    let mut thread = Thread::default();
    let mut queue = Schedule::default();
    for text in ["keep", "limited"] {
        thread.queue().push_back(draft(text));
        let turn = thread.begin(target("first"), false).expect("queued input");
        thread
            .finish(turn.id, Some("native"), None)
            .expect("active turn");
    }
    let first = queue.enqueue(10).expect("first draft");
    let second = queue.enqueue(20).expect("second draft");
    queue.limited(&thread, 2, 10).expect("second turn");
    (thread, queue, first, second)
}

fn idle(queue: &mut Schedule, thread: &mut Conversation) {
    assert!(
        queue
            .begin(thread, false, |_| panic!("resolved a blocked draft"))
            .expect("valid schedule")
            .is_none()
    );
}

fn claim(queue: &mut Schedule, thread: &mut Conversation) -> Delivery<&'static str> {
    queue
        .begin(thread, false, |item| {
            Ok((
                target(if item.route() == 10 {
                    "first"
                } else {
                    "second"
                }),
                draft(&item.id().to_string()),
            ))
        })
        .expect("valid claim")
        .expect("eligible draft")
}

fn holds(queue: &Schedule) -> Vec<(u64, bool)> {
    queue.items().map(|item| (item.id(), item.held())).collect()
}

#[test]
fn restart_during_and_after_rewind_preserves_explicit_resume() {
    let (mut thread, mut queue, first, second) = setup();
    idle(&mut queue, &mut thread);
    let request = queue.request_rewind(&thread, 1).unwrap();
    assert_eq!(holds(&queue), [(first, true), (second, true)]);
    assert!(queue.resume().is_err());
    assert!(queue.send_now(first).is_err());
    let saved = serde_json::to_string(&queue.snapshot()).unwrap();
    assert!(!saved.contains("native") && !saved.contains("limited"));
    let (mut thread, interrupted) = Conversation::recover(thread.snapshot()).unwrap();
    assert!(interrupted.is_none());
    let mut queue = Schedule::recover(serde_json::from_str(&saved).unwrap(), &thread).unwrap();
    let pending = queue.pending().unwrap();
    assert_eq!(queue.limit(), Some((2, 10)));
    assert_eq!((pending.through(), pending.id()), (1, request.id()));
    idle(&mut queue, &mut thread);
    let removed = queue.complete_rewind(&mut thread, pending.id()).unwrap();
    assert_eq!(removed[0].messages[0].text, "limited");
    assert_eq!(thread.history().len(), 1);
    let mut queue = Schedule::recover(queue.snapshot(), &thread).unwrap();
    idle(&mut queue, &mut thread);
    assert!(queue.fail_rewind(request.id()).is_err());
    queue.resume().unwrap();
    let next = claim(&mut queue, &mut thread);
    assert_eq!(next.draft.text, first.to_string());
    assert_eq!(next.id, 3);
    assert!(next.resume.is_none());
}

#[test]
fn new_input_before_or_after_success_precedes_the_released_follow_up() {
    for during in [true, false] {
        let (mut thread, mut queue, first, second) = setup();
        let request = queue.request_rewind(&thread, 0).unwrap();
        let edited = if during {
            let id = queue.submit(10).unwrap();
            idle(&mut queue, &mut thread);
            queue.complete_rewind(&mut thread, request.id()).unwrap();
            id
        } else {
            queue.complete_rewind(&mut thread, request.id()).unwrap();
            idle(&mut queue, &mut thread);
            queue.submit(10).unwrap()
        };
        let delivery = claim(&mut queue, &mut thread);
        assert_eq!(delivery.draft.text, edited.to_string());
        assert!(delivery.resume.is_none());
        assert_eq!(holds(&queue), [(first, false), (second, false)]);
    }
}

#[test]
fn switching_routes_releases_drafts_without_claiming_against_old_history() {
    let (mut thread, mut queue, first, second) = setup();
    let rewind = queue.request_rewind(&thread, 0).unwrap();
    queue.send_now(second).unwrap();
    assert_eq!(holds(&queue), [(second, false), (first, false)]);
    assert!(queue.send_now(first).is_err());
    idle(&mut queue, &mut thread);
    let mut queue = Schedule::recover(queue.snapshot(), &thread).unwrap();
    queue.complete_rewind(&mut thread, rewind.id()).unwrap();
    let delivery = claim(&mut queue, &mut thread);
    assert_eq!(delivery.draft.text, second.to_string());
    assert_eq!(holds(&queue), [(first, false)]);
}

#[test]
fn only_the_last_failure_releases_its_holds_and_stop_still_wins() {
    for stop in [false, true] {
        let (mut thread, mut queue, first, second) = setup();
        queue.pause();
        let third = queue.enqueue(10).unwrap();
        let prior = queue.request_rewind(&thread, 1).unwrap();
        let current = queue.request_rewind(&thread, 0).unwrap();
        assert!(queue.fail_rewind(prior.id()).is_err());
        assert!(queue.complete_rewind(&mut thread, prior.id()).is_err());
        assert_eq!(thread.history().len(), 2);
        if stop {
            queue.pause();
        }
        queue.fail_rewind(current.id()).unwrap();
        assert_eq!(
            holds(&queue),
            [(first, true), (second, true), (third, stop)]
        );
        idle(&mut queue, &mut thread);
        assert!(queue.reset_limit(1, 10).is_err());
        assert!(queue.reset_limit(2, 20).is_err());
        queue.reset_limit(2, 10).unwrap();
        if stop {
            idle(&mut queue, &mut thread);
        } else {
            let next = claim(&mut queue, &mut thread);
            assert_eq!(next.draft.text, third.to_string());
            assert_eq!(next.resume, Some("native"));
        }
    }
}

#[test]
fn ordinary_rewind_and_failed_authorization_preserve_queue_order() {
    let (mut thread, mut queue, first, second) = setup();
    queue.reset_limit(2, 10).unwrap();
    assert!(queue.limited(&thread, 1, 10).is_err());
    assert!(queue.request_rewind(&thread, 2).is_err());
    let request = queue.request_rewind(&thread, 1).unwrap();
    assert_eq!(holds(&queue), [(first, false), (second, false)]);
    queue.complete_rewind(&mut thread, request.id()).unwrap();
    assert!(
        queue
            .begin(&mut thread, false, |_| Ok((target(""), draft("invalid"))))
            .is_err()
    );
    assert_eq!(holds(&queue), [(first, false), (second, false)]);
    thread.queue().push_back(draft("raw"));
    assert!(
        queue
            .begin(&mut thread, false, |_| panic!("mixed raw queue"))
            .is_err()
    );
    thread.queue().clear();
    assert_eq!(queue.remove(second).unwrap().route(), 20);
    assert!(queue.send_now(second).is_err());
    assert_eq!(claim(&mut queue, &mut thread).draft.text, first.to_string());
    assert!(queue.request_rewind(&thread, 0).is_err());
}

#[test]
fn refuse_unowned_holds_reused_ids_and_stale_checkpoints() {
    let (mut thread, mut queue, first, _) = setup();
    let pending = queue.request_rewind(&thread, 0).unwrap();
    let saved = serde_json::to_value(queue.snapshot()).unwrap();
    let mut missing = saved.clone();
    missing.as_object_mut().unwrap().remove("limit");
    assert!(
        serde_json::from_value::<canonic_agent_kit::dispatch::queue::Snapshot>(missing).is_err()
    );
    for (path, invalid) in [
        ("/version", json!(2)),
        ("/pending", Value::Null),
        ("/pending/through", json!(9)),
        ("/pending/route", json!(20)),
        ("/pending/id", json!(first)),
        ("/items/1/id", json!(first)),
        ("/sequence", json!(1)),
        ("/limit/turn", json!(1)),
    ] {
        let mut changed = saved.clone();
        *changed.pointer_mut(path).unwrap() = invalid;
        assert!(Schedule::recover(serde_json::from_value(changed).unwrap(), &thread).is_err());
    }
    thread.rewind(1).unwrap();
    assert!(Schedule::recover(queue.snapshot(), &thread).is_err());
    assert!(queue.complete_rewind(&mut thread, pending.id()).is_err());
    assert_eq!(thread.history().len(), 1);
}
