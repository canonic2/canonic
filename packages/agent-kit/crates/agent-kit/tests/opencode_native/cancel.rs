use super::oauth;
use canonic_agent_kit::opencode::api::{
    automation::cancel::{Child, Decision, Outcome, Snapshot},
    session::subagent::completion::Work,
};
use serde_json::json;

#[test]
#[ignore = "requires the installed cancellation tool and private runtime"]
fn isolated_cancel_distinguishes_settled_work_from_direct_idle_children() {
    let caller = "ses_parent";
    let session = |id, parent| json!({"id":id,"parentID":parent,"projectID":"project","location":{"directory":"/work"}});
    let mut worker = session("ses_worker", caller);
    worker["metadata"] = json!({"codemodeAgent":{"childID":"ses_worker","structured":false}});
    let children = [
        worker,
        session("ses_idle", caller),
        session("ses_reported", caller),
        session("ses_aut_run", caller),
        session("ses_foreign", "ses_other"),
    ];
    let jobs = [
        json!({"id":"job_active","kind":"shell","sessionID":caller,"status":"running"}),
        json!({"id":"job_done","kind":"codemode","sessionID":caller,"status":"completed"}),
        json!({"id":"job_error","kind":"image","sessionID":caller,"status":"error"}),
        json!({"id":"job_quiet","kind":"shell","sessionID":caller,"status":"cancelled"}),
        json!({"id":"job_foreign","kind":"shell","sessionID":"ses_other","status":"running"}),
    ];
    let inbox = [
        json!({"type":"synthetic","sessionID":caller,"payload":{"metadata":{"jobID":"job_notice"}}}),
        json!({"type":"synthetic","sessionID":caller,"payload":{"metadata":{"childID":"ses_reported"}}}),
    ];
    let ids = [
        "job_active",
        "job_active",
        "job_done",
        "job_error",
        "job_quiet",
        "job_foreign",
        "job_notice",
        "ses_idle",
        "ses_reported",
        "ses_worker",
        "ses_aut_run",
        "ses_foreign",
    ];
    let mut expected = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for id in ids {
        if !seen.insert(id) {
            continue;
        }
        let child = children.iter().find(|c| c["id"] == id).map(|info| Child {
            info,
            work: Work::default(),
        });
        let snapshot = Snapshot {
            jobs: &jobs,
            inbox: &inbox,
            child,
        };
        expected.push(match snapshot.decide(caller, id).unwrap() {
            Decision::Quiet(_) => "cancelled",
            Decision::Settled(Outcome::Finished) => "finished",
            Decision::Settled(Outcome::Idle) => "idle",
            Decision::Settled(Outcome::Missing) => "missing",
            _ => panic!("unexpected cancellation plan"),
        });
    }
    let data = json!({"caller":caller,"ids":ids,"jobs":jobs,"children":children,"inbox":inbox,"expected":expected});
    oauth::exercise_input("AGENT_KIT_LIVE_CANCEL", serde_json::to_vec(&data).unwrap());
}
