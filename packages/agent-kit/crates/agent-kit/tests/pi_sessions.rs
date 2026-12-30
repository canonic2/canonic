//! Native Pi session changes need the intended source and a verified result.
#![cfg(feature = "relay")]
use canonic_agent_kit::pi::{
    Client, Progress,
    sessions::{Action, Choice, Identity, Outcome, Transition, choices},
};
use serde_json::{Value, json};

fn identity(session: &str) -> Identity {
    Identity {
        session: session.into(),
        file: None,
    }
}

fn state(session: &str) -> Value {
    json!({"sessionId":session,"isStreaming":false,"isCompacting":false,"pendingMessageCount":0})
}

fn reply(request: &Value, data: &Value) -> Value {
    json!({"id":request["id"],"type":"response","command":request["type"],"success":true,"data":data})
}

fn next(change: &mut Transition<'_>, request: &Value, data: &Value, expected: &str) -> Value {
    let Progress::Send(frame) = change
        .receive(reply(request, data))
        .expect("change response")
    else {
        panic!("expected command")
    };
    assert_eq!(frame["type"], expected);
    frame
}

fn fork() -> Action {
    Action::Fork(Choice {
        entry: "question".to_owned(),
        text: "private draft".to_owned(),
    })
}

#[test]
fn fork_uses_the_exact_user_choice_and_returns_a_draft_only_after_confirmation() {
    let messages = json!({"messages":[{"entryId":"question","text":"private draft"}]});
    let selected = choices(&messages).unwrap().remove(0);
    let mut client = Client::default();
    let (mut change, first) =
        Transition::begin(&mut client, identity("a"), Action::Fork(selected)).unwrap();
    let list = next(&mut change, &first, &state("a"), "get_fork_messages");
    assert!(!change.uncertain());
    let submit = next(&mut change, &list, &messages, "fork");
    assert!(change.uncertain());
    assert_eq!(submit["entryId"], "question");
    assert!(submit.get("text").is_none());
    let receipt = json!({"cancelled":false,"text":"private draft"});
    let verify = next(&mut change, &submit, &receipt, "get_state");
    assert!(change.uncertain());
    assert!(matches!(
        change.receive(reply(&verify, &state("b"))),
        Ok(Progress::Ready)
    ));
    assert!(!change.uncertain());
    let Outcome::Changed {
        identity: target,
        draft: Some(draft),
    } = change.finish().unwrap()
    else {
        panic!("missing draft")
    };
    assert_eq!(target.session, "b");
    assert_eq!(draft.text, "private draft");
    assert_eq!(draft.attachments, [] as [Value; 0]);
    assert!(client.idle());
}

#[test]
fn stale_user_messages_and_a_moved_leaf_fail_before_the_first_mutation() {
    let mut client = Client::default();
    for data in [
        json!({"messages":[]}),
        json!({"messages":[{"entryId":"question","text":"different"}]}),
        json!({"messages":[{"entryId":"question","text":"private draft"},{"entryId":"question","text":"copy"}]}),
    ] {
        let (mut change, first) = Transition::begin(&mut client, identity("a"), fork()).unwrap();
        let list = next(&mut change, &first, &state("a"), "get_fork_messages");
        assert!(change.receive(reply(&list, &data)).is_err());
        assert!(!change.uncertain());
        assert!(change.finish().is_err());
    }
    let (mut change, first) = Transition::begin(
        &mut client,
        identity("a"),
        Action::Clone {
            leaf: "tail".into(),
        },
    )
    .unwrap();
    let read = next(&mut change, &first, &state("a"), "get_entries");
    assert_eq!(read["since"], "tail");
    let moved = json!({"entries":[],"leafId":"later"});
    assert!(change.receive(reply(&read, &moved)).is_err());
    assert!(!change.uncertain());
}

#[test]
fn a_cancelled_operation_must_leave_the_original_session_intact() {
    let mut client = Client::default();
    for actual in ["a", "other"] {
        let (mut change, first) =
            Transition::begin(&mut client, identity("a"), Action::Fresh).unwrap();
        let create = next(&mut change, &first, &state("a"), "new_session");
        let check = next(
            &mut change,
            &create,
            &json!({"cancelled":true}),
            "get_state",
        );
        let result = change.receive(reply(&check, &state(actual)));
        if actual == "a" {
            assert!(matches!(result, Ok(Progress::Ready)));
            assert!(matches!(change.finish(), Ok(Outcome::Cancelled)));
        } else {
            assert!(result.is_err());
            assert!(change.uncertain());
            assert!(change.finish().is_err());
        }
    }
}

#[test]
fn resume_checks_both_target_file_and_session_and_never_repeats_a_refused_change() {
    let mut client = Client::default();
    let mut target = identity("dest");
    target.file = Some("relative.jsonl".into());
    assert!(
        Transition::begin(&mut client, identity("src"), Action::Resume(target.clone())).is_err()
    );
    let dir = tempfile::tempdir().unwrap();
    let path = dir
        .path()
        .join("approved.jsonl")
        .to_str()
        .unwrap()
        .to_owned();
    target.file = Some(path.clone());
    let (mut change, first) =
        Transition::begin(&mut client, identity("src"), Action::Resume(target.clone())).unwrap();
    assert!(change.receive(reply(&first, &state("foreign"))).is_err());
    assert!(!change.uncertain());
    for (id, file, ok) in [
        ("dest", path.as_str(), true),
        ("dest", "other", false),
        ("wrong", path.as_str(), false),
    ] {
        let (mut change, first) =
            Transition::begin(&mut client, identity("src"), Action::Resume(target.clone()))
                .unwrap();
        let switch = next(&mut change, &first, &state("src"), "switch_session");
        assert_eq!(switch["sessionPath"], path);
        let check = next(
            &mut change,
            &switch,
            &json!({"cancelled":false}),
            "get_state",
        );
        let mut effective = state(id);
        effective["sessionFile"] = json!(file);
        let result = change.receive(reply(&check, &effective));
        assert_eq!(result.is_ok(), ok);
        assert_eq!(change.finish().is_ok(), ok);
    }
    let (mut change, first) =
        Transition::begin(&mut client, identity("src"), Action::Resume(target)).unwrap();
    let switch = next(&mut change, &first, &state("src"), "switch_session");
    let mut failed = reply(&switch, &Value::Null);
    failed["success"] = json!(false);
    assert!(change.receive(failed.clone()).is_err());
    assert!(change.uncertain());
    assert!(change.receive(failed).is_err());
    assert!(change.finish().is_err());
}
