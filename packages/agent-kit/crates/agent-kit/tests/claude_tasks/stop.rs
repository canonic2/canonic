//! Stop requests are bound to evidence on a single private stream.
use super::{Change, Outcome, Tracker, Value, event, json, notice, snapshot, start};
use canonic_agent_kit::claude::tasks::{Background, BackgroundReply, Stop, StopReply};

fn reply(request: &Value) -> Value {
    json!({"type":"control_response","response":{
        "request_id":request["request_id"],"subtype":"success"}})
}

fn workflow() -> Value {
    let mut frame = start();
    frame["task_type"] = json!("local_workflow");
    frame["is_backgrounded"] = json!(true);
    frame
}

#[test]
fn invalid_or_unmatched_tool_calls_never_expand_to_all_foreground_tasks() {
    let one = || Background::tool("move", "command").expect("tool id");
    assert!(Background::tool("move", "").is_err());
    assert!(Background::tool("move", " ").is_err());
    assert!(Background::tool("", "command").is_err());
    let frame = one().frame();
    assert_eq!(
        frame["request"],
        json!({"subtype":"background_tasks","tool_use_id":"command"})
    );
    let all = Background::all("all").unwrap().frame();
    assert_eq!(all["request"], json!({"subtype":"background_tasks"}));
    assert!(one().finish(&reply(&all)).is_err());
    let mut response = reply(&frame);
    assert_eq!(
        one().finish(&response).unwrap(),
        BackgroundReply::Acknowledged
    );
    for (moved, expected) in [
        (false, BackgroundReply::NoMatch),
        (true, BackgroundReply::Moved),
    ] {
        response["response"]["response"] = json!({"backgrounded":moved});
        assert_eq!(one().finish(&response).unwrap(), expected);
    }
    response["response"]["response"] = json!({"backgrounded":"false"});
    assert!(one().finish(&response).is_err());
    response["response"] = json!({"subtype":"error","error":"disabled","request_id":"move"});
    assert_eq!(one().finish(&response).unwrap(), BackgroundReply::Rejected);
}

#[test]
fn pausing_a_workflow_survives_metadata_and_list_updates_until_it_resumes() {
    let mut tasks = Tracker::new("s").unwrap();
    tasks.observe(&workflow()).unwrap();
    let mut patch = event("task_updated");
    patch["patch"] = json!({"status":"paused"});
    tasks.observe(&patch).unwrap();
    patch["patch"] = json!({"description":"later"});
    tasks.observe(&patch).unwrap();
    tasks.observe(&snapshot(&json!([workflow()]))).unwrap();
    let job = tasks.get("job").unwrap();
    assert!(job.paused);
    assert_eq!(job.outcome, None);
    patch["patch"] = json!({"status":"running"});
    tasks.observe(&patch).unwrap();
    assert!(!tasks.get("job").unwrap().paused);
}

#[test]
fn only_a_current_started_task_can_be_stopped() {
    let mut tasks = Tracker::new("s").unwrap();
    tasks.observe(&snapshot(&json!([workflow()]))).unwrap();
    let restored = tasks.get("job").unwrap().clone();
    assert!(tasks.request_stop(&restored).is_err());
    tasks.observe(&workflow()).unwrap();
    let mut other = Tracker::new("s").unwrap();
    other.observe(&workflow()).unwrap();
    assert!(tasks.request_stop(other.get("job").unwrap()).is_err());
    let original = tasks.get("job").unwrap().clone();
    let mut progress = event("task_progress");
    progress["description"] = json!("updated");
    tasks.observe(&progress).unwrap();
    assert!(tasks.request_stop(&original).is_err());
    tasks.observe(&snapshot(&json!([]))).unwrap();
    let missing = tasks.get("job").unwrap().clone();
    assert!(tasks.request_stop(&missing).is_err());
    tasks.observe(&snapshot(&json!([workflow()]))).unwrap();
    let mut patch = event("task_updated");
    patch["patch"] = json!({"status":"completed"});
    tasks.observe(&patch).unwrap();
    let terminal = tasks.get("job").unwrap().clone();
    assert!(tasks.request_stop(&terminal).is_err());
}

#[test]
fn acknowledgement_does_not_predict_the_outcome_or_cancel_a_sibling() {
    let mut tasks = Tracker::new("s").unwrap();
    tasks.observe(&workflow()).unwrap();
    let mut second = workflow();
    second["task_id"] = json!("second");
    tasks.observe(&second).unwrap();
    let original = tasks.get("job").unwrap().clone();
    let request = tasks.request_stop(&original).unwrap();
    assert_eq!(request["type"], "control_request");
    assert_eq!(
        request["request"],
        json!({"subtype":"stop_task","task_id":"job"})
    );
    tasks
        .observe(&snapshot(&json!([workflow(), second])))
        .unwrap();
    let pending = tasks.get("job").unwrap().clone();
    assert!(tasks.request_stop(&pending).is_err());
    let mut invalid = reply(&request);
    invalid["response"]["error"] = json!("private value");
    let error = tasks.stop_reply(&invalid).unwrap_err();
    assert!(!error.to_string().contains("private value"));
    invalid["response"]["subtype"] = json!("error");
    assert_eq!(
        tasks.stop_reply(&invalid).unwrap(),
        StopReply::Rejected("job")
    );
    let fresh = tasks.get("job").unwrap().clone();
    let retry = tasks.request_stop(&fresh).unwrap();
    assert!(tasks.stop_reply(&reply(&request)).is_err());
    assert_eq!(
        tasks.stop_reply(&reply(&retry)).unwrap(),
        StopReply::Accepted("job")
    );
    let accepted = tasks.get("job").unwrap().clone();
    assert_eq!(accepted.stop(), Some(&Stop::Accepted));
    assert_eq!(accepted.outcome, None);
    assert!(tasks.request_stop(&accepted).is_err());
    assert!(tasks.get("second").unwrap().can_request_stop());
    let completed = notice("completed");
    let Change::Finished(report) = tasks.observe(&completed).unwrap() else {
        panic!("missing result");
    };
    assert_eq!(report.outcome, Outcome::Completed);
    assert_eq!(report.task.stop(), Some(&Stop::Accepted));
    assert_eq!(tasks.tasks().count(), 1);
}

#[test]
fn a_delayed_stop_reply_cannot_match_a_new_run_or_a_new_process() {
    let mut tasks = Tracker::new("s").unwrap();
    let mut next = Tracker::new("s").unwrap();
    tasks.observe(&workflow()).unwrap();
    let running = tasks.get("job").unwrap().clone();
    let old = tasks.request_stop(&running).unwrap();
    let mut restart = workflow();
    restart["run_id"] = json!("b");
    let stopped = notice("stopped");
    let Change::Finished(mut report) = tasks.observe(&stopped).unwrap() else {
        panic!("expected a final notification");
    };
    for tracker in [&mut tasks, &mut next] {
        tracker.observe(&restart).unwrap();
        let job = tracker.get("job").unwrap().clone();
        let request = tracker.request_stop(&job).unwrap();
        assert!(tracker.stop_reply(&reply(&old)).is_err());
        assert!(report.stop_reply(&reply(&request)).is_err());
        assert_eq!(
            tracker.stop_reply(&reply(&request)).unwrap(),
            StopReply::Accepted("job")
        );
    }
    assert_eq!(
        report.stop_reply(&reply(&old)).unwrap(),
        StopReply::Accepted("job")
    );
    assert!(report.stop_reply(&reply(&old)).is_err());
    assert_eq!(report.outcome, Outcome::Stopped);
}
