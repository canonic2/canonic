//! Editing a task is independent of its run and connection lifecycle.
#![cfg(feature = "relay")]

use canonic_agent_kit::{
    Error,
    dispatch::{
        t3::schedule::{Delivery, Draft, Field, OnceTime, Status},
        workflow::schedule::Interval,
    },
};
use serde_json::{Value, json};

fn task() -> Value {
    json!({
        "id":"review", "projectId":"acme", "enabled":true,
        "title":"Release", "prompt":"Summarize the release",
        "workspaceStrategy":"local", "modelSelection":{"instanceId":"team","model":"small"},
        "interactionMode":"default", "runtimeMode":"approval-required",
        "schedule":{"type":"once","runAt":"2027-01-08T17:00:42.007Z"},
        "threadId":null, "runCount":0, "lastRunStatus":"never",
    })
}

#[test]
fn renaming_after_travel_keeps_exact_seconds_and_an_unchanged_local_minute() {
    let original = task();
    let mut draft = Draft::open("work", 1, &original).unwrap();
    let instant = original["schedule"]["runAt"].as_str().unwrap();
    let shown = OnceTime::capture(instant, |_| "2027-01-08T09:00".into());
    draft.set(Field::Title, json!("Acme release")).unwrap();
    let unchanged = shown
        .schedule(shown.displayed(), |_| panic!("must not use the new offset"))
        .unwrap();
    draft.set(Field::Schedule, unchanged).unwrap();
    let save = draft.upsert(1).unwrap();
    assert_eq!(save["schedule"], original["schedule"]);
    assert_eq!(save["title"], "Acme release");
    let changed = shown
        .schedule("2027-01-08T09:05", |local| {
            assert_eq!(local, "2027-01-08T09:05");
            Ok("2027-01-08T14:05:00Z".into())
        })
        .unwrap();
    draft.set(Field::Schedule, changed).unwrap();
    assert_eq!(
        draft.upsert(1).unwrap()["schedule"]["runAt"],
        "2027-01-08T14:05:00Z"
    );
    for local in ["2027-03-14T02:30", "2027-11-07T01:30"] {
        assert!(
            shown
                .schedule(local, |_| Err(Error::invalid("calendar")))
                .is_err()
        );
    }
}

#[test]
fn a_run_binds_a_thread_and_reconnect_advances_the_review_without_losing_input() {
    let mut row = task();
    let mut draft = Draft::open("work", 1, &row).unwrap();
    draft
        .set(Field::Prompt, json!("Draft release notes"))
        .unwrap();
    assert_eq!(draft.delivery(), Delivery::NewThread);
    row["threadId"] = json!("newly-bound");
    row["runCount"] = json!(1);
    row["lastRunStatus"] = json!("succeeded");
    row["lastRunQueued"] = json!(true);
    row["title"] = json!("Remote title");
    assert!(draft.observe("work", 2, &row).unwrap());
    assert!(!draft.observe("work", 2, &row).unwrap());
    assert_eq!(draft.delivery(), Delivery::Continue { auto: false });
    assert!(draft.observe("work", 3, &row).unwrap());
    assert!(!draft.observe("work", 1, &task()).unwrap());
    assert_eq!(draft.revision(), 3);
    assert!(draft.upsert(2).is_err());
    let save = draft.upsert(3).unwrap();
    assert_eq!(save["title"], "Remote title");
    assert_eq!(save["prompt"], "Draft release notes");
    assert_eq!(save["requireExisting"], true);
    for key in [
        "threadId",
        "threadMode",
        "gateScript",
        "unbindThread",
        "runCount",
        "lastRunStatus",
    ] {
        assert!(save.get(key).is_none());
    }
    draft.set(Field::Thread, Value::Null).unwrap();
    assert_eq!(draft.upsert(3).unwrap()["unbindThread"], true);
    assert_eq!(draft.delivery(), Delivery::NewThread);
}

#[test]
fn conflicts_survive_unchanged_refreshes_until_accepted_or_resolved() {
    let mut row = task();
    let mut draft = Draft::open("work", 2, &row).unwrap();
    draft.set(Field::Title, json!("My edits")).unwrap();
    draft
        .set(Field::Model, json!({"instanceId":"team","model":"large"}))
        .unwrap();
    row["title"] = json!("Their edits");
    row["modelSelection"]["instanceId"] = json!("personal");
    assert!(draft.observe("work", 3, &row).unwrap());
    assert!(draft.observe("work", 4, &row).unwrap());
    assert_eq!(draft.conflicts().len(), 2);
    assert!(draft.upsert(4).is_err());
    draft.discard(Field::Model);
    assert_eq!(draft.value(Field::Model), Some(&row["modelSelection"]));
    assert!(draft.upsert(4).is_err());
    draft.set(Field::Title, json!("My edits")).unwrap();
    assert_eq!(draft.upsert(4).unwrap()["title"], "My edits");
    row["title"] = json!("My edits");
    draft.observe("work", 5, &row).unwrap();
    row["title"] = json!("After save");
    draft.observe("work", 6, &row).unwrap();
    assert_eq!(draft.upsert(6).unwrap()["title"], "After save");
}

#[test]
fn legacy_intervals_share_the_scheduler_period_and_invalid_refreshes_are_atomic() {
    let mut row = task();
    row["schedule"] = json!({"type":"interval", "everyMs":30_000});
    let mut draft = Draft::open("work", 3, &row).unwrap();
    let timer = Interval::t3_saved(42, 30_000).unwrap();
    assert_eq!(timer.next(Some(42)), Some(60_042));
    assert_eq!(
        draft.upsert(3).unwrap()["schedule"]["everyMs"],
        timer.period_ms.get()
    );
    assert_eq!(row["schedule"]["everyMs"], 30_000);
    assert!(draft.set(Field::Schedule, row["schedule"].clone()).is_err());
    assert!(draft.observe("other", 4, &row).is_err());
    row["id"] = json!("other");
    assert!(draft.observe("work", 4, &row).is_err());
    row["id"] = json!("review");
    row["schedule"]["everyMs"] = json!(0);
    assert!(draft.observe("work", 4, &row).is_err());
    assert_eq!(draft.revision(), 3);
    assert_eq!(draft.upsert(3).unwrap()["schedule"]["everyMs"], 60_000);
    row["schedule"]["everyMs"] = json!(90_000);
    draft.observe("work", 4, &row).unwrap();
    assert_eq!(draft.upsert(4).unwrap()["schedule"]["everyMs"], 90_000);
}

#[test]
fn status_and_binding_track_queued_work_without_replaying_webhook_configuration() {
    let mut row = task();
    row["schedule"] = json!({"type":"webhook","signature":null});
    row["webhook"] = json!({"url":"https://example.com/private"});
    row["threadId"] = json!("review");
    row["sendMode"] = json!("auto");
    let mut draft = Draft::open("work", 1, &row).unwrap();
    assert_eq!(draft.delivery(), Delivery::Continue { auto: true });
    draft
        .set(Field::ThreadMode, json!("fresh_session"))
        .unwrap();
    assert_eq!(draft.delivery(), Delivery::FreshSession);
    draft.set(Field::Prompt, json!("Local change")).unwrap();
    row["webhook"]["url"] = json!("https://example.com/rotated");
    assert!(draft.observe("work", 2, &row).unwrap());
    let save = draft.upsert(2).unwrap();
    assert_eq!(save["prompt"], "Local change");
    assert_eq!(save["threadMode"], "fresh_session");
    assert!(save.get("webhook").is_none());
    assert_eq!(Status::reported(&row).unwrap(), Status::Never);
    row["lastRunStatus"] = json!("succeeded");
    row["lastRunInProgress"] = json!(true);
    assert_eq!(Status::reported(&row).unwrap(), Status::Running);
    row["lastRunQueued"] = json!(true);
    assert_eq!(Status::reported(&row).unwrap(), Status::Queued);
    row["lastRunStatus"] = json!("failed");
    assert_eq!(Status::reported(&row).unwrap(), Status::Failed);
}
