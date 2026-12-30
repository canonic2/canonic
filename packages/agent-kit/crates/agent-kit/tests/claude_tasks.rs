//! Native Claude task evidence stays separate from application ownership.
#![cfg(feature = "relay")]

use canonic_agent_kit::{
    claude::tasks::{Change, Delivery, Location, Outcome, Tracker},
    dispatch::{
        Binding,
        runs::{
            Decision, Phase, Run, Runs, Source,
            roster::{Kind, Roster},
        },
    },
};
use serde_json::{Value, json};

#[path = "claude_tasks/stop.rs"]
mod stop;

fn event(subtype: &str) -> Value {
    json!({"type":"system","session_id":"s","subtype":subtype,"task_id":"job","run_id":"a"})
}

fn start() -> Value {
    let mut frame = event("task_started");
    frame["task_type"] = json!("local_bash");
    frame["description"] = json!("private command");
    frame["tool_use_id"] = json!("tool");
    frame["is_backgrounded"] = json!(false);
    frame
}

fn snapshot(entries: &Value) -> Value {
    json!({"type":"system","session_id":"s","subtype":"background_tasks_changed","tasks":entries})
}

fn notice(status: &str) -> Value {
    let mut frame = event("task_notification");
    frame["status"] = json!(status);
    frame
}

#[test]
fn an_empty_list_and_a_terminal_patch_cannot_deliver_a_result() {
    let mut tasks = Tracker::new("s").unwrap();
    tasks.observe(&start()).unwrap();
    let initial = tasks.get("job").unwrap().clone();
    assert_eq!(initial.location, Location::Foreground);
    let mut patch = event("task_updated");
    patch["patch"] = json!({"is_backgrounded":true,"status":"running"});
    tasks.observe(&patch).unwrap();
    assert_eq!(tasks.get("job").unwrap().location, Location::Background);
    assert!(tasks.retire(&initial).is_err());

    let mut progress = event("task_progress");
    progress["description"] = json!("scanning");
    tasks.observe(&progress).unwrap();
    let active = tasks.get("job").unwrap();
    assert_eq!(active.description, "scanning");
    assert_eq!(active.kind(None), Some(Kind::Command));
    assert_eq!(active.kind(Some("Monitor")), Some(Kind::Monitor));

    patch["patch"] = json!({"status":"killed"});
    tasks.observe(&patch).unwrap();
    tasks.observe(&snapshot(&json!([]))).unwrap();
    let missing = tasks.get("job").unwrap();
    assert_eq!(missing.location, Location::Missing);
    assert_eq!(missing.outcome, Some(Outcome::Stopped));
    assert!(tasks.observe(&notice("completed")).is_err());
    let mut stopped = notice("stopped");
    stopped.as_object_mut().unwrap().remove("run_id");
    stopped["summary"] = json!("scanning");
    stopped["reason"] = json!("worker_restart");
    let Change::Finished(report) = tasks.observe(&stopped).unwrap() else {
        panic!("missing notification");
    };
    assert_eq!(report.task.tool.as_deref(), Some("tool"));
    assert_eq!(report.reason, Some("worker_restart"));
    assert_eq!(report.summary, Some("scanning"));
    assert_eq!(report.outcome, Outcome::Stopped);
    assert!(tasks.get("job").is_none());
    assert!(matches!(tasks.observe(&stopped), Ok(Change::Ignored)));
}

#[test]
fn snapshots_repair_missed_starts_without_partial_updates_or_implicit_ownership() {
    let mut tasks = Tracker::new("s").unwrap();
    let entry = json!({"task_id":"job","run_id":"a","task_type":"local_bash",
        "description":"watch","ambient":true,"parent_task_id":"parent"});
    let list =
        snapshot(&json!([entry,{"task_id":"m","description":"index","task_type":"mcp_task"}]));
    assert!(matches!(tasks.observe(&list), Ok(Change::Snapshot)));
    assert_eq!(tasks.get("m").unwrap().kind(None), Some(Kind::Task));
    tasks.observe(&start()).unwrap();
    let watch = tasks.get("job").unwrap();
    assert!(watch.ambient);
    assert_eq!(watch.parent.as_deref(), Some("parent"));
    assert_eq!(watch.location, Location::Background);
    assert_eq!(watch.tool.as_deref(), Some("tool"));

    let mut edit = entry.clone();
    edit["description"] = json!("new title");
    for invalid in [
        json!([edit, entry]),
        json!([edit,{"task_id":"bad"}]),
        json!([edit,{"task_id":"bad","parent_task_id":"bad","description":"x","task_type":"local_agent"}]),
    ] {
        assert!(tasks.observe(&snapshot(&invalid)).is_err());
        assert_eq!(tasks.get("job").unwrap().description, "watch");
        assert_eq!(tasks.get("m").unwrap().location, Location::Background);
    }
    tasks.observe(&snapshot(&json!([edit]))).unwrap();
    assert_eq!(tasks.get("m").unwrap().location, Location::Missing);
    assert_eq!(tasks.get("job").unwrap().description, "new title");
    assert_eq!(tasks.tasks().count(), 2);
}

#[test]
fn a_reused_task_id_distinguishes_resumed_runs_and_rejects_foreign_notices() {
    let mut tasks = Tracker::new("s").unwrap();
    let done = notice("completed");
    assert!(matches!(tasks.observe(&done), Ok(Change::Unmatched("job"))));
    tasks.observe(&start()).unwrap();
    let mut next = start();
    next["run_id"] = json!("b");
    assert!(tasks.observe(&next).is_err());
    let mut bad = done.clone();
    bad["session_id"] = json!("foreign");
    assert!(tasks.observe(&bad).is_err());
    for field in ["task_type", "tool_use_id", "status"] {
        bad = done.clone();
        bad[field] = json!("private-value");
        let Err(error) = tasks.observe(&bad) else {
            panic!("accepted a conflict")
        };
        assert!(!error.to_string().contains("private-value"));
    }
    let Change::Finished(old) = tasks.observe(&done).unwrap() else {
        panic!("lost completion")
    };
    assert!(matches!(tasks.observe(&start()), Ok(Change::Ignored)));
    tasks.observe(&next).unwrap();
    assert!(matches!(tasks.observe(&done), Ok(Change::Ignored)));
    assert!(matches!(tasks.observe(&start()), Ok(Change::Ignored)));
    let current = tasks.get("job").unwrap().clone();
    assert_ne!(
        old.task.item(Kind::Command, String::new(), true).id,
        current.item(Kind::Command, String::new(), true).id
    );
    assert!(tasks.retire(&old.task).is_err());
    tasks.retire(&current).unwrap();
    assert_eq!(tasks.tasks().count(), 0);
}

#[test]
fn a_launch_acknowledgement_and_late_progress_cannot_change_membership() {
    let mut tasks = Tracker::new("s").unwrap();
    let mut child = start();
    child["task_type"] = json!("remote_agent");
    child["is_backgrounded"] = json!(true);
    tasks.observe(&child).unwrap();
    let ack = json!({"type":"user","session_id":"s","tool_use_result":{"status":"remote_launched"},
        "message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tool",
            "content":"Async launch accepted"}]}});
    assert!(matches!(tasks.observe(&ack), Ok(Change::Ignored)));
    let original = tasks.get("job").unwrap().clone();
    assert_eq!(original.kind(None), Some(Kind::Agent));
    let mut update = event("task_updated");
    update["patch"] = json!({"is_backgrounded":false,"description":"x".repeat(4097)});
    assert!(tasks.observe(&update).is_err());
    assert!(tasks.get("job") == Some(&original));
    assert!(matches!(
        tasks.observe(&notice("completed")),
        Ok(Change::Finished(_))
    ));
    assert!(matches!(
        tasks.observe(&event("task_progress")),
        Ok(Change::Ignored)
    ));
    assert!(tasks.get("job").is_none());
}

#[test]
fn a_command_result_received_during_shutdown_keeps_the_original_task_until_the_reply() {
    let binding = Binding {
        agent: "reviewer".into(),
        account: "acme".into(),
        workspace: "project".into(),
        environment: "host".into(),
    };
    let owner = Run {
        ordinal: 1,
        session: 42,
        source: Source::Task(7),
        phase: Phase::Terminal,
    };
    let wake = Run {
        ordinal: 2,
        source: Source::Wake(1),
        ..owner
    };
    for (status, delivery, parent, wait) in [
        ("completed", Delivery::Session, false, true),
        ("failed", Delivery::Session, false, true),
        ("stopped", Delivery::Session, false, false),
        ("completed", Delivery::Session, true, false),
        ("completed", Delivery::Subagent, false, false),
        ("completed", Delivery::AlreadyHandled, false, false),
    ] {
        let mut roster = Roster::new(binding.clone(), 42).unwrap();
        let mut tracker = Tracker::new("s").unwrap();
        let mut frame = start();
        frame["is_backgrounded"] = json!(true);
        tracker.observe(&frame).unwrap();
        let command = tracker
            .get("job")
            .unwrap()
            .item(Kind::Command, "Build".into(), false);
        roster.track(owner, command).unwrap();
        let original = roster.jobs().next().unwrap().clone();
        let mut notice = notice(status);
        if parent {
            notice["parent_task_id"] = json!("job");
            assert!(tracker.observe(&notice).is_err());
            notice["parent_task_id"] = json!("other");
        }
        notice["summary"] = json!("private output");
        let Change::Finished(report) = tracker.observe(&notice).unwrap() else {
            panic!("missing result");
        };
        let mut foreign = original.clone();
        foreign.item.id.push('x');
        assert!(
            report
                .hold_command(&mut roster, &foreign, delivery)
                .is_err()
        );
        let held = report
            .hold_command(&mut roster, &original, delivery)
            .unwrap();
        assert_eq!(held.is_some(), wait);
        let Some(pending) = held else {
            roster.retire(&original).unwrap();
            continue;
        };
        assert!(roster.retire(&original).is_err());
        assert!(
            report
                .hold_command(&mut roster, &original, delivery)
                .is_err()
        );
        let snapshot = roster.snapshot();
        assert!(!snapshot.to_string().contains("private"));
        let mut restored = Roster::recover(snapshot, &binding, 42, |job| job == &pending).unwrap();
        let before = Runs::observe(&[owner], &restored.work(&[owner]).unwrap()).unwrap();
        assert_eq!(before.decision(7), Some(Decision::Wait(1)));
        assert!(before.in_use(42));
        let runs = [owner, wake];
        let closing = Runs::observe(&runs, &restored.work(&runs).unwrap()).unwrap();
        assert_eq!(closing.decision(7), Some(Decision::Wait(1)));
        restored.retire(&pending).unwrap();
        let done = Runs::observe(&runs, &restored.work(&runs).unwrap()).unwrap();
        assert_eq!(done.decision(7), Some(Decision::Report(2)));
        assert!(!done.in_use(42));
    }
}

#[test]
fn legacy_tasks_keep_their_key_and_their_original_delegation_until_reconciliation() {
    let mut tasks = Tracker::new("s").unwrap();
    let mut frame = start();
    frame.as_object_mut().unwrap().remove("run_id");
    frame["is_backgrounded"] = json!(true);
    tasks.observe(&frame).unwrap();
    let mut roster = Roster::new(
        Binding {
            agent: "reviewer".into(),
            account: "acme".into(),
            workspace: "project".into(),
            environment: "host".into(),
        },
        42,
    )
    .unwrap();
    let first = tasks.get("job").unwrap().clone();
    let item = first.item(Kind::Command, "Build".into(), true);
    let owner = Run {
        ordinal: 1,
        session: 42,
        source: Source::Task(7),
        phase: Phase::Terminal,
    };
    let later = Run {
        ordinal: 2,
        source: Source::Task(8),
        ..owner
    };
    roster.track(owner, item.clone()).unwrap();
    assert!(roster.track(later, item.clone()).is_err());
    assert!(tasks.observe(&start()).is_err());
    tasks.observe(&snapshot(&json!([]))).unwrap();
    let runs = [owner, later];
    let view = Runs::observe(&runs, &roster.work(&runs).unwrap()).unwrap();
    assert_eq!(view.decision(7), Some(Decision::Wait(1)));
    let mut failure = notice("failed");
    failure.as_object_mut().unwrap().remove("run_id");
    failure["summary"] = json!("exit 1");
    let Change::Finished(report) = tasks.observe(&failure).unwrap() else {
        panic!("lost failure")
    };
    assert_eq!(report.outcome, Outcome::Failed);
    assert_eq!(report.summary, Some("exit 1"));
    let job = roster.jobs().next().unwrap().clone();
    assert_eq!(
        report.task.item(Kind::Command, "Build".into(), true).id,
        job.item.id
    );
    roster.retire(&job).unwrap();
    assert_eq!(roster.jobs().count(), 0);
    tasks.observe(&snapshot(&json!([frame]))).unwrap();
    assert!(tasks.get("job").is_none());
    assert!(matches!(tasks.observe(&frame), Ok(Change::Task("job"))));
    assert!(tasks.retire(&first).is_err());
    assert!(tasks.get("job").is_some());
}
