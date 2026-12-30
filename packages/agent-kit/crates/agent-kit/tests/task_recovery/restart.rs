use super::{binding, reopen, setup, tree};
use canonic_agent_kit::dispatch::{
    Recovery,
    runs::{
        Phase, Run, Runs, Source, Work,
        restart::{Admission, Hold, Request, Review, Secret, Status, Thread, Turn, Turns},
        roster::Prompt,
    },
};

fn review(turns: &Turns, attempt: [u8; 16]) -> Review<'_> {
    Review {
        source: Run {
            ordinal: 3,
            session: 46,
            source: Source::Task(0),
            phase: Phase::Interrupted,
        },
        attempt,
        completed_at: Some(30),
        thread: Thread::Open,
        turns,
        requests: &[],
        secrets: &[],
    }
}

fn turn(id: u64, status: Status) -> Turn {
    Turn {
        attempt: [1; 16],
        id,
        ordinal: id,
        status,
    }
}

#[test]
fn thread_state_holds_the_original_claim_until_a_reviewed_wake() {
    let (_root, path, mut store) = setup();
    let original = store.update(|t| t.begin_turn(0)).unwrap();
    let receipts = Turns::observe(binding("parent"), 46, &[]).unwrap();
    let mut check = review(&receipts, original.key());
    let runs = Runs::observe(&[check.source], &[]).unwrap();
    for (thread, expected) in [
        (Thread::Archived, Hold::Archived),
        (Thread::Deleted, Hold::Deleted),
        (Thread::Settled, Hold::Settled),
        (Thread::SnoozedUntil(40), Hold::SnoozedUntil(40)),
    ] {
        check.thread = thread;
        assert_eq!(check.hold(39).unwrap(), Some(expected));
    }
    check.thread = Thread::SnoozedUntil(40);
    assert!(matches!(
        store.update(|t| check.resume(&runs, t, 0, 39, 3)).unwrap(),
        Admission::Held(Hold::SnoozedUntil(40))
    ));
    let mut other = reopen(&path);
    let retained = other.tasks().get(0).unwrap().turn().unwrap();
    assert_eq!(retained.key(), original.key());
    assert_eq!(retained.retries(), 0);
    let Admission::Claimed(claim) = store.update(|t| check.resume(&runs, t, 0, 40, 3)).unwrap()
    else {
        panic!("snooze ended")
    };
    assert_ne!(claim.key(), retained.key());
    assert_eq!(claim.retries(), 1);
    assert!(other.update(|t| check.resume(&runs, t, 0, 40, 3)).is_err());
    assert!(store.update(|t| check.resume(&runs, t, 0, 40, 3)).is_err());
    let stored = reopen(&path).tasks().get(0).unwrap().turn().unwrap();
    assert_eq!(stored.key(), claim.key());
}

#[test]
fn only_the_latest_native_turn_of_the_source_attempt_can_end_it() {
    let other = Turn {
        attempt: [2; 16],
        ..turn(4, Status::Completed)
    };
    for (status, expected) in [
        (Status::Completed, Some(Hold::ProviderEnded)),
        (Status::Failed, Some(Hold::ProviderEnded)),
        (Status::Interrupted, Some(Hold::ProviderEnded)),
        (Status::Running, Some(Hold::Running)),
        (Status::Uncertain, Some(Hold::Uncertain)),
        (Status::Cancelled, None),
        (Status::Dropped, None),
    ] {
        let turns = [other, turn(3, status), turn(1, Status::Completed)];
        let receipts = Turns::observe(binding("parent"), 46, &turns).unwrap();
        let mut check = review(&receipts, [1; 16]);
        assert_eq!(check.hold(50).unwrap(), expected);
        assert_eq!(receipts.notice(&[check.attempt]), Prompt::Delivered);
        check.source.phase = Phase::Terminal;
        let lost_work = check.hold(50).unwrap();
        match status {
            Status::Running | Status::Uncertain => assert_eq!(lost_work, expected),
            _ => assert_eq!(lost_work, None),
        }
    }
    let first = turn(1, Status::Cancelled);
    for conflict in [first, Turn { id: 2, ..first }] {
        let turns = [first, conflict];
        assert!(Turns::observe(binding("parent"), 46, &turns).is_err());
    }
}

#[test]
fn only_a_completed_offer_settles_notices_across_steering() {
    let dropped = turn(1, Status::Dropped);
    let completed = Turn {
        attempt: [2; 16],
        ..turn(2, Status::Completed)
    };
    let current = Turn {
        attempt: [3; 16],
        ..turn(3, Status::Running)
    };
    let receipts = Turns::observe(binding("parent"), 46, &[completed, dropped, current]).unwrap();
    assert_eq!(receipts.notice(&[]), Prompt::Unsent);
    assert_eq!(receipts.notice(&[dropped.attempt]), Prompt::Unsent);
    assert_eq!(receipts.notice(&[[4; 16]]), Prompt::Uncertain);
    assert_eq!(
        receipts.notice(&[dropped.attempt, current.attempt]),
        Prompt::Uncertain
    );
    assert_eq!(
        receipts.notice(&[current.attempt, completed.attempt]),
        Prompt::Delivered
    );
    let mut check = review(&receipts, current.attempt);
    check.source.session += 1;
    assert!(check.hold(50).is_err());
}

#[test]
fn human_waits_survive_disconnect_only_for_the_matching_receipts() {
    let turns = [turn(7, Status::Cancelled), turn(6, Status::Completed)];
    let receipts = Turns::observe(binding("parent"), 46, &turns).unwrap();
    let mut check = review(&receipts, [1; 16]);
    check.requests = &[Request::Pending];
    assert_eq!(check.hold(u64::MAX).unwrap(), Some(Hold::Request));
    check.requests = &[Request::Lost { turn: 7 }];
    assert_eq!(check.hold(u64::MAX).unwrap(), Some(Hold::Request));
    check.requests = &[
        Request::Lost { turn: 6 },
        Request::AuthRefresh,
        Request::DynamicTool,
        Request::Message,
    ];
    check.secrets = &[
        Secret::Pending { run: 2 },
        Secret::Cancelled { run: 3, at: 29 },
        Secret::Cancelled { run: 2, at: 30 },
    ];
    assert_eq!(check.hold(50).unwrap(), None);
    check.secrets = &[Secret::Pending { run: 3 }];
    assert_eq!(check.hold(u64::MAX).unwrap(), Some(Hold::Secret));
    check.secrets = &[Secret::Cancelled { run: 3, at: 30 }];
    assert_eq!(check.hold(50).unwrap(), Some(Hold::Secret));
    check.completed_at = None;
    assert_eq!(check.hold(50).unwrap(), None);
}

#[test]
fn lost_work_requires_an_authorized_source_and_never_clears_a_durable_wait() {
    let mut tasks = tree();
    let attempt = tasks.begin_turn(0).unwrap();
    let turns = [Turn {
        attempt: attempt.key(),
        ..turn(1, Status::Completed)
    }];
    let receipts = Turns::observe(binding("parent"), 46, &turns).unwrap();
    let mut check = review(&receipts, attempt.key());
    check.source.phase = Phase::Terminal;
    let source = check.source;
    let lost = [Work::Lost(source.ordinal)];
    let runs = Runs::observe(&[source], &lost).unwrap();
    let other = Turns::observe(binding("other"), 46, &turns).unwrap();
    check.turns = &other;
    assert!(check.resume(&runs, &mut tasks, 0, 50, 2).is_err());
    check.turns = &receipts;
    check.source.session += 1;
    assert!(check.resume(&runs, &mut tasks, 0, 50, 2).is_err());
    check.source = source;
    let settled = Runs::observe(&[source], &[]).unwrap();
    assert!(check.resume(&settled, &mut tasks, 0, 50, 2).is_err());
    let queued = Run {
        phase: Phase::Queued,
        ordinal: 4,
        ..source
    };
    let busy = Runs::observe(&[source, queued], &lost).unwrap();
    assert!(check.resume(&busy, &mut tasks, 0, 50, 2).is_err());
    assert!(matches!(
        check.resume(&runs, &mut tasks, 0, 50, 0).unwrap(),
        Admission::Held(Hold::WaitingForInput)
    ));
    let wait = tasks.get(0).unwrap().turn().unwrap();
    assert!(wait.waiting());
    check.attempt = wait.key();
    assert!(matches!(
        check.resume(&runs, &mut tasks, 0, 51, 2).unwrap(),
        Admission::Held(Hold::WaitingForInput)
    ));
    let input = tasks.recover_turn(0, wait, Recovery::Input).unwrap();
    assert!(!input.waiting());
}
