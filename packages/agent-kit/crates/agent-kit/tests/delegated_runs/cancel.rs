//! Separate the authority to interrupt work from the scheduler's draft IDs.
use super::{BTreeSet, Phase, Runs, Source, Tasks, binding, run};
use canonic_agent_kit::dispatch::{
    Draft, ParentUpdates, Thread,
    queue::{Item, Schedule, routing::Outcome},
};

#[test]
fn refusing_an_observed_descendant_preserves_the_entire_subtree() {
    let mut tasks = Tasks::new(binding(), BTreeSet::new());
    let parent = tasks.delegate(0, binding(), BTreeSet::new()).unwrap();
    let hidden = tasks
        .delegate_with(
            parent,
            binding(),
            BTreeSet::new(),
            ParentUpdates::ObserveOnly,
        )
        .unwrap();
    let leaf = tasks.delegate(hidden, binding(), BTreeSet::new()).unwrap();
    let sibling = tasks.delegate(parent, binding(), BTreeSet::new()).unwrap();
    let mut checked = Vec::new();
    assert!(
        tasks
            .stop_with(parent, |id, _| {
                checked.push(id);
                id != leaf
            })
            .is_err()
    );
    assert_eq!(checked, [parent, sibling, hidden, leaf]);
    for id in checked {
        assert!(!tasks.get(id).unwrap().stopping());
    }
    assert_eq!(tasks.get(hidden).unwrap().recipient(), None);
    assert_eq!(tasks.get(leaf).unwrap().recipient(), Some(hidden));
    assert_eq!(
        tasks
            .stop_with(parent, |_, task| task.binding == binding())
            .unwrap(),
        [leaf, hidden, sibling, parent]
    );
    assert_eq!(
        tasks
            .stop_with(parent, |_, _| panic!("already stopped"))
            .unwrap(),
        Vec::<u64>::new()
    );
    assert!(!tasks.get(0).unwrap().stopping());
}

#[test]
fn cancel_one_task_and_its_held_wake_without_removing_a_shared_session_follow_up() {
    let mut queue = Schedule::default();
    let held = queue.enqueue(1).unwrap();
    let sibling = queue.enqueue(1).unwrap();
    queue.pause();
    let queued = queue.enqueue(1).unwrap();
    let ready = queue.enqueue(1).unwrap();
    let history = [
        run(30, Source::Wake(22), Phase::Held),
        run(22, Source::Continuation(21), Phase::Waiting),
        run(21, Source::Task(3), Phase::Interrupted),
        run(25, Source::Task(9), Phase::Active),
        run(29, Source::Task(3), Phase::Queued),
        run(36, Source::Task(9), Phase::Queued),
        run(37, Source::Task(9), Phase::Held),
        run(26, Source::Task(3), Phase::CancelledBeforeStart),
    ];
    let view = Runs::observe(&history, &[]).unwrap();
    assert_eq!(view.cancellable(3), [history[1], history[4], history[0]]);
    assert_eq!(view.cancellable(9), [history[3], history[5], history[6]]);
    let ids: Vec<_> = view
        .cancellable(3)
        .iter()
        .filter_map(|r| match r.ordinal {
            29 => Some(queued),
            30 => Some(held),
            _ => None,
        })
        .collect();
    let removed = queue.remove_many(&ids).unwrap();
    assert_eq!(
        removed.iter().map(|i| i.id()).collect::<Vec<_>>(),
        [held, queued]
    );
    assert_eq!(
        queue
            .items()
            .map(|i| (i.id(), i.held()))
            .collect::<Vec<_>>(),
        [(sibling, true), (ready, false)]
    );
    assert!(view.in_use(42));
}

#[test]
fn cancellation_cannot_partially_drop_drafts_during_a_steer() {
    let draft = || Draft {
        text: "check".into(),
        attachments: vec![],
    };
    let mut thread = Thread::<()>::default();
    thread.queue().push_back(draft());
    let turn = thread.begin(binding(), false).unwrap().id;
    let mut queue = Schedule::default();
    let first = queue.enqueue(1).unwrap();
    let offered = queue.enqueue(1).unwrap();
    let (receipt, _) = queue
        .offer_steer(&thread, turn, offered, |_| Ok((binding(), draft())))
        .unwrap();
    for invalid in [[first, first], [first, 99], [first, offered]] {
        assert!(queue.remove_many(&invalid).is_err());
        assert_eq!(
            queue.items().map(Item::id).collect::<Vec<_>>(),
            [first, offered]
        );
    }
    queue.settle_steer(receipt, Outcome::Declined).unwrap();
    assert_eq!(queue.remove_many(&[first, offered]).unwrap().len(), 2);
    assert_eq!(queue.items().len(), 0);
}
