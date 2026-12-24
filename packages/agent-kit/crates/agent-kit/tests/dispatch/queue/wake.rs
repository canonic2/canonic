use super::{Conversation, Schedule, draft, holds, json, setup, target};
use canonic_agent_kit::dispatch::queue::{
    compact::Trigger,
    routing::Outcome,
    wake::{End, Source, latest},
};

#[test]
fn withdrawal_of_a_queued_notice_keeps_the_last_answer_visible() {
    let mut thread = Conversation::default();
    thread.queue().push_back(draft("review"));
    let turn = thread.begin(target("one"), false).unwrap();
    let mut queue = Schedule::default();
    let notice = queue.enqueue_wake(1, Source::Automation).unwrap();
    assert_eq!(notice.source(), Source::Automation);
    let user = queue.enqueue(1).unwrap();
    thread.finish(turn.id, Some("native"), None).unwrap();
    let mut history = vec![End::Executed(4), End::Silent];
    let end = queue.withdraw_wake(notice, &history, 9).unwrap();
    assert_eq!(end, End::CancelledBeforeStart(4));
    history.push(end);
    assert_eq!(latest(&history), Some(0));
    assert!(queue.withdraw_wake(notice, &history, 10).is_err());
    assert_eq!(holds(&queue), [(user, false)]);
    assert!(queue.remove(user).unwrap().wake().is_none());
    history.push(End::CancelledBeforeStart(11));
    assert_eq!(latest(&history), Some(3));
    history.push(end);
    assert_eq!(latest(&history), Some(3));
}

#[test]
fn foreign_and_repeated_receipts_cannot_remove_another_question_or_user_draft() {
    let thread = Conversation::default();
    let mut first = Schedule::default();
    let mut second = Schedule::default();
    let ticket = first.enqueue_wake(1, Source::DelegatedQuestion).unwrap();
    let foreign = second.enqueue_wake(1, Source::DelegatedQuestion).unwrap();
    assert_eq!(ticket.draft(), foreign.draft());
    let saved = serde_json::to_value(first.snapshot()).unwrap();
    assert_eq!(saved["version"], 5);
    let mut queue = Schedule::recover(serde_json::from_value(saved).unwrap(), &thread).unwrap();
    assert!(queue.items().next().unwrap().wake() == Some(ticket));
    assert!(queue.withdraw_wake(foreign, &[], 9).is_err());
    assert_eq!(
        queue.withdraw_wake(ticket, &[], 9).unwrap(),
        End::CancelledBeforeStart(9)
    );
    let user = queue.submit(1).unwrap();
    assert!(queue.withdraw_wake(ticket, &[], 10).is_err());
    assert_eq!(holds(&queue), [(user, false)]);
    assert_eq!(
        serde_json::to_value(queue.snapshot()).unwrap()["version"],
        1
    );
    assert_eq!(latest(&[End::Silent]), None);
}

#[test]
fn an_uncertain_steer_must_be_reconciled_before_withdrawal() {
    let mut thread = Conversation::default();
    thread.queue().push_back(draft("review"));
    let turn = thread.begin(target("one"), false).unwrap();
    let mut queue = Schedule::default();
    let notice = queue.enqueue_wake(1, Source::Automation).unwrap();
    let (offer, _) = queue
        .offer_steer(&thread, turn.id, notice.draft(), |_| {
            Ok((target("one"), draft("updated")))
        })
        .unwrap();
    let mut queue = Schedule::recover(queue.snapshot(), &thread).unwrap();
    assert!(queue.withdraw_wake(notice, &[], 0).is_err());
    queue.settle_steer(offer, Outcome::Declined).unwrap();
    let visible = End::Executed(20);
    let end = queue
        .withdraw_wake(notice, &[visible, End::Silent], 30)
        .unwrap();
    assert_eq!(latest(&[visible, end]), Some(0));
    assert_eq!(queue.items().len(), 0);
}

#[test]
fn compaction_and_receipts_survive_restart_and_corrupt_snapshots_are_rejected() {
    let thread = setup().0;
    let mut queue = Schedule::default();
    queue.request_compaction(&thread, Trigger::Manual).unwrap();
    let first = queue.enqueue_wake(1, Source::Automation).unwrap();
    let second = queue.enqueue_wake(1, Source::DelegatedQuestion).unwrap();
    let state = serde_json::to_value(queue.snapshot()).unwrap();
    let mut wrong = state.clone();
    wrong["version"] = json!(4);
    let mut changed = state.clone();
    changed["items"][0]["wake"]["draft"] = json!(second.draft());
    let mut duplicate = state.clone();
    duplicate["items"][1]["wake"]["nonce"] = state["items"][0]["wake"]["nonce"].clone();
    for bad in [wrong, changed, duplicate] {
        assert!(Schedule::recover(serde_json::from_value(bad).unwrap(), &thread).is_err());
    }
    let mut queue = Schedule::recover(serde_json::from_value(state).unwrap(), &thread).unwrap();
    queue.withdraw_wake(first, &[End::Executed(2)], 4).unwrap();
    assert_eq!(holds(&queue), [(second.draft(), true)]);
    queue.withdraw_wake(second, &[End::Executed(2)], 4).unwrap();
    assert_eq!(
        serde_json::to_value(queue.snapshot()).unwrap()["version"],
        4
    );
    assert!(Schedule::recover(queue.snapshot(), &thread).is_ok());
}
