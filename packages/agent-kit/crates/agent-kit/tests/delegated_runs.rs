//! A native thread can serve more than one delegation.
#![cfg(feature = "relay")]

use canonic_agent_kit::dispatch::{
    Binding, Tasks,
    runs::{Decision, Phase, Run, Runs, Source, Work},
};
use std::collections::BTreeSet;

#[path = "delegated_runs/cancel.rs"]
mod cancel;

#[path = "delegated_runs/roster.rs"]
mod roster;

#[path = "delegated_runs/release.rs"]
mod release;

#[path = "delegated_runs/idle.rs"]
mod idle;

#[path = "delegated_runs/commands.rs"]
mod commands;

#[path = "delegated_runs/reads.rs"]
mod reads;

#[cfg(feature = "workflow-sqlite")]
#[path = "delegated_runs/directory.rs"]
mod directory;

fn binding() -> Binding {
    Binding {
        agent: "reviewer".into(),
        account: "acme".into(),
        workspace: "project".into(),
        environment: "host".into(),
    }
}

fn run(ordinal: u64, source: Source, phase: Phase) -> Run {
    Run {
        ordinal,
        session: 42,
        source,
        phase,
    }
}

#[test]
fn interrupted_work_stays_with_its_follow_up_while_another_reports() {
    let mut tasks = Tasks::new(binding(), BTreeSet::new());
    let build = tasks.delegate(0, binding(), BTreeSet::new()).unwrap();
    let note = tasks.delegate(0, binding(), BTreeSet::new()).unwrap();
    let first = run(1, Source::Task(build), Phase::Terminal);
    let later = run(2, Source::Task(note), Phase::Terminal);
    let live = Runs::observe(&[first, later], &[Work::Awaited(1)]).unwrap();
    assert_eq!(live.decision(build), Some(Decision::Wait(1)));
    assert!(live.in_use(42));
    assert!(live.report(&mut tasks, build, 1, "interim".into()).is_err());
    live.report(&mut tasks, note, 2, "note".into()).unwrap();

    let lost = Runs::observe(&[later, first], &[Work::Lost(1)]).unwrap();
    assert_eq!(lost.decision(build), Some(Decision::Reconcile(1)));
    assert!(!lost.in_use(42));
    let retry = run(3, Source::Continuation(1), Phase::Active);
    let restarting = Runs::observe(&[later, retry, first], &[Work::Lost(1)]).unwrap();
    assert_eq!(restarting.decision(build), Some(Decision::Wait(3)));
    let finished = Run {
        phase: Phase::Terminal,
        ..retry
    };
    let recovered = Runs::observe(&[later, finished, first], &[Work::Lost(1)]).unwrap();
    assert!(
        recovered
            .report(&mut tasks, build, 2, "wrong".into())
            .is_err()
    );
    assert!(
        recovered
            .report(&mut tasks, build, 1, "interim".into())
            .is_err()
    );
    assert_eq!(
        recovered
            .report(&mut tasks, build, 3, "built".into())
            .unwrap(),
        0
    );
    let batch = tasks.claim_results(0, 1).unwrap().unwrap();
    assert_eq!(batch.results.len(), 2);
    assert_eq!(batch.results[0].child, note);
    assert_eq!(batch.results[1].child, build);
    assert_eq!(batch.results[1].text, "built");
}

#[test]
fn a_detached_command_keeps_its_session_after_the_delegate_is_gone() {
    let mut tasks = Tasks::new(binding(), BTreeSet::new());
    let id = tasks.delegate(0, binding(), BTreeSet::new()).unwrap();
    let done = run(5, Source::Task(id), Phase::Terminal);
    let view = Runs::observe(&[done], &[Work::Detached(5)]).unwrap();
    view.report(&mut tasks, id, 5, "started".into()).unwrap();
    assert!(tasks.get(id).is_none());
    assert!(view.in_use(42));
    assert!(!view.in_use(43));
    assert!(!Runs::observe(&[done], &[]).unwrap().in_use(42));
}

#[test]
fn nested_wakes_inherit_the_task_and_executing_runs_take_priority_over_queue_order() {
    let mut runs = [
        run(4, Source::Wake(2), Phase::Terminal),
        run(1, Source::Task(9), Phase::Terminal),
        run(2, Source::Wake(1), Phase::Waiting),
        run(3, Source::Task(9), Phase::Queued),
        run(5, Source::Task(9), Phase::Held),
        run(6, Source::Task(9), Phase::CancelledBeforeStart),
    ];
    assert_eq!(
        Runs::observe(&runs, &[]).unwrap().decision(9),
        Some(Decision::Wait(2))
    );
    runs[2].phase = Phase::Terminal;
    assert_eq!(
        Runs::observe(&runs, &[]).unwrap().decision(9),
        Some(Decision::Wait(3))
    );
    runs[3].phase = Phase::RolledBack;
    assert_eq!(
        Runs::observe(&runs, &[]).unwrap().decision(9),
        Some(Decision::Report(4))
    );
    assert_eq!(
        Runs::observe(&runs, &[Work::Lost(1)]).unwrap().decision(9),
        Some(Decision::Reconcile(1))
    );
}

#[test]
fn an_unstarted_or_reverted_continuation_does_not_erase_interrupted_work() {
    let first = run(1, Source::Task(3), Phase::Interrupted);
    for phase in [Phase::CancelledBeforeStart, Phase::RolledBack, Phase::Held] {
        let retry = run(2, Source::Continuation(1), phase);
        let view = Runs::observe(&[first, retry], &[]).unwrap();
        assert_eq!(view.decision(3), Some(Decision::Reconcile(1)));
        assert!(Runs::observe(&[first, retry], &[Work::Awaited(2)]).is_err());
    }
    let second = run(2, Source::Continuation(1), Phase::Interrupted);
    let view = Runs::observe(&[first, second], &[]).unwrap();
    assert_eq!(view.decision(3), Some(Decision::Reconcile(2)));
}

#[test]
fn duplicate_runs_cycles_and_unknown_commands_fail_closed() {
    let root = run(1, Source::Task(3), Phase::Terminal);
    assert!(Runs::observe(&[root, root], &[]).is_err());
    assert!(Runs::observe(&[root], &[Work::Detached(99)]).is_err());
    assert!(Runs::observe(&[run(1, Source::Wake(1), Phase::Terminal)], &[]).is_err());
    assert!(
        Runs::observe(
            &[
                run(1, Source::Wake(2), Phase::Terminal),
                run(2, Source::Continuation(1), Phase::Active)
            ],
            &[]
        )
        .is_err()
    );
}
