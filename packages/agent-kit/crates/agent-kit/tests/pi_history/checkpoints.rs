//! A host checkpoint tracks user turns separately from native entry order.
use super::{Client, Limits, Log, Value, json, message, update};
use canonic_agent_kit::pi::{
    history::checkpoints::{Keep, Reference, Turn},
    sessions::Choice,
};

fn user(id: &str, parent: Option<&str>, time: i64) -> Value {
    let mut item = message(id, parent, "user");
    item["timestamp"] = json!(time.to_string());
    item
}

fn tree() -> Value {
    json!({"entries":[
        user("inherited",None,1),
        user("target",Some("inherited"),8),
        user("steer",Some("target"),12),
        message("answer",Some("steer"),"assistant"),
        {"id":"label","type":"label","parentId":"answer"},
        user("outside",Some("answer"),14),
        user("wake",Some("label"),15),
        user("pending",Some("wake"),20)
    ],"leafId":"pending"})
}

fn load(data: &Value) -> Log {
    let mut client = Client::default();
    let mut log = Log::new(&client, "s", Limits::default()).expect("empty log");
    update(&mut log, &mut client, None, data, "s").expect("session listing");
    log
}

fn millis(value: &str) -> Option<i64> {
    value.parse().ok()
}

fn turn(ordinal: u64, reference: Reference<'_>) -> Turn<'_> {
    Turn {
        ordinal,
        reference,
        file: None,
        started: Some(8),
        completed: Some(15),
    }
}

#[test]
fn selects_the_first_discarded_turn_on_this_session_and_requires_the_reviewed_choice() {
    let log = load(&tree());
    let branch = log.branch(|_| None).unwrap();
    let retained = turn(1, Reference::Entry("target"));
    let other = Turn {
        file: Some("elsewhere"),
        ..turn(2, Reference::Entry("outside"))
    };
    let empty = turn(3, Reference::Absent);
    let first = turn(4, Reference::Entry("wake"));
    let last = turn(5, Reference::Entry("pending"));
    let cut = branch
        .select(Keep::Through(1), &[last, other, first, empty, retained])
        .unwrap();
    assert_eq!(cut.before(), Some("wake"));
    assert_eq!(cut.head(), Some("label"));
    assert!(cut.choice(&[]).is_err());
    let selected = cut
        .choice(&[Choice {
            entry: "wake".into(),
            text: "review me".into(),
        }])
        .unwrap()
        .unwrap();
    assert_eq!(selected.text, "review me");
    assert!(
        branch
            .select(Keep::Through(1), &[retained, other, empty])
            .unwrap()
            .before()
            .is_none()
    );
    for turns in [
        vec![retained, retained],
        vec![other],
        vec![retained, turn(2, Reference::Entry("inherited"))],
        vec![retained, turn(2, Reference::Entry("outside"))],
        vec![retained, turn(2, Reference::Entry("answer"))],
    ] {
        assert!(branch.select(Keep::Through(1), &turns).is_err());
    }
}

#[test]
fn missing_native_reference_uses_the_first_user_in_the_inclusive_window() {
    let log = load(&tree());
    let branch = log.branch(millis).unwrap();
    let retained = turn(1, Reference::Entry("target"));
    let pending = Turn {
        started: Some(20),
        completed: None,
        ..turn(2, Reference::Uncaptured)
    };
    let cut = branch
        .select(Keep::Through(1), &[retained, pending])
        .unwrap();
    assert_eq!(cut.before(), Some("wake"));
    let initial = branch
        .select(Keep::Inherited { created: 8 }, &[pending])
        .unwrap();
    assert_eq!(initial.before(), Some("target"));
    let missing = Turn {
        started: None,
        ..pending
    };
    assert!(
        branch
            .select(Keep::Through(1), &[retained, missing])
            .is_err()
    );
    let mut data = tree();
    data["entries"][7]["timestamp"] = Value::Null;
    let partial = load(&data);
    assert!(
        partial
            .branch(millis)
            .unwrap()
            .select(Keep::Through(1), &[retained, pending])
            .is_err()
    );
}

#[test]
fn ignores_new_label_ids_but_compares_the_complete_retained_path() {
    let source = load(&tree());
    let branch = source.branch(millis).unwrap();
    let cut = branch.retained("target", Some(15)).unwrap();
    assert_eq!(cut.head(), Some("label"));
    assert_eq!(cut.before(), Some("wake"));
    assert!(branch.retained("target", None).is_err());
    assert!(branch.retained("outside", Some(15)).is_err());
    assert!(!cut.matches(&branch));
    let mut data = tree();
    data["entries"].as_array_mut().unwrap().truncate(5);
    data["entries"][4]["id"] = json!("new-label");
    data["leafId"] = json!("new-label");
    let target = load(&data);
    assert!(cut.matches(&target.branch(millis).unwrap()));
    data["entries"][3]["parentId"] = json!("target");
    let changed = load(&data);
    assert!(!cut.matches(&changed.branch(millis).unwrap()));
}

#[test]
fn an_image_only_entry_still_bounds_a_turn_without_becoming_replay_text() {
    let mut data = tree();
    data["entries"][6]["message"]["content"] = json!([{"type":"image","data":"opaque"}]);
    let log = load(&data);
    assert!(!super::texts(&log).iter().any(|entry| entry == "wake"));
    let branch = log.branch(millis).unwrap();
    assert_eq!(
        branch.retained("target", Some(15)).unwrap().before(),
        Some("wake")
    );
}
