//! Exercise native receipts against real queue reservations and Stop.
use super::{Thread, draft, target};
use canonic_agent_kit::{
    claude::steering::{
        Action, End, Tracker, Update,
        recovery::{reconcile, t3_uuid},
    },
    dispatch::queue::{
        Schedule,
        routing::{Offer, Outcome},
    },
};
use serde_json::{Value, json};
use std::io::Cursor;

struct Fixture {
    thread: Thread<()>,
    queue: Schedule,
    turn: u64,
    tracker: Tracker,
}

impl Fixture {
    fn new() -> Self {
        let mut thread = Thread::default();
        thread.queue().push_back(draft("root"));
        let turn = thread
            .begin(target("claude"), false)
            .expect("start Claude turn")
            .id;
        let tracker = Tracker::new(&thread, turn, "local", "root").expect("attach native tracker");
        Self {
            thread,
            queue: Schedule::default(),
            turn,
            tracker,
        }
    }

    fn offer(&mut self, key: &str) -> Offer {
        let item = self.queue.enqueue(1).expect("enqueue follow-up");
        let (offer, _) = self
            .queue
            .offer_steer(&self.thread, self.turn, item, |_| {
                Ok((target("claude"), draft(key)))
            })
            .expect("reserve a steer");
        self.tracker
            .register(&self.thread, &self.queue, key, offer)
            .expect("register offer");
        offer
    }

    fn observe(&mut self, frame: &Value) -> Update {
        self.tracker
            .observe(&self.thread, &mut self.queue, frame)
            .expect("observe native frame")
    }

    fn lifecycle(&mut self, key: &str, state: &str) -> Update {
        self.observe(&json!({"type":"command_lifecycle","command_uuid":key,"state":state}))
    }
}

fn result(id: &str, key: &str, reason: &str) -> Value {
    json!({"type":"result","uuid":id,"session_id":"local","user_message_uuid":key,
        "subtype":"success","is_error":false,"terminal_reason":reason})
}

#[test]
fn cancelling_approval_after_a_read_steer_ends_the_turn_and_frees_the_next_draft() {
    let mut t = Fixture::new();
    let first = t.offer("follow");
    let queued = t.queue.enqueue(1).unwrap();
    assert_eq!(t.lifecycle("follow", "completed"), Update::default());
    assert!(t.queue.items().next().unwrap().held());
    assert_eq!(t.lifecycle("follow", "started").delivered, [first.draft()]);
    assert_eq!(t.lifecycle("follow", "started"), Update::default());
    assert_eq!(
        t.observe(&result("r", "root", "aborted_tools")).action,
        Action::Finish
    );
    t.thread.finish(t.turn, None, None).unwrap();
    let next = t.queue.items().next().unwrap();
    assert_eq!(next.id(), queued);
    assert!(!next.held());
    assert_eq!(t.tracker.end(), End::Settled);
}

#[test]
fn only_unread_followups_can_keep_an_interrupted_reply_alive() {
    let mut t = Fixture::new();
    let first = t.offer("first");
    let second = t.offer("second");
    let interrupted = result("r", "first", "aborted_streaming");
    let update = t.observe(&interrupted);
    assert_eq!(update.delivered, [first.draft()]);
    assert_eq!(update.action, Action::Hold);
    let partial = json!({"type":"stream_event","session_id":"local",
        "user_message_uuids":["first","second","second"],"user_message_uuid":"second"});
    let accepted = t.observe(&partial);
    assert_eq!(accepted.delivered, [second.draft()]);
    assert_eq!(accepted.action, Action::Absorb);
    assert_eq!(t.observe(&interrupted), Update::default());
    assert_eq!(t.observe(&partial), Update::default());
    assert_eq!(
        t.observe(&result("final", "second", "completed")).action,
        Action::Finish
    );
    assert_eq!(t.queue.items().len(), 0);
}

#[test]
fn explicit_declines_restore_the_drafts_and_release_the_held_result_once() {
    let mut t = Fixture::new();
    let one = t.offer("one");
    let two = t.offer("two");
    assert_eq!(
        t.observe(&result("r", "root", "completed")).action,
        Action::Hold
    );
    t.queue.pause();
    assert_eq!(t.lifecycle("two", "discarded").declined, Some(two.draft()));
    assert_eq!(t.lifecycle("two", "cancelled"), Update::default());
    let last = t.lifecycle("one", "refused");
    assert_eq!(last.declined, Some(one.draft()));
    assert_eq!(last.action, Action::FinishHeld);
    let restored = t
        .queue
        .items()
        .map(|item| (item.id(), item.held(), item.offer().is_none()))
        .collect::<Vec<_>>();
    assert_eq!(
        restored,
        [(one.draft(), true, true), (two.draft(), true, true)]
    );
    assert_eq!(t.tracker.end(), End::Settled);
}

#[test]
fn a_terminal_echo_consumes_all_receipts_in_order_or_none_on_stale_evidence() {
    let mut t = Fixture::new();
    let first = t.offer("first");
    let second = t.offer("second");
    let mut reply = result("r", "first", "completed");
    reply["user_message_uuids"] = json!(["second", "first"]);
    assert!(
        t.tracker
            .register(&t.thread, &t.queue, "root", second)
            .is_err()
    );
    assert!(
        t.tracker
            .register(&t.thread, &t.queue, "another", first)
            .is_err()
    );
    t.queue.settle_steer(first, Outcome::Declined).unwrap();
    assert!(t.tracker.observe(&t.thread, &mut t.queue, &reply).is_err());
    assert!(t.queue.items().any(|item| item.offer() == Some(second)));

    let mut fresh = Fixture::new();
    let a = fresh.offer("first");
    let b = fresh.offer("second");
    let update = fresh.observe(&reply);
    assert_eq!(update.delivered, [b.draft(), a.draft()]);
    assert_eq!(update.action, Action::Finish);
    assert_eq!(fresh.queue.items().len(), 0);
}

#[test]
fn stop_lost_stream_and_legacy_or_failed_results_never_auto_retry_an_uncertain_send() {
    for mode in ["stop", "legacy", "lost", "aborted", "error"] {
        let mut t = Fixture::new();
        t.offer("unresolved");
        let mut frame = result("reply", "root", "completed");
        match mode {
            "stop" => {
                t.thread.begin_stop(t.turn).unwrap();
                frame["terminal_reason"] = json!("aborted_tools");
            }
            "legacy" => frame["user_message_uuid"] = Value::Null,
            "aborted" => frame["terminal_reason"] = json!("aborted_tools"),
            "error" => frame["is_error"] = json!(true),
            _ => {}
        }
        let (wanted, end) = match mode {
            "lost" => (Action::Hold, End::FinishHeld),
            "aborted" => (Action::Hold, End::Disconnected),
            _ => (Action::Finish, End::Settled),
        };
        assert_eq!(t.observe(&frame).action, wanted);
        assert_eq!(t.tracker.end(), end);
        assert!(t.queue.items().next().unwrap().offer().is_some());
    }
}

#[test]
fn unrelated_or_malformed_evidence_cannot_settle_a_turn_or_consume_a_draft() {
    let mut t = Fixture::new();
    t.offer("pending");
    let foreign = result("r", "other", "completed");
    assert_eq!(t.observe(&foreign), Update::default());
    let mut frame = result("r", "pending", "completed");
    frame["parent_tool_use_id"] = json!("child");
    assert_eq!(t.observe(&frame), Update::default());
    frame["parent_tool_use_id"] = Value::Null;
    frame["user_message_uuids"] = json!(["pending", false]);
    assert!(t.tracker.observe(&t.thread, &mut t.queue, &frame).is_err());
    frame["user_message_uuids"] = json!(["root"]);
    assert!(t.tracker.observe(&t.thread, &mut t.queue, &frame).is_err());
    frame["user_message_uuid"] = Value::Null;
    frame["user_message_uuids"] = Value::Null;
    frame["origin"] = json!({"kind":"agent"});
    assert_eq!(t.observe(&frame), Update::default());
    frame["session_id"] = json!("other");
    assert!(t.tracker.observe(&t.thread, &mut t.queue, &frame).is_err());
    t.thread.finish(t.turn, None, None).unwrap();
    assert!(
        t.tracker
            .observe(&t.thread, &mut t.queue, &foreign)
            .is_err()
    );
    assert!(t.queue.items().next().unwrap().held());
}

fn removal(id: &str) -> String {
    let item = json!({"type":"queue-operation","operation":"remove","sessionId":"local","reason":"absorbed_mid_turn","commandUuid":id});
    format!("{item}\n")
}

#[test]
fn recovering_before_the_last_echo_uses_only_complete_native_receipts() {
    let uuid = t3_uuid("provider-turn", "one").unwrap();
    assert_eq!(uuid.len(), 36);
    assert_eq!(uuid.as_bytes()[14], b'8');
    assert_eq!(uuid.as_bytes()[19], b'8');
    assert_ne!(uuid, t3_uuid("provider-turno", "ne").unwrap());
    assert_ne!(uuid, t3_uuid("later-turn", "one").unwrap());
    assert!(t3_uuid("turn\0", "one").is_err());
    let mut t = Fixture::new();
    let read = t.offer(&uuid);
    let waiting = t.offer("unresolved");
    let queued = t.queue.enqueue(1).unwrap();
    let (thread, interrupted) = Thread::<()>::recover(t.thread.snapshot()).unwrap();
    let turn = interrupted.unwrap().id;
    let mut queue = Schedule::recover(t.queue.snapshot(), &thread).unwrap();
    let key = t3_uuid("provider-turn", "one").unwrap();
    let offers = [(key.as_str(), read), ("unresolved", waiting)];
    let first = removal(&key);
    let incomplete = removal("unresolved");
    let tail = format!(
        "{first}{}{first}{}",
        removal("unresolved").replace("local", "other"),
        incomplete.trim_end()
    );
    let mut data = Cursor::new(format!("ignored prefix\n{tail}"));
    assert_eq!(
        reconcile(&mut queue, turn, "local", &offers, &mut data, tail.len()).unwrap(),
        [read.draft()]
    );
    let remaining: Vec<_> = queue.items().map(|item| (item.id(), item.held())).collect();
    assert_eq!(remaining, [(waiting.draft(), true), (queued, false)]);
    assert!(reconcile(&mut queue, turn, "local", &offers, &mut data, tail.len()).is_err());
}

#[test]
fn tail_truncation_and_non_delivery_records_leave_the_offer_held() {
    let mut t = Fixture::new();
    let offer = t.offer("follow");
    let receipt = removal("follow");
    for bytes in [
        format!(" {receipt}"),
        receipt.replace("remove", "enqueue"),
        receipt.replace("queue-operation", "assistant"),
        receipt.replace("absorbed_mid_turn", "expired"),
        format!("bad row\n{}", receipt.trim_end()),
    ] {
        let mut input = Cursor::new(bytes);
        let confirmed = reconcile(
            &mut t.queue,
            t.turn,
            "local",
            &[("follow", offer)],
            &mut input,
            receipt.len(),
        )
        .unwrap();
        assert_eq!(confirmed, Vec::<u64>::new());
        assert!(t.queue.items().next().unwrap().held());
    }
}

#[test]
fn stale_or_ambiguous_bindings_leave_the_whole_recovery_batch_untouched() {
    let mut t = Fixture::new();
    let first = t.offer("one");
    let second = t.offer("two");
    let mut data = Cursor::new(format!("{}{}", removal("one"), removal("two")));
    for keys in [
        [("one", first), ("two", first)],
        [("one", first), ("one", second)],
    ] {
        assert!(reconcile(&mut t.queue, t.turn, "local", &keys, &mut data, 4096).is_err());
    }
    let offers = [("one", first), ("two", second)];
    assert!(reconcile(&mut t.queue, t.turn + 1, "local", &offers, &mut data, 4096).is_err());
    assert!(reconcile(&mut t.queue, t.turn, "local", &offers, &mut data, 0).is_err());
    t.queue.settle_steer(second, Outcome::Declined).unwrap();
    assert!(reconcile(&mut t.queue, t.turn, "local", &offers, &mut data, 4096).is_err());
    assert_eq!(t.queue.items().len(), 2);
    assert!(t.queue.items().next().unwrap().held());
}
