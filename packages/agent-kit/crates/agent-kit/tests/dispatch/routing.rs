//! Scheduled work joins an active turn only under the host's current selection.
use super::{Thread, draft, target};
#[path = "routing/promotion.rs"]
mod promotion;
use canonic_agent_kit::dispatch::{
    Entry, Role,
    queue::{
        Item, Schedule,
        routing::{Context, Goal, Intent, Message, Outcome, Phase, Route, Steering},
    },
};

fn running() -> Context {
    Context {
        phase: Phase::Running,
        steering: Steering::Text,
        restart: true,
        prefer_queue: true,
        goal_active: false,
    }
}

#[test]
fn unattended_messages_never_restart_interrupt_or_override_a_pause() {
    let mut queue = Schedule::default();
    let route = |queue: &Schedule, state: Context, same, files| {
        queue.route(state, Intent::Unattended, Message::Prompt, same, files)
    };
    let mut context = running();
    assert_eq!(route(&queue, context, true, false), Route::Steer);
    assert_eq!(route(&queue, context, false, false), Route::Queue);
    assert_eq!(route(&queue, context, true, true), Route::Queue);
    for phase in [
        Phase::Starting,
        Phase::WaitingOnRequest,
        Phase::Maintenance,
        Phase::Finishing,
    ] {
        assert_eq!(
            route(&queue, Context { phase, ..context }, true, false),
            Route::Queue
        );
    }
    context.steering = Steering::InterruptsTools;
    assert_eq!(route(&queue, context, true, false), Route::Queue);
    context.steering = Steering::TextAndAttachments;
    assert_eq!(route(&queue, context, true, true), Route::Steer);
    queue.enqueue(1).unwrap();
    queue.pause();
    assert_eq!(route(&queue, context, true, false), Route::Queue);
}

#[test]
fn native_commands_wait_and_only_an_explicit_goal_change_can_interrupt() {
    let queue = Schedule::default();
    let context = running();
    let route = |ctx, intent, message| queue.route(ctx, intent, message, true, false);
    assert_eq!(
        route(context, Intent::Steer, Message::Command),
        Route::Queue
    );
    for goal in [Goal::Set, Goal::Resume] {
        let message = Message::Goal(goal);
        assert_eq!(route(context, Intent::Queue, message), Route::Queue);
        assert_eq!(route(context, Intent::Steer, message), Route::Restart);
        assert_eq!(route(context, Intent::Unattended, message), Route::Queue);
        assert_eq!(
            route(
                Context {
                    phase: Phase::Maintenance,
                    ..context
                },
                Intent::Steer,
                message
            ),
            Route::Queue
        );
    }
    for goal in [Goal::Pause, Goal::Clear] {
        let message = Message::Goal(goal);
        assert_eq!(route(context, Intent::Steer, message), Route::Queue);
        assert_eq!(
            route(
                Context {
                    goal_active: true,
                    ..context
                },
                Intent::Steer,
                message
            ),
            Route::Restart
        );
    }
    assert_eq!(
        route(context, Intent::Restart, Message::Goal(Goal::Show)),
        Route::Queue
    );
    let fallback = Context {
        steering: Steering::Disabled,
        ..context
    };
    assert_eq!(
        route(fallback, Intent::Automatic, Message::Prompt),
        Route::Queue
    );
    assert_eq!(
        route(
            Context {
                prefer_queue: false,
                ..fallback
            },
            Intent::Automatic,
            Message::Prompt
        ),
        Route::Restart
    );
    assert_eq!(
        route(
            Context {
                restart: false,
                ..fallback
            },
            Intent::Restart,
            Message::Prompt
        ),
        Route::Unsupported
    );
}

#[test]
fn a_scheduled_steer_claim_is_bound_to_the_active_attempt_and_never_replayed() {
    let mut thread = Thread::<()>::default();
    let mut queue = Schedule::default();
    let first = queue.submit(10).unwrap();
    let turn = queue
        .begin(&mut thread, false, |item| {
            assert_eq!(item.id(), first);
            Ok((target("agent"), draft("root")))
        })
        .unwrap()
        .unwrap();
    let next = queue.enqueue(10).unwrap();
    let resolve = |_| Ok((target("agent"), draft("follow")));
    assert!(
        queue
            .claim_steer(&thread, turn.id + 1, next, resolve)
            .is_err()
    );
    assert!(
        queue
            .claim_steer(&thread, turn.id, next, |_| Ok((
                target("other"),
                draft("wrong")
            )))
            .is_err()
    );
    queue.pause();
    assert!(queue.claim_steer(&thread, turn.id, next, resolve).is_err());
    queue.resume().unwrap();
    let claimed = queue.claim_steer(&thread, turn.id, next, resolve).unwrap();
    let recovered = Schedule::recover(queue.snapshot(), &thread).unwrap();
    assert_eq!(recovered.items().len(), 0);
    assert!(queue.claim_steer(&thread, turn.id, next, resolve).is_err());
    assert_eq!(claimed.attachments.len(), 1);
    thread
        .record(
            turn.id,
            Entry {
                role: Role::User,
                text: claimed.text,
            },
        )
        .unwrap();
    thread.finish(turn.id, None, None).unwrap();
    assert_eq!(thread.history()[0].messages[1].text, "follow");
}

fn active() -> (Thread<()>, Schedule, u64) {
    let mut thread = Thread::default();
    thread.queue().push_back(draft("root"));
    let turn = thread.begin(target("agent"), false).expect("active turn");
    (thread, Schedule::default(), turn.id)
}

#[test]
fn stop_blocks_an_answer_even_with_stale_running_state_and_preserves_earlier_receipts() {
    let (mut thread, mut queue, turn) = active();
    let reserved = queue.enqueue(1).unwrap();
    let (offer, _) = queue
        .offer_steer(&thread, turn, reserved, |_| {
            Ok((target("agent"), draft("already sent")))
        })
        .unwrap();
    let route = |q: &Schedule, t: &Thread<()>| {
        q.route_for(t, running(), Intent::Steer, Message::Prompt, true, false)
    };
    assert_eq!(route(&queue, &thread), Route::Steer);
    thread.begin_stop(turn).unwrap();
    thread.begin_stop(turn).unwrap();
    let answer = queue.enqueue(2).unwrap();
    assert_eq!(route(&queue, &thread), Route::Queue);
    assert!(thread.check_attempt(turn).is_err());
    assert!(
        queue
            .claim_steer(&thread, turn, answer, |_| panic!("no resolution"))
            .is_err()
    );
    assert!(
        queue
            .offer_steer(&thread, turn, answer, |_| panic!("no offer"))
            .is_err()
    );
    queue.settle_steer(offer, Outcome::Delivered).unwrap();
    thread
        .record(
            turn,
            Entry {
                role: Role::User,
                text: "already sent".into(),
            },
        )
        .unwrap();
    assert_eq!(queue.items().next().unwrap().id(), answer);
    assert_eq!(route(&queue, &thread), Route::Queue);
    thread.finish(turn, None, None).unwrap();
    assert_eq!(route(&queue, &thread), Route::Queue);
    let next = queue
        .begin(&mut thread, false, |item| {
            assert_eq!(item.id(), answer);
            Ok((target("agent"), draft("answer")))
        })
        .unwrap()
        .unwrap();
    assert_eq!(next.draft.text, "answer");
    assert!(thread.begin_stop(turn).is_err());
    assert!(thread.check_attempt(next.id).is_ok());
    assert_eq!(route(&queue, &thread), Route::Steer);
    assert_eq!(thread.history()[0].messages.len(), 2);
}

#[test]
fn raw_steering_waits_during_stop_and_archive_still_withdraws_the_answer() {
    use canonic_agent_kit::dispatch::archive::{Group, Request};
    let (mut thread, mut queue, turn) = active();
    thread.begin_stop(turn).unwrap();
    thread.queue().push_back(draft("answer"));
    assert!(thread.steer(turn, |_| panic!("no delivery")).is_err());
    assert_eq!(thread.queue().front().unwrap().text, "answer");
    let group = Group::new().unwrap();
    let withdrawn = thread
        .begin_archive(group, Request::Stop(turn), Some(&mut queue))
        .unwrap();
    assert_eq!(withdrawn.drafts.front().unwrap().text, "answer");
    assert_eq!(
        queue.route_for(
            &thread,
            running(),
            Intent::Automatic,
            Message::Prompt,
            true,
            false
        ),
        Route::Unsupported
    );
    assert!(thread.finish(turn, None, None).is_err());
}

#[test]
fn overlapping_declines_preserve_slots_across_priority_inserts_reorder_and_restart() {
    for reverse in [true, false] {
        let (thread, mut queue, turn) = active();
        let [first_id, second_id, third_id, fourth_id] = [0; 4].map(|_| queue.enqueue(1).unwrap());
        let resolve = |_| Ok((target("agent"), draft("private")));
        let (first, _) = queue.offer_steer(&thread, turn, first_id, resolve).unwrap();
        let (second, _) = queue.offer_steer(&thread, turn, third_id, resolve).unwrap();
        assert!(
            queue
                .claim_steer(&thread, turn, third_id, |_| panic!())
                .is_err()
        );
        assert!(queue.remove(third_id).is_none());
        assert!(queue.send_now(first_id).is_err());
        assert!(queue.move_before(second_id, Some(first_id)).is_err());
        queue.move_before(fourth_id, Some(second_id)).unwrap();
        let arrival = queue.enqueue(1).unwrap();
        let priority = queue.submit(1).unwrap();
        let state = serde_json::to_value(queue.snapshot()).unwrap();
        assert_eq!(state["version"], 3);
        assert!(!state.to_string().contains("private"));
        let (mut recovered, interrupted) = Thread::<()>::recover(thread.snapshot()).unwrap();
        assert_eq!(interrupted.unwrap().id, turn);
        let mut queue =
            Schedule::recover(serde_json::from_value(state).unwrap(), &recovered).unwrap();
        let visible = |queue: &Schedule| {
            queue
                .items()
                .filter(|i| i.offer().is_none())
                .map(Item::id)
                .collect::<Vec<_>>()
        };
        assert_eq!(visible(&queue), [priority, fourth_id, second_id, arrival]);
        let [early, late] = if reverse {
            [second, first]
        } else {
            [first, second]
        };
        queue.settle_steer(early, Outcome::Declined).unwrap();
        assert!(
            queue
                .begin(&mut recovered, false, |_| panic!())
                .unwrap()
                .is_none()
        );
        queue.settle_steer(late, Outcome::Declined).unwrap();
        let order = [priority, first_id, fourth_id, second_id, third_id, arrival];
        assert_eq!(visible(&queue), order);
        assert_eq!(
            serde_json::to_value(queue.snapshot()).unwrap()["version"],
            1
        );
        for expected in order {
            let next = queue
                .begin(&mut recovered, false, |item| {
                    assert_eq!(item.id(), expected);
                    Ok((target("agent"), draft("next")))
                })
                .unwrap()
                .unwrap();
            recovered.finish(next.id, None, None).unwrap();
        }
    }
}

#[test]
fn late_stop_releases_only_the_requested_draft_and_stale_receipts_cannot_consume_it() {
    let (mut thread, mut queue, turn) = active();
    let a = queue.enqueue(1).unwrap();
    let b = queue.enqueue(2).unwrap();
    let resolve = |_| Ok((target("agent"), draft("private")));
    let (first, _) = queue.offer_steer(&thread, turn, a, resolve).unwrap();
    queue.pause();
    queue.settle_steer(first, Outcome::Declined).unwrap();
    assert!(queue.items().all(Item::held));
    queue.send_one(a).unwrap();
    assert_eq!(
        queue.items().map(Item::held).collect::<Vec<_>>(),
        [false, true]
    );
    let (retry, _) = queue.offer_steer(&thread, turn, a, resolve).unwrap();
    assert!(queue.settle_steer(first, Outcome::Delivered).is_err());
    assert!(queue.items().next().unwrap().offer() == Some(retry));
    assert_eq!((retry.turn(), retry.draft()), (turn, a));
    thread.finish(turn, None, None).unwrap();
    assert!(queue.request_rewind(&thread, 0).is_err());
    let ctx = Context {
        phase: Phase::Idle,
        ..running()
    };
    assert_eq!(
        queue.route(ctx, Intent::Automatic, Message::Prompt, true, false),
        Route::Queue
    );
    queue.settle_steer(retry, Outcome::Delivered).unwrap();
    assert!(queue.settle_steer(retry, Outcome::Declined).is_err());
    assert!(
        queue
            .begin(&mut thread, false, |_| panic!())
            .unwrap()
            .is_none()
    );
    queue.send_one(b).unwrap();
    let next = queue.begin(&mut thread, false, resolve).unwrap().unwrap();
    assert!(next.id > turn && queue.items().next().is_none());
}

#[test]
fn moving_held_commands_and_sending_one_cannot_bypass_a_limit() {
    let (mut thread, mut queue, turn) = active();
    let [front, middle, last] = [0; 3].map(|_| queue.enqueue(5).unwrap());
    queue.pause();
    queue.move_before(front, Some(last)).unwrap();
    assert_eq!(
        queue.items().map(Item::id).collect::<Vec<_>>(),
        [middle, front, last]
    );
    queue.move_before(middle, None).unwrap();
    thread.finish(turn, None, None).unwrap();
    queue.limited(&thread, turn, 5).unwrap();
    queue.send_one(last).unwrap();
    assert_eq!(
        queue
            .items()
            .map(|i| (i.id(), i.held()))
            .collect::<Vec<_>>(),
        [(last, false), (front, true), (middle, true)]
    );
    assert!(
        queue
            .begin(&mut thread, false, |_| panic!())
            .unwrap()
            .is_none()
    );
    queue.reset_limit(turn, 5).unwrap();
    let delivery = queue
        .begin(&mut thread, false, |item| {
            assert_eq!(item.id(), last);
            Ok((target("agent"), draft("/compact")))
        })
        .unwrap()
        .unwrap();
    assert_eq!(delivery.draft.text, "/compact");
    assert!(queue.items().all(Item::held));
}

#[test]
fn recovery_rejects_a_downgrade_mismatched_attempt_or_duplicate_receipt() {
    let (thread, mut queue, turn) = active();
    for _ in 0..2 {
        let id = queue.enqueue(1).unwrap();
        queue
            .offer_steer(&thread, turn, id, |_| {
                Ok((target("agent"), draft("private")))
            })
            .unwrap();
    }
    let snapshot = serde_json::to_value(queue.snapshot()).unwrap();
    for (pointer, value) in [
        ("/version", serde_json::json!(1)),
        ("/items/0/offer/turn", serde_json::json!(turn + 1)),
        ("/items/0/offer/draft", serde_json::json!(2)),
        (
            "/items/1/offer/ticket",
            snapshot["items"][0]["offer"]["ticket"].clone(),
        ),
    ] {
        let mut bad = snapshot.clone();
        *bad.pointer_mut(pointer).unwrap() = value;
        assert!(Schedule::recover(serde_json::from_value(bad).unwrap(), &thread).is_err());
    }
}

#[test]
fn archive_returns_promoted_drafts_for_cleanup_without_reviving_them() {
    use canonic_agent_kit::dispatch::archive::{Group, Request};
    let (mut thread, mut queue, turn) = active();
    let id = queue.enqueue(5).unwrap();
    let (offer, _) = queue
        .offer_steer(&thread, turn, id, |_| Ok((target("agent"), draft("q"))))
        .unwrap();
    let group = Group::new().unwrap();
    let withdrawn = thread
        .begin_archive(group, Request::Stop(turn), Some(&mut queue))
        .unwrap();
    assert!(withdrawn.scheduled[0].offer() == Some(offer));
    assert!(queue.settle_steer(offer, Outcome::Declined).is_err());
    thread.confirm_archive(withdrawn.ticket).unwrap();
    thread.restore_archive(group, Some(&mut queue)).unwrap();
    assert!(queue.settle_steer(offer, Outcome::Declined).is_err());
    assert!(queue.items().next().is_none());
}
