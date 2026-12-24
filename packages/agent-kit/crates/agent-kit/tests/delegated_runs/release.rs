use super::{Binding, Phase, Runs, Source, Tasks, binding, run};
use canonic_agent_kit::dispatch::{
    Consumption,
    runs::roster::{
        Item, Kind, Roster,
        release::{Delivery, Loaded, Mode, Owner, Release, Use},
    },
};
use std::collections::BTreeSet;

fn loaded(binding: &Binding) -> Loaded<'_> {
    Loaded {
        binding,
        session: 42,
        generation: 3,
        native: "worker",
    }
}

#[test]
fn linked_cleanup_uses_the_receiver_and_rejects_stale_or_busy_sessions() {
    let receiver = binding();
    let mut sender = receiver.clone();
    sender.environment = "other".into();
    let current = loaded(&receiver);
    let origin = Owner::Linked {
        sender: &sender.environment,
    };
    let roster = Roster::new(receiver.clone(), 42).unwrap();
    for live in [
        loaded(&sender),
        Loaded {
            generation: 4,
            ..current
        },
        Loaded {
            native: "different",
            ..current
        },
    ] {
        assert!(
            roster
                .release(current, live, &[], origin, Use::Idle, Mode::Idle)
                .is_err()
        );
    }
    assert!(
        roster
            .release(
                current,
                current,
                &[],
                Owner::Linked { sender: "host" },
                Use::Idle,
                Mode::Idle
            )
            .is_err()
    );
    for usage in [Use::Attached, Use::Pending, Use::Listening] {
        assert_eq!(
            roster
                .release(current, current, &[], origin, usage, Mode::Idle)
                .unwrap(),
            Release::Wait
        );
    }
    for phase in [
        Phase::Queued,
        Phase::Active,
        Phase::Waiting,
        Phase::Held,
        Phase::Interrupted,
    ] {
        let runs = [run(8, Source::Task(7), phase)];
        let decision = roster
            .release(current, current, &runs, origin, Use::Idle, Mode::Idle)
            .unwrap();
        assert_eq!(decision, Release::Wait);
        assert!(decision.codex().unwrap().is_none());
    }
}

#[test]
fn interruptions_defer_release_until_recovered_even_with_work_elsewhere() {
    let receiver = binding();
    let current = loaded(&receiver);
    let origin = Owner::Linked { sender: "other" };
    let roster = Roster::new(receiver.clone(), 42).unwrap();
    let done = run(8, Source::Task(7), Phase::Terminal);
    let interrupted = run(6, Source::Task(5), Phase::Interrupted);
    let retry = run(7, Source::Continuation(6), Phase::Terminal);
    assert_eq!(
        roster
            .release(
                current,
                current,
                &[done, interrupted],
                origin,
                Use::Idle,
                Mode::Idle
            )
            .unwrap(),
        Release::Wait
    );
    let elsewhere = super::Run {
        session: 99,
        ordinal: 9,
        ..interrupted
    };
    assert_eq!(
        roster
            .release(
                current,
                current,
                &[done, interrupted, elsewhere],
                origin,
                Use::Idle,
                Mode::Idle
            )
            .unwrap(),
        Release::Wait
    );
    assert_eq!(
        roster
            .release(
                current,
                current,
                &[done, retry, interrupted],
                origin,
                Use::Idle,
                Mode::Idle
            )
            .unwrap(),
        Release::Archive("worker")
    );
}

#[test]
fn only_completed_jobs_release_and_archive_only_skips_conversations() {
    let receiver = binding();
    let current = loaded(&receiver);
    let origin = Owner::Linked { sender: "other" };
    let mut roster = Roster::new(receiver.clone(), 42).unwrap();
    let done = run(8, Source::Task(7), Phase::Terminal);
    roster
        .track(
            done,
            Item {
                kind: Kind::Monitor,
                awaited: false,
                id: "busy".into(),
                label: "monitor".into(),
            },
        )
        .unwrap();
    assert_eq!(
        roster
            .release(current, current, &[done], origin, Use::Idle, Mode::Idle)
            .unwrap(),
        Release::Wait
    );
    let job = roster.jobs().next().unwrap().clone();
    roster.retire(&job).unwrap();
    for mode in [Mode::Idle, Mode::ArchiveOnly] {
        assert_eq!(
            roster
                .release(current, current, &[done], origin, Use::Idle, mode)
                .unwrap(),
            Release::Archive("worker")
        );
        assert_eq!(
            roster
                .release(current, current, &[], origin, Use::Idle, mode)
                .unwrap(),
            Release::Archive("worker")
        );
    }
    assert_eq!(
        roster
            .release(
                current,
                current,
                &[done],
                Owner::Conversation,
                Use::Idle,
                Mode::Idle
            )
            .unwrap(),
        Release::Unload("worker")
    );
    assert_eq!(
        roster
            .release(
                current,
                current,
                &[done],
                Owner::Conversation,
                Use::Idle,
                Mode::ArchiveOnly
            )
            .unwrap(),
        Release::Skip
    );
}

#[test]
fn local_archive_waits_through_queue_claim_and_read_then_rechecks_the_latest_task() {
    let host = binding();
    let current = loaded(&host);
    let roster = Roster::new(host.clone(), 42).unwrap();
    let mut tasks = Tasks::new(host.clone(), BTreeSet::new());
    let parent = tasks.begin_turn(0).unwrap();
    let child = tasks.delegate(0, host.clone(), BTreeSet::new()).unwrap();
    let runs = [run(5, Source::Task(child), Phase::Terminal)];
    let view = Runs::observe(&runs, &[]).unwrap();
    let settlement = view
        .settle(&mut tasks, child, 5, || Ok("approved".into()))
        .unwrap();
    let review = |tasks: &Tasks, delivery| {
        roster
            .release(
                current,
                current,
                &runs,
                Owner::Local {
                    tasks,
                    settlement,
                    delivery,
                },
                Use::Idle,
                Mode::Idle,
            )
            .expect("bound session")
    };
    assert_eq!(review(&tasks, Delivery::Delivered), Release::Wait);
    let receipt = tasks.claim_results(0, 1).unwrap().unwrap().receipt;
    assert_eq!(review(&tasks, Delivery::Delivered), Release::Wait);
    tasks.wait_for_read(0, parent, receipt).unwrap();
    assert_eq!(review(&tasks, Delivery::Acknowledged), Release::Wait);
    tasks
        .confirm_read(0, parent, receipt, Consumption::Read)
        .unwrap();
    for pending in [Delivery::Pending, Delivery::Claimed] {
        assert_eq!(review(&tasks, pending), Release::Wait);
    }
    assert_eq!(
        review(&tasks, Delivery::Acknowledged),
        Release::Archive("worker")
    );
    let newer = run(9, Source::Task(child + 1), Phase::Terminal);
    let old = Owner::Local {
        settlement,
        tasks: &tasks,
        delivery: Delivery::Delivered,
    };
    assert!(
        roster
            .release(
                current,
                current,
                &[newer, runs[0]],
                old,
                Use::Idle,
                Mode::Idle
            )
            .is_err()
    );
}
