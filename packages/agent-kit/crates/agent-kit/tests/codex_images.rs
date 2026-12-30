use canonic_agent_kit::{
    codex::threads::images::{Change, Images},
    usage::Outcome,
};
use serde_json::{Value, json};

fn image(id: &str, status: &str) -> Value {
    let method = if status == "inProgress" {
        "item/started"
    } else {
        "item/completed"
    };
    json!({"method":method,"params":{"threadId":"session","turnId":"turn",
        "item":{"type":"imageGeneration","id":id,"status":status,
        "revisedPrompt":"private","result":"private","savedPath":"private.png"}}})
}

fn terminal(status: &str) -> Value {
    json!({"method":"turn/completed","params":{"threadId":"session","turn":{"id":"turn","status":status}}})
}

fn change(key: &str, outcome: Outcome) -> Change {
    Change::Item {
        id: key.to_owned(),
        outcome,
    }
}

fn closed() -> Value {
    json!({"method":"thread/closed","params":{"threadId":"session"}})
}

#[test]
fn closure_cancels_only_unfinished_images_before_reporting_no_background_work() {
    let mut work = Images::new("session", "turn", 3).unwrap();
    assert_eq!(
        work.receive(&image("one", "inProgress")).unwrap(),
        [change("one", Outcome::Incomplete), Change::Pending(true),]
    );
    assert_eq!(
        work.receive(&image("one", "completed")).unwrap(),
        [change("one", Outcome::Completed)]
    );
    work.receive(&image("two", "inProgress")).unwrap();
    work.receive(&image("three", "inProgress")).unwrap();
    work.receive(&terminal("completed")).unwrap();
    assert_eq!(work.projected("one").unwrap(), []);
    let closing = work.receive(&closed()).unwrap();
    assert_eq!(closing.last(), Some(&Change::Pending(false)));
    assert_eq!(closing.len(), 3);
    assert!(closing.contains(&change("two", Outcome::Cancelled)));
    assert!(closing.contains(&change("three", Outcome::Cancelled)));
    assert!(!work.pending());
    assert_eq!(work.receive(&image("two", "completed")).unwrap(), []);
    assert_eq!(work.receive(&closed()).unwrap(), []);
    assert_eq!(work.outcome("one"), Some(Outcome::Completed));
    assert_eq!(work.outcome("two"), Some(Outcome::Cancelled));
}

#[test]
fn detached_images_wait_for_the_last_host_projection_even_after_close() {
    let mut work = Images::new("session", "turn", 2).unwrap();
    for id in ["first", "second"] {
        work.receive(&image(id, "inProgress")).unwrap();
    }
    work.receive(&terminal("completed")).unwrap();
    assert_eq!(work.receive(&image("late", "inProgress")).unwrap(), []);
    for id in ["second", "first"] {
        let changes = work.receive(&image(id, "completed")).unwrap();
        assert_eq!(changes, [change(id, Outcome::Completed)]);
        assert!(work.needs_projection(id));
        assert!(!format!("{changes:?}").contains("private"));
    }
    assert_eq!(work.projected("first").unwrap(), []);
    assert!(work.projected("first").is_err());
    assert_eq!(work.receive(&closed()).unwrap(), []);
    assert!(work.pending());
    assert_eq!(work.projected("second").unwrap(), [Change::Pending(false)]);
    assert!(!work.pending());
}

#[test]
fn foreign_notifications_invalid_results_and_capacity_do_not_lose_the_open_item() {
    let mut work = Images::new("session", "turn", 1).unwrap();
    work.receive(&image("one", "inProgress")).unwrap();
    assert!(work.receive(&image("two", "inProgress")).is_err());
    assert!(work.receive(&image("one", "unknown")).is_err());
    assert!(work.projected("one").is_err());
    let mut other = closed();
    other["params"]["threadId"] = json!("elsewhere");
    assert_eq!(work.receive(&other).unwrap(), []);
    let mut old = terminal("failed");
    old["params"]["turn"]["id"] = json!("previous");
    assert_eq!(work.receive(&old).unwrap(), []);
    assert!(work.pending());
    assert_eq!(
        work.receive(&terminal("interrupted")).unwrap(),
        [change("one", Outcome::Cancelled), Change::Pending(false),]
    );
    assert_eq!(work.receive(&image("one", "completed")).unwrap(), []);
}

#[test]
fn explicit_failure_overrides_a_saved_path_and_cancelled_items_never_reopen() {
    let mut work = Images::new("session", "turn", 2).unwrap();
    let mut failed = image("one", "completed");
    failed["params"]["item"]["failure"] = json!("private fault");
    assert_eq!(
        work.receive(&failed).unwrap(),
        [change("one", Outcome::Failed)]
    );
    assert!(work.projected("one").is_err());
    assert_eq!(
        work.receive(&image("two", "cancelled")).unwrap(),
        [change("two", Outcome::Cancelled)]
    );
    assert_eq!(work.receive(&image("two", "completed")).unwrap(), []);
    assert!(!work.pending());
}
