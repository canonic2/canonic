use super::{Decision, Phase, Runs, Source, binding, run};
use canonic_agent_kit::dispatch::runs::roster::{
    Cause, Event, Item, Job, Kind, OnClose, Prompt, Roster, TurnItem,
};
use serde_json::{Value, json};
use std::fs;

fn new() -> Roster {
    Roster::new(binding(), 42).expect("bound")
}

pub(super) fn item(id: &str, kind: Kind, awaited: bool) -> Item {
    Item {
        id: id.into(),
        kind,
        label: "same visible label".into(),
        awaited,
    }
}

fn event(id: u64, completed_at: u64, prompt: Prompt) -> Event {
    Event {
        run: run(id, Source::Task(id), Phase::Terminal),
        completed_at: Some(completed_at),
        prompt,
    }
}

fn active(id: u64) -> Event {
    Event {
        run: run(id, Source::Task(id), Phase::Active),
        completed_at: None,
        prompt: Prompt::Unsent,
    }
}

fn continuation(id: u64, prior: u64) -> Event {
    let mut event = active(id);
    event.run.source = Source::Continuation(prior);
    event
}

fn ids(jobs: Vec<&Job>) -> Vec<&str> {
    jobs.into_iter().map(|job| job.item.id.as_str()).collect()
}

#[test]
fn provider_close_keeps_survivors_and_loss_notices_or_rolls_back_the_whole_edit() {
    let mut roster = new();
    let owner = event(1, 10, Prompt::Delivered);
    let close = event(2, 20, Prompt::Delivered);
    for (id, kind, awaited) in [
        ("done", Kind::Task, true),
        ("lost", Kind::Command, true),
        ("older", Kind::Agent, false),
        ("survives", Kind::Monitor, false),
    ] {
        roster
            .track(owner.run, item(id, kind, awaited))
            .expect("job");
    }
    roster
        .lost("older", close.run, Cause::Restart)
        .expect("prior loss");
    let prior = roster.snapshot();
    let decide = |job: &Job, run| match job.item.id.as_str() {
        "done" => Ok(OnClose::Finished),
        "lost" => Ok(OnClose::Lost(run)),
        "survives" => Ok(OnClose::Retain),
        _ => panic!("a prior loss cannot be cleared on exit"),
    };
    let mut foreign = close.run;
    foreign.session = 8;
    assert!(roster.provider_closed(|job| decide(job, foreign)).is_err());
    assert_eq!(roster.snapshot(), prior);
    roster
        .provider_closed(|job| decide(job, close.run))
        .expect("reconcile");
    let history = [owner.run, close.run];
    let work = roster.work(&history).expect("history");
    let projection = Runs::observe(&history, &work).expect("observed jobs");
    assert!(projection.in_use(42));
    assert_eq!(projection.decision(1), Some(Decision::Reconcile(1)));
    assert_eq!(projection.decision(2), Some(Decision::Report(2)));
    assert_eq!(ids(roster.jobs().collect()), ["lost", "older", "survives"]);
    assert_eq!(
        ids(roster
            .pending(&[owner, close, active(3)], 3)
            .expect("notices")),
        ["lost", "older"]
    );
}

#[test]
fn exit_combines_native_and_turn_evidence_once_and_replays_leave_delivery_intact() {
    let origin = event(1, 10, Prompt::Delivered);
    let exit = event(2, 20, Prompt::Unsent);
    for (roster_id, roster_wait, turn_wait) in [
        ("native", true, false),
        ("turn", false, true),
        ("native", false, false),
    ] {
        let mut roster = new();
        roster
            .track(origin.run, item(roster_id, Kind::Command, roster_wait))
            .unwrap();
        let mut command = item("turn", Kind::Command, turn_wait);
        command.label = "other label".into();
        let rows = [TurnItem {
            origin: origin.run,
            item: &command,
            native_id: Some("native"),
        }];
        let mut calls = Vec::new();
        roster
            .reconcile(Cause::ProviderExit, &rows, |job| {
                calls.push(job.item.id.clone());
                assert_eq!(job.item.label, "same visible label");
                assert_eq!(job.item.awaited, roster_wait || turn_wait);
                Ok(OnClose::Lost(exit.run))
            })
            .unwrap();
        assert_eq!(calls, [roster_id]);
        let before = roster.snapshot();
        roster
            .reconcile(Cause::Restart, &rows, |_| panic!("already lost"))
            .unwrap();
        assert_eq!(roster.snapshot(), before);
        assert_eq!(
            ids(roster.pending(&[origin, exit, active(3)], 3).unwrap()),
            [roster_id]
        );
        let delivered = event(3, 30, Prompt::Delivered);
        assert_eq!(
            ids(roster
                .pending(&[origin, exit, delivered, active(4)], 4)
                .unwrap()),
            Vec::<&str>::new()
        );
        let history = [origin.run, exit.run];
        let work = roster.work(&history).unwrap();
        let expected = if roster_wait || turn_wait {
            Decision::Reconcile(1)
        } else {
            Decision::Report(1)
        };
        assert_eq!(
            Runs::observe(&history, &work).unwrap().decision(1),
            Some(expected)
        );
    }
}

#[test]
fn a_stale_or_ambiguous_match_cannot_partially_merge_a_later_wait() {
    let mut roster = new();
    let first = event(1, 10, Prompt::Unsent).run;
    let next = event(2, 20, Prompt::Unsent).run;
    roster
        .track(first, item("a", Kind::Monitor, false))
        .unwrap();
    roster
        .track(first, item("b", Kind::Monitor, false))
        .unwrap();
    let old = roster.snapshot();
    let wait = item("step", Kind::Monitor, true);
    let valid = || TurnItem {
        origin: first,
        item: &wait,
        native_id: Some("a"),
    };
    let conflict = item("b", Kind::Monitor, true);
    let wrong = item("a", Kind::Command, false);
    let intermediate = item("a", Kind::Monitor, true);
    for row in [
        TurnItem {
            origin: next,
            ..valid()
        },
        TurnItem {
            native_id: Some("b"),
            ..valid()
        },
        TurnItem {
            item: &conflict,
            ..valid()
        },
        TurnItem {
            item: &wrong,
            native_id: None,
            ..valid()
        },
        TurnItem {
            item: &intermediate,
            native_id: Some("third"),
            ..valid()
        },
        TurnItem {
            origin: super::Run {
                session: 7,
                ..first
            },
            ..valid()
        },
    ] {
        assert!(
            roster
                .reconcile(Cause::Restart, &[valid(), row], |_| panic!("invalid batch"))
                .is_err()
        );
        assert_eq!(roster.snapshot(), old);
    }
    let foreign = super::Run { session: 7, ..next };
    assert!(
        roster
            .reconcile(Cause::Restart, &[valid()], |job| Ok(
                if job.item.id == "a" {
                    OnClose::Finished
                } else {
                    OnClose::Lost(foreign)
                }
            ))
            .is_err()
    );
    assert_eq!(roster.snapshot(), old);
}

#[test]
fn matching_uses_identity_in_either_order_without_collapsing_similarly_named_jobs() {
    let first = event(1, 10, Prompt::Unsent).run;
    let duplicate = item("step", Kind::Monitor, true);
    let native = item("step", Kind::Monitor, false);
    let unrelated = item("other", Kind::Monitor, false);
    let mut rows = [
        TurnItem {
            origin: first,
            item: &duplicate,
            native_id: None,
        },
        TurnItem {
            origin: first,
            item: &native,
            native_id: Some("a"),
        },
        TurnItem {
            origin: first,
            item: &unrelated,
            native_id: None,
        },
    ];
    for _ in 0..2 {
        let mut roster = new();
        roster
            .reconcile(Cause::Restart, &rows, |_| Ok(OnClose::Retain))
            .unwrap();
        assert_eq!(
            roster
                .jobs()
                .map(|job| (job.item.id.as_str(), job.item.awaited))
                .collect::<Vec<_>>(),
            [("a", true), ("other", false)]
        );
        rows.reverse();
    }
}

#[test]
fn private_roster_round_trip_preserves_awaited_ownership_and_detached_lifetime() {
    let mut roster = new();
    let started = run(1, Source::Task(7), Phase::Terminal);
    let latest = run(2, Source::Task(8), Phase::Terminal);
    for (id, kind, awaited) in [
        ("shell", Kind::Command, true),
        ("watch", Kind::Monitor, false),
    ] {
        assert!(roster.track(started, item(id, kind, awaited)).unwrap());
        assert!(!roster.track(started, item(id, kind, awaited)).unwrap());
    }
    assert!(
        roster
            .track(latest, item("shell", Kind::Command, true))
            .is_err()
    );
    let previous = roster
        .jobs()
        .find(|v| v.item.id == "shell")
        .unwrap()
        .clone();
    let runs = [latest, started];
    let view = Runs::observe(&runs, &roster.work(&runs).unwrap()).unwrap();
    assert_eq!(view.decision(7), Some(Decision::Wait(1)));
    roster.lost("shell", latest, Cause::ProviderExit).unwrap();
    assert!(roster.retire(&previous).is_err());
    assert!(roster.lost("shell", started, Cause::Restart).is_err());
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("state.json");
    fs::write(&file, serde_json::to_vec(&roster.snapshot()).unwrap()).unwrap();
    let record = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
    let mut restored = Roster::recover(record, &binding(), 42, |job| job.owner == 1).unwrap();
    let view = Runs::observe(&runs, &restored.work(&runs).unwrap()).unwrap();
    assert_eq!(view.decision(7), Some(Decision::Reconcile(1)));
    assert_eq!(view.decision(8), Some(Decision::Report(2)));
    assert!(view.in_use(42));
    restored.lost("watch", latest, Cause::Restart).unwrap();
    let view = Runs::observe(&runs, &restored.work(&runs).unwrap()).unwrap();
    assert!(!view.in_use(42));
    let events = [
        event(2, 30, Prompt::Delivered),
        event(1, 10, Prompt::Delivered),
        active(3),
    ];
    assert_eq!(
        ids(restored.pending(&events, 3).unwrap()),
        ["shell", "watch"]
    );
    let later = restored.jobs().next().unwrap().clone();
    restored.retire(&later).unwrap();
    assert!(restored.retire(&later).is_err());
}

#[test]
fn completion_order_and_confirmed_attempts_control_notice_delivery() {
    let mut roster = new();
    let queued = event(2, 30, Prompt::Delivered);
    let mut earlier = event(3, 20, Prompt::Delivered);
    let mut next = active(4);
    roster
        .track(queued.run, item("native-resume", Kind::Agent, true))
        .unwrap();
    roster
        .lost("native-resume", queued.run, Cause::Restart)
        .unwrap();
    assert_eq!(
        ids(roster.pending(&[earlier, queued, next], 4).unwrap()),
        ["native-resume"]
    );
    earlier.completed_at = Some(40);
    assert_eq!(
        ids(roster.pending(&[queued, earlier, next], 4).unwrap()),
        [] as [&str; 0]
    );
    earlier.prompt = Prompt::Compaction;
    assert_eq!(
        roster.pending(&[queued, earlier, next], 4).unwrap().len(),
        1
    );
    earlier.prompt = Prompt::Uncertain;
    assert!(roster.pending(&[queued, earlier, next], 4).is_err());
    earlier.run.phase = Phase::RolledBack;
    assert_eq!(
        roster.pending(&[queued, earlier, next], 4).unwrap().len(),
        1
    );
    next.prompt = Prompt::Delivered;
    assert_eq!(
        ids(roster.pending(&[queued, next], 4).unwrap()),
        [] as [&str; 0]
    );
    next.prompt = Prompt::Compaction;
    assert_eq!(
        ids(roster.pending(&[queued, next], 4).unwrap()),
        [] as [&str; 0]
    );
    next.prompt = Prompt::Uncertain;
    assert!(roster.pending(&[queued, next], 4).is_err());
}

#[test]
fn a_completed_continuation_only_settles_its_own_chain() {
    let mut roster = new();
    let a = event(1, 1, Prompt::Delivered);
    let b = event(2, 2, Prompt::Unsent);
    for (source, id) in [(a, "a"), (b, "b")] {
        roster
            .track(source.run, item(id, Kind::Task, true))
            .unwrap();
        roster.lost(id, source.run, Cause::Restart).unwrap();
    }
    let mut retry = continuation(3, 1);
    retry.run.phase = Phase::Interrupted;
    retry.completed_at = Some(3);
    let mut follow = continuation(4, 3);
    let history = [a, b, retry, follow];
    assert_eq!(ids(roster.pending(&history, 4).unwrap()), ["a"]);
    follow.run.phase = Phase::Terminal;
    follow.completed_at = Some(4);
    follow.prompt = Prompt::Delivered;
    let history = [a, b, retry, follow, active(5)];
    assert_eq!(ids(roster.pending(&history, 5).unwrap()), ["b"]);
    follow.run.phase = Phase::RolledBack;
    assert_eq!(
        ids(roster
            .pending(&[b, a, retry, follow, active(5)], 5)
            .unwrap()),
        ["a", "b"]
    );
    assert!(roster.pending(&[a, b, continuation(3, 3)], 3).is_err());
    assert!(roster.pending(&[a, b, continuation(4, 3)], 4).is_err());
}

#[test]
fn switching_providers_and_inconsistent_histories_do_not_consume_notices() {
    let mut roster = new();
    let mut source = event(1, 1, Prompt::Delivered);
    let mut other = event(2, 2, Prompt::Delivered);
    other.run.session = 99;
    assert!(
        roster
            .track(other.run, item("job", Kind::Task, true))
            .is_err()
    );
    roster
        .track(source.run, item("job", Kind::Task, true))
        .unwrap();
    assert!(roster.lost("job", other.run, Cause::Restart).is_err());
    roster.lost("job", source.run, Cause::Restart).unwrap();
    assert_eq!(
        ids(roster.pending(&[source, other, active(3)], 3).unwrap()),
        ["job"]
    );
    assert!(
        roster
            .pending(&[source, other, continuation(3, 2)], 3)
            .is_err()
    );
    assert!(roster.pending(&[source, source, active(3)], 3).is_err());
    assert!(roster.pending(&[active(3)], 3).is_err());
    assert!(roster.work(&[other.run]).is_err());
    source.run.session = 99;
    assert!(roster.pending(&[source, active(3)], 3).is_err());
}

#[test]
fn restore_rejects_foreign_scope_unknown_versions_and_conflicting_records() {
    let mut roster = new();
    let source = active(1).run;
    roster
        .track(source, item("agent", Kind::Agent, true))
        .unwrap();
    let record = roster.snapshot();
    let mut other = binding();
    other.account = "other".into();
    assert!(Roster::recover(record.clone(), &other, 42, |_| panic!()).is_err());
    assert!(Roster::recover(record.clone(), &binding(), 43, |_| panic!()).is_err());
    assert!(Roster::recover(record.clone(), &binding(), 42, |_| false).is_err());
    let future = json!({"version":2,"other":true});
    assert_eq!(
        Roster::recover(future, &binding(), 42, |_| panic!())
            .err()
            .unwrap()
            .code,
        "agent_roster_version"
    );
    let mut invalid: Value = record.clone();
    invalid["jobs"][0]["item"]["id"] = json!("\n");
    assert!(Roster::recover(invalid, &binding(), 42, |_| panic!()).is_err());
    let mut duplicate = record.clone();
    duplicate["jobs"] = json!([record["jobs"][0], record["jobs"][0]]);
    assert!(Roster::recover(duplicate, &binding(), 42, |_| panic!()).is_err());
}
