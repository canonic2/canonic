use super::{App, Duration, Error, Instant, catalog, json, limits};
use canonic_agent_kit::opencode::{
    config::Release,
    definitions::{Catalog, Effect, Resource},
    tools::execute::{
        Program,
        job::{Background, Event, Job, Reason, Wait},
    },
};
use std::sync::mpsc;

#[test]
fn only_the_originating_permission_renews_a_foreground_window() {
    let start = Instant::now();
    let window = Duration::from_millis(250);
    let request = json!({"code":"return 1","timeout":250});
    let mut job = Program::parse("ses_one", &request, 1024)
        .unwrap()
        .job("cm_script", "call", start, Release::V2_7_0)
        .unwrap();
    let pending = json!({"sessionID":"ses_one","source":{"type":"tool","id":"call"}});
    assert_eq!(
        job.poll(start + window, false, &[pending]).unwrap(),
        Wait::Foreground {
            until: start + window * 2
        }
    );
    assert_eq!(
        job.poll(start + window, false, &[]).unwrap(),
        Wait::Foreground {
            until: start + window * 2
        }
    );
    assert!(job.recovery().is_err());
    assert!(job.poll(start, false, &[]).is_err());
    let unrelated = [
        json!({"sessionID":"ses_two","source":{"id":"call"}}),
        json!({"sessionID":"ses_one","source":{"id":"another"}}),
    ];
    let timeout = Wait::Background {
        reason: Reason::Timeout,
        awaiting_permission: false,
    };
    assert_eq!(
        job.poll(start + window * 2, false, &unrelated).unwrap(),
        timeout
    );
    assert_eq!(job.poll(start + window * 3, true, &[]).unwrap(), timeout);
}

#[test]
fn original_shell_background_and_manual_transfer_keep_distinct_reasons() {
    let now = Instant::now();
    for (request, manual, reason) in [
        (true, false, Reason::Requested),
        (false, true, Reason::Manual),
    ] {
        let raw = json!({"background":request,"command":"pwd","timeout":1});
        let mut job = Job::shell(
            "ses_one",
            "cm_work",
            "tool",
            now,
            Duration::from_secs(120),
            &raw,
        )
        .unwrap();
        let pending = json!({"sessionID":"ses_one","source":{"id":"tool"}});
        assert_eq!(
            job.poll(now, manual, &[pending]).unwrap(),
            Wait::Background {
                reason,
                awaiting_permission: true
            }
        );
    }
    let bad = json!({"background":"true"});
    assert!(
        Job::shell(
            "ses_one",
            "cm_job",
            "tool",
            now,
            Duration::from_secs(120),
            &bad
        )
        .is_err()
    );
}

#[test]
fn a_handoff_keeps_one_running_script_and_one_recoverable_message() {
    let now = Instant::now();
    let (release, hold) = mpsc::channel();
    let mut task = Job::new("ses_one", "cmr_run", "call", now, Duration::ZERO)
        .unwrap()
        .start(move |cancel| {
            hold.recv_timeout(Duration::from_secs(10))
                .map_err(|_| Error::Limit)?;
            catalog(false).run("return 41+1", &limits(), &cancel, &mut App::default())
        })
        .unwrap();
    assert!(matches!(
        task.poll(now, false, &[]).unwrap(),
        Event::Waiting(Wait::Background {
            reason: Reason::Requested,
            ..
        })
    ));
    let receipt = task.job().recovery().unwrap().record();
    assert_eq!(receipt["notificationID"], "msg_run");
    release.send(()).unwrap();
    assert_eq!(task.finish().unwrap(), json!(42));
    let restored = Background::restore("ses_one", "cmr_run", &receipt).unwrap();
    assert!(Background::restore("ses_other", "cmr_run", &receipt).is_err());
    assert!(Background::restore("ses_one", "cm_run", &receipt).is_err());
    let mut row = json!({"id":"cmr_run","kind":"codemode","sessionID":"ses_one","status":"completed","output":"private"});
    let message = restored.notice(&row, false, "approved", false).unwrap();
    assert_eq!(
        message,
        json!({"id":"msg_run","text":"approved","resume":false,
        "metadata":{"source":"codemode","jobID":"cmr_run","state":"completed"}})
    );
    row["status"] = "running".into();
    assert!(restored.notice(&row, false, "", false).is_err());
    assert_eq!(
        restored.notice(&row, true, "stopped", false).unwrap()["metadata"]["state"],
        "cancelled"
    );
    row["sessionID"] = "ses_other".into();
    assert!(restored.notice(&row, true, "stopped", false).is_err());
}

#[test]
fn cancelling_or_dropping_the_owner_stops_a_waiting_backend() {
    for drop_owner in [false, true] {
        let (release, hold) = mpsc::channel();
        let (observe, stopped) = mpsc::channel();
        let task = Job::new("ses_a", "cm_one", "call", Instant::now(), Duration::ZERO)
            .unwrap()
            .start(move |cancel| {
                hold.recv_timeout(Duration::from_secs(10))
                    .map_err(|_| Error::Limit)?;
                observe.send(cancel.stopped()).map_err(|_| Error::Backend)
            })
            .unwrap();
        if drop_owner {
            drop(task);
            release.send(()).unwrap();
        } else {
            task.cancel();
            release.send(()).unwrap();
            task.finish().unwrap();
        }
        assert!(stopped.recv_timeout(Duration::from_secs(10)).unwrap());
    }
}

#[test]
fn role_visibility_tracks_scoped_exceptions_and_explicit_only_actions() {
    let mut roles = Catalog::default();
    roles
        .layer(&json!({"agents":{"test":{}},"permissions":[
            {"action":"*","resource":"*","effect":"allow"},
            {"action":"webfetch","resource":"*","effect":"deny"}
        ]}))
        .unwrap();
    let offered = |roles: &Catalog| {
        !roles
            .action_denied("test", "webfetch", Effect::Ask)
            .expect("role")
    };
    assert!(!catalog(offered(&roles)).offers_http());
    for action in ["handoff", "artifact_publish"] {
        assert_eq!(
            roles
                .decision("test", action, Resource::Literal("target"))
                .unwrap(),
            None
        );
    }
    roles
        .layer(&json!({"permissions":[
            {"action":"webfetch","resource":"https://example.com/*","effect":"ask"},
            {"action":"handoff","resource":"*","effect":"allow"}
        ]}))
        .unwrap();
    assert!(catalog(offered(&roles)).offers_http());
    assert_eq!(
        roles
            .decision("test", "handoff", Resource::Literal("target"))
            .unwrap(),
        Some(Effect::Allow)
    );
    roles
        .layer(&json!({"permissions":[{"action":"webfetch","resource":"**","effect":"deny"}]}))
        .unwrap();
    assert!(!offered(&roles));
}

#[test]
fn recovered_notices_bind_the_synthetic_input_to_the_original_session() {
    use canonic_agent_kit::opencode::api::{Api, Response};
    let doc = super::service::schema(&[
        (
            "session.get",
            "get",
            "/api/session/{sessionID}",
            "",
            false,
            200,
        ),
        (
            "session.synthetic",
            "post",
            "/api/session/{sessionID}/synthetic",
            "",
            true,
            200,
        ),
    ]);
    let api = Api::discover(&doc).unwrap();
    let open = |id: &str| {
        api.open_session(id, |_| {
            Ok(Response {
                status: 200,
                body: Some(json!({"data":{
                    "id":id,"projectID":"p","location":{"directory":"/root"}
                }})),
            })
        })
        .expect("session")
    };
    let job = Job::new("ses_one", "cm_one", "call", Instant::now(), Duration::ZERO).unwrap();
    let background = job.recovery().unwrap();
    let row = json!({"kind":"codemode","id":"cm_one","sessionID":"ses_one","status":"error"});
    assert!(
        background
            .submission(&open("ses_two"), &row, false, "failure", false)
            .is_err()
    );
    let submission = background
        .submission(&open("ses_one"), &row, false, "failure", false)
        .unwrap();
    assert_eq!(submission.request().path, "/api/session/ses_one/synthetic");
    let body = submission.request().body.as_ref().unwrap();
    assert_eq!(body["id"], "msg_one");
    assert_eq!(body["metadata"]["state"], "error");
}
