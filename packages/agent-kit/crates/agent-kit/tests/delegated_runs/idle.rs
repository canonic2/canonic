use super::{Binding, Phase, Run, Source, Tasks, binding, run};
use canonic_agent_kit::dispatch::{
    ParentUpdates,
    runs::roster::{
        Roster,
        release::{Delegation, Delivery, Idle, Loaded, Mode, Owner, Parent, Release, Use},
    },
};
use std::{collections::BTreeSet, time::Duration};

fn loaded(binding: &Binding) -> Loaded<'_> {
    Loaded {
        binding,
        session: 42,
        generation: 3,
        native: "parent",
    }
}

fn view<'a>(tasks: &'a Tasks, open: &'a [Delegation]) -> Parent<'a> {
    Parent {
        task: 0,
        tasks,
        open,
    }
}

fn pending(child: u64) -> Delegation {
    Delegation {
        child,
        origin: 3,
        delivery: Delivery::Pending,
    }
}

#[test]
fn a_parent_stays_loaded_after_the_first_wake_while_a_second_child_runs() {
    let host = binding();
    let live = loaded(&host);
    let runs = [
        run(3, Source::Wake(2), Phase::Terminal),
        run(1, Source::Task(0), Phase::Interrupted),
        run(2, Source::Continuation(1), Phase::Terminal),
    ];
    let roster = Roster::new(host.clone(), 42).unwrap();
    let mut tasks = Tasks::new(host.clone(), BTreeSet::new());
    let first = tasks.delegate(0, binding(), BTreeSet::new()).unwrap();
    let second = tasks.delegate(0, binding(), BTreeSet::new()).unwrap();
    let open = [pending(first), pending(second)];
    let release = |tasks: &Tasks, age: u64| {
        let usage = Idle::ANTIGRAVITY
            .usage(
                live,
                Duration::from_secs(age),
                Use::Idle,
                Some(view(tasks, &open)),
                &runs,
            )
            .expect("idle status");
        roster
            .release(live, live, &runs, Owner::Conversation, usage, Mode::Idle)
            .expect("release")
    };
    assert_eq!(release(&tasks, 1800), Release::Wait);
    tasks.finish(first).unwrap();
    assert_eq!(release(&tasks, 1980), Release::Wait);
    assert_eq!(release(&tasks, 14_399), Release::Wait);
    assert_eq!(release(&tasks, 14_400), Release::Unload("parent"));
    tasks.finish(second).unwrap();
    assert_eq!(release(&tasks, 1799), Release::Wait);
    assert_eq!(release(&tasks, 2700), Release::Unload("parent"));
}

#[test]
fn cancelling_or_disabling_a_child_wake_ends_the_pin() {
    let host = binding();
    let live = loaded(&host);
    let runs = [run(3, Source::Task(0), Phase::Terminal)];
    let mut tasks = Tasks::new(host.clone(), BTreeSet::new());
    let child = tasks
        .delegate_with(0, binding(), BTreeSet::new(), ParentUpdates::ObserveOnly)
        .unwrap();
    let open = [pending(child)];
    assert!(!view(&tasks, &open).will_wake(live, &runs).unwrap());
    tasks.request_updates(0, child).unwrap();
    for delivery in [
        Delivery::Pending,
        Delivery::Claimed,
        Delivery::Acknowledged,
        Delivery::Delivered,
        Delivery::Disposed,
    ] {
        let entries = [Delegation {
            delivery,
            ..open[0]
        }];
        assert_eq!(
            view(&tasks, &entries).will_wake(live, &runs).unwrap(),
            matches!(delivery, Delivery::Pending | Delivery::Claimed)
        );
    }
    assert_eq!(tasks.stop(child).unwrap(), [child]);
    assert!(!view(&tasks, &open).will_wake(live, &runs).unwrap());
    let child = tasks.delegate(0, binding(), BTreeSet::new()).unwrap();
    tasks.stop(0).unwrap();
    assert!(
        !view(&tasks, &[pending(child)])
            .will_wake(live, &runs)
            .unwrap()
    );
}

#[test]
fn stale_origins_never_hold_a_different_parent_or_another_session() {
    let mut host = binding();
    let mut tasks = Tasks::new(host.clone(), BTreeSet::new());
    let child = tasks.delegate(0, binding(), BTreeSet::new()).unwrap();
    let open = [pending(child)];
    let parent = view(&tasks, &open);
    let live = loaded(&host);
    let origin = run(3, Source::Task(0), Phase::Terminal);
    for other in [
        run(1, Source::Task(0), Phase::Terminal),
        run(3, Source::Task(child), Phase::Terminal),
        run(3, Source::Task(0), Phase::RolledBack),
        run(3, Source::Task(0), Phase::CancelledBeforeStart),
        Run {
            session: 43,
            ..origin
        },
    ] {
        assert!(!parent.will_wake(live, &[other]).unwrap());
    }
    assert!(parent.will_wake(live, &[origin, origin]).is_err());
    assert!(
        parent
            .will_wake(live, &[run(3, Source::Wake(2), Phase::Terminal)])
            .is_err()
    );
    host.environment = "foreign".into();
    assert!(parent.will_wake(loaded(&host), &[origin]).is_err());
}

#[test]
fn the_cap_only_releases_an_idle_pin() {
    let host = binding();
    let live = loaded(&host);
    let roster = Roster::new(host.clone(), 42).unwrap();
    let runs = [run(3, Source::Task(0), Phase::Active)];
    let policy = Idle {
        timeout: Duration::from_secs(2),
        max_age: Duration::from_secs(12),
    };
    for external in [Use::Idle, Use::Listening, Use::Attached, Use::Pending] {
        let usage = policy
            .usage(live, Duration::from_secs(12), external, None, &runs)
            .unwrap();
        assert_eq!(usage, external);
        assert_eq!(
            roster
                .release(live, live, &runs, Owner::Conversation, usage, Mode::Idle)
                .unwrap(),
            Release::Wait
        );
    }
    assert_eq!(
        policy
            .usage(live, Duration::from_secs(2), Use::Idle, None, &runs)
            .unwrap(),
        Use::Idle
    );
}
