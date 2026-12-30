//! Compare report selection with the installed core after restart.
use super::oauth;
use canonic_agent_kit::opencode::api::session::subagent::completion::{
    Decision, Policy, Round, Work,
};
use serde_json::json;

#[test]
#[ignore = "requires isolated SDK services and a pinned runtime"]
fn isolated_early_mcp_changes_and_recovered_subagent_cursors() {
    let child = json!({"id":"ses_child","agent":"general","parentID":"ses_actor","projectID":"p",
        "time":{"idle":20},"outcome":"succeeded"});
    let mut messages = Vec::new();
    for (seq, text) in [(1u64, "first"), (3, "second"), (5, "final")] {
        messages.push((
            seq,
            json!({"type":"assistant","time":{"completed":seq},
            "content":[{"type":"reasoning","text":"private"},{"type":"text","text":text}]}),
        ));
        messages.push((seq + 1, json!({"type":"idle"})));
    }
    let mut cases = Vec::new();
    for after in [None, Some(0u64), Some(2)] {
        let round = Round::begin("ses_actor", &child, None, 1, after, Policy::Join).unwrap();
        let work = Work::default();
        let Decision::Ready(notice) = round
            .assess(
                &child,
                1,
                &work,
                messages.iter().map(|(seq, row)| (*seq, row)),
            )
            .unwrap()
        else {
            panic!()
        };
        cases.push(json!({"child":child,"messages":messages,"after":after,"expected":notice.text.unwrap()}));
    }
    #[cfg(feature = "opencode-execute")]
    let jobs = notifications();
    #[cfg(not(feature = "opencode-execute"))]
    let jobs = Vec::<serde_json::Value>::new();
    oauth::exercise_input(
        "AGENT_KIT_LIVE_RECOVERY",
        serde_json::to_vec(&json!({"items":cases,"jobs":jobs})).unwrap(),
    );
}

#[cfg(feature = "opencode-execute")]
fn notifications() -> Vec<serde_json::Value> {
    use canonic_agent_kit::opencode::tools::execute::job::Job;
    use std::time::{Duration, Instant};
    let mut cases = Vec::new();
    for (id, status) in [
        ("cm_a", "completed"),
        ("cm_b", "error"),
        ("cmr_c", "cancelled"),
        ("cmr_d", "running"),
    ] {
        let job = Job::new("ses_owner", id, "tool", Instant::now(), Duration::ZERO).expect("job");
        let record = job.recovery().expect("background");
        let row = json!({"id":id,"sessionID":"ses_owner","kind":"codemode","status":status});
        let message = record
            .notice(&row, true, "reviewed", false)
            .expect("notice");
        cases.push(json!({"row":row,"message":message}));
    }
    cases
}
