//! A fork reply alone cannot establish the new history or its ownership.
use super::{
    Client, Limits, Log, Progress, Value, first, json, message, reply, request, state, texts,
};
use canonic_agent_kit::pi::{
    history::checkpoints::{Cut, Keep, Reference, Turn},
    sessions::{Choice, Outcome, Rollback},
};

fn listing() -> Value {
    let mut data = first();
    data["entries"]
        .as_array_mut()
        .expect("entry list")
        .push(message("later", Some("reply"), "user"));
    data["leafId"] = json!("later");
    data
}
fn saved(id: &str) -> Value {
    let mut data = state(id);
    data["sessionFile"] = json!(format!("{id}.jsonl"));
    data
}
fn history(client: &mut Client) -> Log {
    let mut log = Log::new(client, "s", Limits::default()).expect("test session");
    {
        let (mut read, first) = log.refresh(client).expect("initial history request");
        let entries = request(&mut read, &first, &saved("s"));
        let check = request(&mut read, &entries, &listing());
        assert!(matches!(
            read.receive(reply(&check, &saved("s"))),
            Ok(Progress::Ready)
        ));
    }
    log
}
fn turn(ordinal: u64, id: &str) -> Turn<'_> {
    Turn {
        ordinal,
        file: Some("s.jsonl"),
        reference: Reference::Entry(id),
        started: None,
        completed: None,
    }
}
fn menu() -> [Choice; 1] {
    [Choice {
        entry: "later".into(),
        text: "draft".into(),
    }]
}

fn next(op: &mut Rollback<'_>, frame: &Value, data: &Value, expected: &str) -> Value {
    let Progress::Send(next) = op.receive(reply(frame, data)).expect("rollback reply") else {
        panic!("expected command")
    };
    assert_eq!(next["type"], expected);
    next
}

fn submit<'a>(client: &'a mut Client, cut: &'a Cut<'a>) -> (Rollback<'a>, Value) {
    let (mut op, initial) =
        Rollback::begin(client, cut, &menu(), Limits::default()).expect("reviewed cut");
    let list = next(&mut op, &initial, &saved("s"), "get_entries");
    let state = next(&mut op, &list, &listing(), "get_state");
    let choices = next(&mut op, &state, &saved("s"), "get_fork_messages");
    assert!(!op.uncertain());
    let fork = next(
        &mut op,
        &choices,
        &json!({"messages":[{"entryId":"later","text":"draft"}]}),
        "fork",
    );
    assert_eq!(fork["entryId"], "later");
    assert!(op.uncertain());
    (op, fork)
}

fn inspect(op: &mut Rollback<'_>, fork: &Value, cancelled: bool) -> Value {
    let state = next(
        op,
        fork,
        &json!({"cancelled":cancelled,"text":"draft"}),
        "get_state",
    );
    next(
        op,
        &state,
        &saved(if cancelled { "s" } else { "child" }),
        "get_entries",
    )
}

#[test]
fn rollback_binds_the_checked_cut_to_its_process_and_refuses_moved_history() {
    let mut client = Client::default();
    let log = history(&mut client);
    let branch = log.branch(|_| None).unwrap();
    let cut = branch
        .select(Keep::Through(1), &[turn(1, "initial"), turn(2, "later")])
        .unwrap();
    assert!(Rollback::begin(&mut Client::default(), &cut, &menu(), Limits::default()).is_err());
    assert!(Rollback::begin(&mut client, &cut, &[], Limits::default()).is_err());
    let all = branch.select(Keep::All, &[]).unwrap();
    assert!(Rollback::begin(&mut client, &all, &menu(), Limits::default()).is_err());
    let (mut op, initial) = Rollback::begin(&mut client, &cut, &menu(), Limits::default()).unwrap();
    let read = next(&mut op, &initial, &saved("s"), "get_entries");
    let mut moved = listing();
    moved["leafId"] = json!("reply");
    assert!(op.receive(reply(&read, &moved)).is_err());
    assert!(!op.uncertain());
    assert!(op.finish(|_, _| true).is_err());
}

#[test]
fn readback_and_host_ownership_are_both_required_after_a_successful_fork() {
    let mut client = Client::default();
    let log = history(&mut client);
    let branch = log.branch(|_| None).unwrap();
    let cut = branch
        .select(Keep::Through(1), &[turn(1, "initial"), turn(2, "later")])
        .unwrap();
    for owns in [false, true] {
        let (mut op, fork) = submit(&mut client, &cut);
        let read = inspect(&mut op, &fork, false);
        let check = next(&mut op, &read, &first(), "get_state");
        assert!(matches!(
            op.receive(reply(&check, &saved("child"))),
            Ok(Progress::Ready)
        ));
        let result = op.finish(|source, target| {
            assert_eq!(source.session, "s");
            assert_eq!(target.session, "child");
            owns
        });
        if owns {
            let (
                Outcome::Changed {
                    draft: Some(draft), ..
                },
                updated,
            ) = result.unwrap()
            else {
                panic!("missing fork")
            };
            assert_eq!(draft.text, "draft");
            assert_eq!(updated.leaf(), Some("reply"));
            assert_eq!(texts(&updated), ["initial", "reply"]);
        } else {
            assert!(result.is_err());
        }
        assert_eq!(texts(&log), ["initial", "reply", "later"]);
    }
}

#[test]
fn cancellation_requires_the_original_active_branch() {
    let mut client = Client::default();
    let log = history(&mut client);
    let branch = log.branch(|_| None).unwrap();
    let cut = branch
        .select(Keep::Through(1), &[turn(1, "initial"), turn(2, "later")])
        .unwrap();
    for unchanged in [false, true] {
        let (mut op, fork) = submit(&mut client, &cut);
        let read = inspect(&mut op, &fork, true);
        if unchanged {
            let check = next(&mut op, &read, &listing(), "get_state");
            assert!(matches!(
                op.receive(reply(&check, &saved("s"))),
                Ok(Progress::Ready)
            ));
            let (outcome, recovered) = op.finish(|a, b| a == b).unwrap();
            assert!(matches!(outcome, Outcome::Cancelled));
            assert_eq!(recovered.leaf(), Some("later"));
        } else {
            assert!(op.receive(reply(&read, &first())).is_err());
            assert!(op.uncertain());
            assert!(op.finish(|_, _| true).is_err());
        }
    }
}

#[test]
fn competing_activity_invalidates_a_mutation_even_when_the_fork_replied() {
    for frame in [
        json!({"type":"turn_start"}),
        json!({"type":"agent_start"}),
        json!({"type":"agent_settled","aborted":false}),
        json!({"type":"auto_compaction_start"}),
    ] {
        let mut client = Client::default();
        let log = history(&mut client);
        let branch = log.branch(|_| None).unwrap();
        let cut = branch
            .select(Keep::Through(1), &[turn(1, "initial"), turn(2, "later")])
            .unwrap();
        let (mut op, fork) = submit(&mut client, &cut);
        let read = inspect(&mut op, &fork, false);
        assert!(op.receive(frame).is_err());
        assert!(op.uncertain());
        assert!(op.receive(reply(&read, &first())).is_err());
        assert!(op.finish(|_, _| true).is_err());
    }
}

#[test]
fn wrong_destination_path_changed_roles_and_extra_entries_cannot_be_adopted() {
    let mut client = Client::default();
    let log = history(&mut client);
    let branch = log.branch(|_| None).unwrap();
    let cut = branch
        .select(Keep::Through(1), &[turn(1, "initial"), turn(2, "later")])
        .unwrap();
    let mut changed = first();
    changed["entries"][0]["message"]["role"] = json!("assistant");
    for bad in [listing(), changed] {
        let (mut op, fork) = submit(&mut client, &cut);
        let read = inspect(&mut op, &fork, false);
        assert!(op.receive(reply(&read, &bad)).is_err());
        assert!(op.uncertain());
    }
    let (mut op, fork) = submit(&mut client, &cut);
    let read = inspect(&mut op, &fork, false);
    let check = next(&mut op, &read, &first(), "get_state");
    let mut wrong = saved("child");
    wrong["sessionFile"] = json!("foreign.jsonl");
    assert!(op.receive(reply(&check, &wrong)).is_err());
    assert!(op.finish(|_, _| panic!("unverified adoption")).is_err());
}
