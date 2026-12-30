//! Cancellation and restoration across startup, late delivery and recovery.
use super::{Entry, Role, Thread, draft, json, target};
use canonic_agent_kit::dispatch::{
    archive::{Group, Request},
    queue::Schedule,
};
use serde_json::Value;

type Conversation = Thread<&'static str>;

fn start(thread: &mut Conversation) -> u64 {
    thread.queue().push_back(draft("first"));
    thread
        .begin(target("acme"), false)
        .expect("claimed turn")
        .id
}

#[test]
fn archive_revokes_start_restart_and_late_steers_without_faking_completion() {
    let mut thread = Conversation::default();
    let id = start(&mut thread);
    let group = Group::new().unwrap();
    thread.queue().push_back(draft("waiting"));
    assert!(thread.begin_archive(group, Request::Idle, None).is_err());
    assert!(
        thread
            .begin_archive(group, Request::Stop(id + 1), None)
            .is_err()
    );
    thread.check_attempt(id).unwrap();
    let withdrawn = thread
        .begin_archive(group, Request::Stop(id), None)
        .unwrap();
    assert_eq!(withdrawn.drafts[0].text, "waiting");
    assert_eq!(withdrawn.interrupted.unwrap().id, id);
    assert!(thread.history().is_empty());
    assert!(thread.check_attempt(id).is_err());
    assert!(
        thread
            .record(
                id,
                Entry {
                    role: Role::Assistant,
                    text: "late".into()
                }
            )
            .is_err()
    );
    assert!(thread.finish(id, Some("stale"), None).is_err());
    thread.queue().push_back(draft("late follow-up"));
    assert!(thread.begin(target("acme"), false).is_err());
    assert!(thread.steer(id, |_| panic!("retired turn")).is_err());
    assert!(thread.restore_archive(group, None).is_err());
    thread.confirm_archive(withdrawn.ticket).unwrap();
    assert!(thread.restore_archive(group, None).is_err());
    assert_eq!(thread.queue().pop_front().unwrap().text, "late follow-up");
    thread.restore_archive(group, None).unwrap();
    let next = start(&mut thread);
    assert!(next > id);
    assert!(thread.check_attempt(id).is_err());
    assert!(thread.confirm_archive(withdrawn.ticket).is_err());
    thread.check_attempt(next).unwrap();
}

fn recover(thread: &Conversation, schedule: &Schedule) -> (Conversation, Schedule) {
    let saved = serde_json::to_vec(&thread.snapshot()).expect("save journal");
    let queue = serde_json::to_vec(&schedule.snapshot()).expect("save schedule");
    let (thread, interrupted) =
        Conversation::recover(serde_json::from_slice(&saved).expect("journal")).expect("thread");
    assert!(interrupted.is_none());
    let schedule = Schedule::recover(serde_json::from_slice(&queue).expect("schedule"), &thread)
        .expect("matching pair");
    (thread, schedule)
}

#[test]
fn recovery_keeps_the_cleanup_ticket_and_rejects_mixed_queues() {
    let mut thread = Conversation::default();
    let mut schedule = Schedule::default();
    let group = Group::new().unwrap();
    let id = start(&mut thread);
    thread
        .record(
            id,
            Entry {
                role: Role::Assistant,
                text: "partial".into(),
            },
        )
        .unwrap();
    let item = schedule.enqueue(9).unwrap();
    let prior = schedule.snapshot();
    let withdrawn = thread
        .begin_archive(group, Request::Stop(id), Some(&mut schedule))
        .unwrap();
    assert_eq!(withdrawn.interrupted.unwrap().messages[1].text, "partial");
    assert_eq!(withdrawn.scheduled[0].id(), item);
    assert!(Schedule::recover(prior, &thread).is_err());
    let (mut thread, mut schedule) = recover(&thread, &schedule);
    let status = thread.archive_status().unwrap();
    assert!(status.group == group && status.ticket == withdrawn.ticket && !status.confirmed);
    assert_eq!(status.turn, Some(id));
    assert!(
        schedule
            .begin(&mut thread, false, |_| panic!("archived"))
            .is_err()
    );
    assert!(schedule.submit(9).is_err());
    assert!(schedule.enqueue(9).is_err());
    assert!(schedule.resume().is_err());
    assert!(thread.restore_archive(group, Some(&mut schedule)).is_err());
    thread.confirm_archive(status.ticket).unwrap();
    let (mut thread, mut schedule) = recover(&thread, &schedule);
    assert!(thread.archive_status().unwrap().confirmed);
    assert!(thread.confirm_archive(status.ticket).is_err());
    assert!(thread.restore_archive(group, None).is_err());
    assert!(
        thread
            .restore_archive(group, Some(&mut Schedule::default()))
            .is_err()
    );
    let archived = schedule.snapshot();
    thread.restore_archive(group, Some(&mut schedule)).unwrap();
    assert!(Schedule::recover(archived, &thread).is_err());
    assert_eq!(schedule.items().count(), 0);
    assert!(schedule.enqueue(9).unwrap() > item);
}

#[test]
fn self_archive_waits_for_the_latest_settled_turn_and_follow_ups() {
    let mut thread = Conversation::default();
    let mut schedule = Schedule::default();
    let group = Group::new().unwrap();
    let first = start(&mut thread);
    thread.finish(first, None, None).unwrap();
    let second = start(&mut thread);
    let request = Request::After(second);
    assert!(thread.begin_archive(group, request, None).is_err());
    thread.finish(second, Some("native"), None).unwrap();
    assert!(
        thread
            .begin_archive(group, Request::After(first), None)
            .is_err()
    );
    let draft_id = schedule.enqueue(9).unwrap();
    assert!(
        thread
            .begin_archive(group, request, Some(&mut schedule))
            .is_err()
    );
    assert!(schedule.remove(draft_id).is_some());
    schedule.limited(&thread, second, 9).unwrap();
    let mut foreign = Conversation::default();
    assert!(
        foreign
            .begin_archive(group, Request::Idle, Some(&mut schedule))
            .is_err()
    );
    assert!(foreign.archive_status().is_none());
    let rewind = schedule.request_rewind(&thread, first).unwrap();
    assert!(
        thread
            .begin_archive(group, Request::Idle, Some(&mut schedule))
            .is_err()
    );
    schedule.fail_rewind(rewind.id()).unwrap();
    let withdrawn = thread
        .begin_archive(group, request, Some(&mut schedule))
        .unwrap();
    assert_eq!(withdrawn.continuation, Some("native"));
    assert!(schedule.request_rewind(&thread, first).is_err());
    assert!(thread.compact(first, None).is_err());
    assert!(thread.rewind(first).is_err());
    thread.confirm_archive(withdrawn.ticket).unwrap();
    thread.restore_archive(group, Some(&mut schedule)).unwrap();
    assert_eq!(schedule.limit(), Some((second, 9)));
    schedule.reset_limit(second, 9).unwrap();
    thread.queue().push_back(draft("explicit"));
    assert!(
        thread
            .begin(target("acme"), false)
            .unwrap()
            .resume
            .is_none()
    );
}

#[test]
fn only_group_members_restore_and_each_requires_its_own_confirmation() {
    let group = Group::new().unwrap();
    let mut parent = Conversation::default();
    let mut side = Conversation::default();
    let mut prior = Conversation::default();
    let old = Group::new().unwrap();
    let earlier = prior.begin_archive(old, Request::Idle, None).unwrap();
    prior.confirm_archive(earlier.ticket).unwrap();
    let a = parent.begin_archive(group, Request::Idle, None).unwrap();
    let b = side.begin_archive(group, Request::Idle, None).unwrap();
    assert!(side.confirm_archive(a.ticket).is_err());
    assert!(prior.begin_archive(group, Request::Idle, None).is_err());
    parent.confirm_archive(a.ticket).unwrap();
    side.confirm_archive(b.ticket).unwrap();
    parent.restore_archive(group, None).unwrap();
    side.restore_archive(group, None).unwrap();
    assert!(prior.restore_archive(group, None).is_err());
    assert!(prior.archive_status().unwrap().group == old);
}

#[test]
fn active_archive_metadata_cannot_be_downgraded_or_mistaken_for_a_live_turn() {
    let mut thread = Conversation::default();
    let mut queue = Schedule::default();
    let first = start(&mut thread);
    let active = serde_json::to_value(thread.snapshot()).unwrap();
    assert_eq!(active["version"], 1);
    assert!(active.get("archive").is_none());
    let group = Group::new().unwrap();
    thread
        .begin_archive(group, Request::Stop(first), Some(&mut queue))
        .unwrap();
    let saved = serde_json::to_value(thread.snapshot()).unwrap();
    assert_eq!(saved["version"], 2);
    for (path, change) in [
        ("/archive/turn", json!(9)),
        ("/archive", Value::Null),
        ("/version", json!(1)),
        ("/interrupted", active["interrupted"].clone()),
    ] {
        let mut bad = saved.clone();
        *bad.pointer_mut(path).unwrap() = change;
        assert!(Conversation::recover(serde_json::from_value(bad).unwrap()).is_err());
    }
    let mut bad = serde_json::to_value(queue.snapshot()).unwrap();
    assert_eq!(bad["version"], 2);
    bad["version"] = json!(1);
    assert!(Schedule::recover(serde_json::from_value(bad).unwrap(), &thread).is_err());
}
