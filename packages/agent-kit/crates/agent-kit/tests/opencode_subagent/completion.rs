use super::*;
use canonic_agent_kit::opencode::api::session::{
    Outcome,
    subagent::completion::{Decision, Policy, Round, Running, Work},
    subagent::restart::{Action, Activity, Recovery, Snapshot},
};

fn idle() -> Value {
    let mut child = info("ses_child");
    child["time"]["idle"] = 12.into();
    child["outcome"] = "succeeded".into();
    child
}

fn start(policy: Policy) -> Round {
    Round::begin("ses_actor", &idle(), None, 9, 40, policy).expect("fixture round")
}

fn history() -> Vec<Value> {
    let answer = |text: &str| {
        json!({"type":"assistant","time":{"completed":8},
        "content":[{"type":"reasoning","text":"private"},{"type":"text","text":text},
          {"type":"tool","name":"read"},{"type":"text","text":""}]})
    };
    vec![
        answer("earlier"),
        answer("middle"),
        answer("first "),
        json!({"type":"idle"}),
        answer("superseded"),
        json!({"type":"assistant","error":{},"time":{"completed":9}}),
        json!({"type":"idle"}),
        answer("second"),
    ]
}

fn ordered(rows: &[Value]) -> impl Iterator<Item = (u64, &Value)> {
    (40..).zip(rows)
}

#[test]
fn restart_reserves_each_suspended_attempt_and_preserves_held_and_terminal_claims() {
    let parent = info("ses_actor");
    let child = idle();
    let mut job = json!({"id":"ses_child","kind":"subagent","sessionID":"ses_actor","childSessionID":"ses_child","status":"running"});
    let state = |activity| Snapshot {
        parent: Some(&parent),
        child: Some(&child),
        generation: 9,
        job: &job,
        activity,
    };
    let mut record = Recovery::new(start(Policy::Join), "msg_result").unwrap();
    for (activity, action) in [
        (Activity::Active, Action::Observe),
        (Activity::Idle, Action::Recheck),
    ] {
        assert_eq!(
            record.recover(&state(activity), 1, |_| panic!()).unwrap(),
            action
        );
    }
    let suspended = state(Activity::Suspended);
    assert!(record.recover(&suspended, 1, |_| false).is_err());
    assert_eq!(record.attempts(), 0);
    let mut saved = Vec::new();
    assert_eq!(
        record
            .recover(&suspended, 1, |next| {
                saved = serde_json::to_vec(next).unwrap();
                true
            })
            .unwrap(),
        Action::Resume
    );
    let mut resumed: Recovery = serde_json::from_slice(&saved).unwrap();
    assert_eq!(resumed.attempts(), 1);
    assert_eq!(resumed.notification(), "msg_result");
    assert_eq!(
        resumed.recover(&suspended, 1, |_| panic!()).unwrap(),
        Action::Exhausted
    );
    let missing = Snapshot {
        parent: None,
        ..suspended
    };
    assert_eq!(
        resumed.recover(&missing, 1, |_| panic!()).unwrap(),
        Action::Retire
    );
    job["status"] = "completed".into();
    let finished = Snapshot {
        parent: Some(&parent),
        child: Some(&child),
        generation: 9,
        job: &job,
        activity: Activity::Idle,
    };
    assert_eq!(
        resumed.recover(&finished, 1, |_| panic!()).unwrap(),
        Action::Reconcile
    );
    let replaced = Snapshot {
        generation: 10,
        ..finished
    };
    assert!(resumed.recover(&replaced, 1, |_| panic!()).is_err());
}

#[test]
fn a_restored_join_without_a_cursor_releases_only_the_last_answer() {
    let mut saved = serde_json::to_value(start(Policy::Join)).unwrap();
    saved.as_object_mut().unwrap().remove("after");
    let round: Round = serde_json::from_value(saved).unwrap();
    let mut rows = history();
    rows.push(json!({"type":"idle"}));
    let work = Work::default();
    let Decision::Ready(result) = round.assess(&idle(), 9, &work, ordered(&rows)).unwrap() else {
        panic!()
    };
    assert_eq!(result.text.as_deref(), Some("second"));
    let explicit = Round::begin("ses_actor", &idle(), None, 9, None, Policy::Join).unwrap();
    assert!(round == explicit);
    rows.push(json!({"type":"assistant","time":{"completed":9},"content":[{"type":"reasoning","text":"private"}]}));
    let Decision::Ready(empty) = explicit.assess(&idle(), 9, &work, ordered(&rows)).unwrap() else {
        panic!()
    };
    assert!(empty.text.is_none());
}

#[test]
fn joined_recovery_preserves_the_lower_bound_and_uses_each_turns_final_assistant_only() {
    let child = idle();
    let rows = history();
    let round = start(Policy::Join);
    let shell = json!({"id":"one","sessionID":"ses_child","kind":"shell","status":"completed"});
    let work = Work {
        jobs: &[shell],
        ..Work::default()
    };
    assert!(matches!(
        round.assess(&child, 9, &work, ordered(&rows)),
        Ok(Decision::Wait)
    ));
    let saved = serde_json::to_vec(&round).unwrap();
    let resumed: Round = serde_json::from_slice(&saved).unwrap();
    let mut intake = json!({"type":"synthetic","delivery":"steer","sessionID":"ses_child"});
    let pending = Work {
        inbox: std::slice::from_ref(&intake),
        ..Work::default()
    };
    assert!(matches!(
        resumed.assess(&child, 9, &pending, []),
        Ok(Decision::Wake)
    ));
    intake["sessionID"] = "ses_leaf".into();
    let leaf = json!({"id":"ses_leaf","parentID":"ses_child","projectID":"p"});
    let waiting = Work {
        descendants: &[leaf],
        inbox: &[intake],
        ..Work::default()
    };
    assert!(matches!(
        resumed.assess(&child, 9, &waiting, []),
        Ok(Decision::Wait)
    ));
    let jobs = [
        json!({"id":"stay","sessionID":"ses_child","kind":"shell","status":"running","persistent":true}),
    ];
    let done = Work {
        jobs: &jobs,
        ..Work::default()
    };
    let Decision::Ready(result) = resumed.assess(&child, 9, &done, ordered(&rows)).unwrap() else {
        panic!()
    };
    assert_eq!(result.state(), "completed");
    assert_eq!(result.text.as_deref(), Some("first \n\nsecond"));
    assert_eq!(result.outstanding.len(), 0);
    assert_eq!(
        result.metadata(),
        json!({"source":"subagent","childID":"ses_child","agent":"general","state":"completed"})
    );
}

#[test]
fn each_idle_projects_progress_without_counting_live_children_twice() {
    let child = idle();
    let round = start(Policy::EachIdle);
    let sessions =
        ["ses_leaf", "ses_other"].map(|id| json!({"id":id,"parentID":"ses_child","projectID":"p"}));
    let work = Work {
        descendants: &sessions,
        active: &["ses_leaf", "ses_other"],
        jobs: &[
            json!({"kind":"subagent","sessionID":"ses_child","id":"ses_leaf","childSessionID":"ses_leaf","status":"running"}),
            json!({"kind":"video","sessionID":"ses_leaf","id":"render","status":"running"}),
            json!({"kind":"image","sessionID":"ses_other","id":"image","status":"completed"}),
        ],
        ..Work::default()
    };
    let rows = history();
    let Decision::Ready(result) = round.assess(&child, 9, &work, ordered(&rows[..6])).unwrap()
    else {
        panic!()
    };
    assert_eq!(result.state(), "running");
    assert_eq!(result.metadata()["state"], "completed");
    assert_eq!(result.text.as_deref(), Some("superseded"));
    assert!(
        matches!(&result.outstanding[..],[Running::Job(_),Running::Job(video),Running::Session("ses_other")] if video["id"]=="render")
    );
    assert!(matches!(
        start(Policy::Join).assess(&child, 9, &work, []),
        Ok(Decision::Wait)
    ));
}

#[test]
fn interruptions_and_failures_end_a_hold_without_forwarding_partial_text() {
    let round = start(Policy::Join);
    let rows = history();
    let work = Work {
        jobs: &[
            json!({"kind":"codemode","id":"script","sessionID":"ses_child","status":"running"}),
        ],
        ..Work::default()
    };
    for (event, status, outcome) in [
        ("interrupted", "cancelled", Outcome::Interrupted),
        ("failed", "error", Outcome::Failed),
    ] {
        let mut child = idle();
        child["outcome"] = event.into();
        let Decision::Ready(result) = round.assess(&child, 9, &work, ordered(&rows)).unwrap()
        else {
            panic!()
        };
        assert_eq!(result.outcome(), outcome);
        assert_eq!(result.state(), status);
        assert_eq!(result.text, None);
        assert_eq!(result.outstanding.len(), 0);
    }
}

#[test]
fn stale_checkpoints_cross_tree_jobs_and_ambiguous_sequences_cannot_release_work() {
    let child = idle();
    let round = start(Policy::Join);
    let none = Work::default();
    assert!(round.assess(&child, 10, &none, []).is_err());
    let busy = Work {
        active: &["ses_child"],
        ..Work::default()
    };
    assert!(matches!(
        round.assess(&child, 9, &busy, []),
        Ok(Decision::Wait)
    ));
    for key in ["agent", "projectID", "parentID", "id"] {
        let mut changed = idle();
        changed[key] = "ses_other".into();
        assert!(round.assess(&changed, 9, &none, []).is_err());
    }
    let rows = history();
    assert!(
        round
            .assess(&child, 9, &none, [(42, &rows[2]), (42, &rows[3])])
            .is_err()
    );
    let foreign = Work {
        jobs: &[json!({"kind":"video","id":"job","sessionID":"ses_elsewhere","status":"running"})],
        ..Work::default()
    };
    assert!(round.assess(&child, 9, &foreign, []).is_err());
}

#[test]
fn forwarding_uses_only_the_approved_text_and_requires_the_matching_idle_observation() {
    let doc = service::schema(ROUTES);
    let api = Api::discover(&doc).unwrap();
    let actor = open(&api, "ses_actor");
    let mut server = Service {
        idle: Some(12),
        ..Service::default()
    };
    let child = actor
        .child("ses_child", "general", |r| server.send(r))
        .unwrap();
    let round = start(Policy::Join);
    let rows = history();
    let Decision::Ready(result) = round
        .assess(&idle(), 9, &Work::default(), ordered(&rows))
        .unwrap()
    else {
        panic!()
    };
    let approved = Report {
        idle: 12,
        received: 10,
        message: "msg_result",
        text: "Reviewed",
        resume: false,
    };
    child
        .forward(
            &result,
            &approved,
            |c| matches!(c, Claim::Result { idle: 12, .. }),
            |r| server.send(r),
        )
        .unwrap();
    assert_eq!(
        server.writes[0].body,
        Some(
            json!({"id":"msg_result","text":"Reviewed","metadata":result.metadata(),"delivery":"steer","resume":false})
        )
    );
    server.idle = Some(18);
    let later = Report {
        idle: 18,
        ..approved
    };
    assert!(
        child
            .forward(&result, &later, |_| panic!(), |r| server.send(r))
            .is_err()
    );
    assert_eq!(server.writes.len(), 1);
}
