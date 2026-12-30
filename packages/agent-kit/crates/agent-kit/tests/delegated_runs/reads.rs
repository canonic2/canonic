use super::{Decision, Phase, Runs, Source, run};
use canonic_agent_kit::dispatch::runs::reads::{Reads, Status};
use std::sync::Arc;

#[test]
fn reading_a_live_delegate_does_not_load_its_final_output() {
    use super::{BTreeSet, Tasks, Work, binding};
    let mut tasks = Tasks::new(binding(), BTreeSet::new());
    let task = tasks.delegate(0, binding(), BTreeSet::new()).unwrap();
    let mut loads = 0;
    let mut read = || {
        loads += 1;
        Ok("final".to_owned())
    };
    for phase in [Phase::Active, Phase::Waiting, Phase::Interrupted] {
        let view = Runs::observe(&[run(4, Source::Task(task), phase)], &[]).unwrap();
        assert!(view.settle(&mut tasks, task, 4, &mut read).is_err());
    }
    let done = [run(4, Source::Task(task), Phase::Terminal)];
    let blocked = Runs::observe(&done, &[Work::Awaited(4)]).unwrap();
    assert!(blocked.settle(&mut tasks, task, 4, &mut read).is_err());
    let ready = Runs::observe(&done, &[]).unwrap();
    ready.settle(&mut tasks, task, 4, &mut read).unwrap();
    assert!(ready.settle(&mut tasks, task, 4, read).is_err());
    assert_eq!(loads, 1);
    let batch = tasks.claim_results(0, 1).unwrap().unwrap();
    assert_eq!(batch.results[0].text, "final");
}

#[test]
fn multiple_waiters_share_a_fresh_projection_but_make_independent_decisions() {
    let mut reads = Reads::default();
    let early = (0..26).map(|_| reads.request()).collect::<Vec<_>>();
    let first = reads.begin().expect("take the first batch");
    let later = reads.request();
    assert!(reads.begin().is_none());
    let mut history = [
        run(1, Source::Task(0), Phase::Terminal),
        run(2, Source::Task(1), Phase::Active),
    ];
    let snapshot = Arc::new(Runs::observe(&history, &[]).expect("runs"));
    let weak = Arc::downgrade(&snapshot);
    std::thread::spawn(move || first.finish(snapshot))
        .join()
        .expect("worker");
    for (i, waiter) in early.iter().enumerate() {
        let Status::Ready(view) = waiter.status() else {
            panic!("missing result")
        };
        assert!(std::ptr::eq(Arc::as_ptr(view), weak.as_ptr()));
        if i % 2 == 0 {
            assert_eq!(view.decision(0), Some(Decision::Report(1)));
        } else {
            assert_eq!(view.decision(1), Some(Decision::Wait(2)));
        }
    }
    assert!(matches!(later.status(), Status::Pending));
    let second = reads.begin().expect("subsequent read");
    drop(early);
    assert!(weak.upgrade().is_none());
    history[1].phase = Phase::Terminal;
    second.finish(Arc::new(Runs::observe(&history, &[]).expect("new runs")));
    let Status::Ready(updated) = later.status() else {
        panic!("fresh result")
    };
    assert_eq!(updated.decision(1), Some(Decision::Report(2)));
    assert!(reads.begin().is_none());
}

#[test]
fn dropping_waits_abandons_queued_reads_and_late_completion_after_shutdown_is_ignored() {
    let mut reads = Reads::<u64>::default();
    drop(reads.request());
    assert!(reads.begin().is_none());
    let abandoned = reads.request();
    let first = reads.begin().expect("active");
    let next = reads.request();
    drop(first);
    assert!(matches!(abandoned.status(), Status::Cancelled));
    assert!(matches!(next.status(), Status::Pending));
    let active = reads.begin().expect("resume");
    let pending = reads.request();
    drop(reads);
    active.finish(1);
    assert!(matches!(next.status(), Status::Cancelled));
    assert!(matches!(pending.status(), Status::Cancelled));
}

#[cfg(feature = "workflow-sqlite")]
#[test]
fn two_connections_observe_different_generations_on_opposite_sides_of_a_close() {
    use super::{binding, roster::item};
    use canonic_agent_kit::dispatch::{
        runs::roster::{
            Kind, OnClose, Roster,
            directory::{Directory, Selection},
        },
        workflow::Store,
    };
    let root = tempfile::tempdir().expect("temporary root");
    let store = Store::new(root.path().canonicalize().expect("private path")).expect("store");
    let mut reader = store.shared().expect("reader");
    let mut writer = store.shared().expect("writer");
    let directory = Directory::new("group").expect("group");
    let mut jobs = Roster::new(binding(), 42).expect("session");
    jobs.track(
        run(1, Source::Task(7), Phase::Terminal),
        item("job", Kind::Command, true),
    )
    .expect("job");
    writer
        .transaction(|db| directory.insert(db, &jobs))
        .expect("save");
    let mut reads = Reads::default();
    let before = (0..26).map(|_| reads.request()).collect::<Vec<_>>();
    let mut queries = 0;
    let mut read = || {
        queries += 1;
        reader.transaction(|db| directory.sessions(db, Selection::Pending))
    };
    let first = reads.begin().expect("first");
    let result = read();
    writer
        .transaction(|db| {
            directory
                .observe(db, &binding(), 42, |_| true)?
                .update(db, |roster| {
                    roster.provider_closed(|_| Ok(OnClose::Finished))
                })
        })
        .expect("close");
    let after = reads.request();
    first.finish(result);
    assert!(
        before
            .iter()
            .all(|waiter| matches!(waiter.status(), Status::Ready(Ok(ids)) if ids.contains(&42)))
    );
    assert!(matches!(after.status(), Status::Pending));
    reads.begin().expect("second").finish(read());
    assert!(matches!(after.status(), Status::Ready(Ok(ids)) if ids.is_empty()));
    assert_eq!(queries, 2);
}
