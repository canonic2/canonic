#![cfg(feature = "opencode")]
use canonic_agent_kit::opencode::{
    api::{Api, Response, session::Session},
    definitions::Resource,
    tools::question::{Form, State},
};
use serde_json::{Value, json};

#[path = "fixtures/service.rs"]
mod service;

const ROUTES: &[service::Route] = &[
    (
        "session.get",
        "get",
        "/api/session/{sessionID}",
        "",
        false,
        200,
    ),
    (
        "session.form.create",
        "post",
        "/api/session/{sessionID}/form",
        "",
        true,
        200,
    ),
    (
        "session.form.get",
        "get",
        "/api/session/{sessionID}/form/{formID}",
        "",
        false,
        200,
    ),
    (
        "session.form.cancel",
        "delete",
        "/api/session/{sessionID}/form/{formID}",
        "message",
        false,
        204,
    ),
    (
        "session.form.reply",
        "post",
        "/api/session/{sessionID}/form/{formID}/reply",
        "",
        true,
        204,
    ),
];

fn ok(value: &Value) -> Response {
    Response {
        status: 200,
        body: Some(json!({"data":value})),
    }
}

fn open<'a>(api: &'a Api<'a>) -> Session<'a> {
    api.open_session("ses_1", |_| {
        Ok(ok(
            &json!({"id":"ses_1","location":{"directory":"/work"},"projectID":"p"}),
        ))
    })
    .expect("session fixture")
}

fn prompt() -> Value {
    json!({"questions":[
        {"header":"Where","question":"Which target?","options":[{"label":"Worktree","description":"Separate branch"}]},
        {"header":"What","question":"Select changes","multiple":true,"options":[{"label":"Docs"},{"label":"Code"}]}
    ]})
}

fn form(session: &str) -> Form {
    Form::new(session, "frm_one", "Scope", prompt()).expect("question fixture")
}

fn info(form: &Form) -> Value {
    let mut info = form.body().clone();
    info["sessionID"] = form.session().into();
    info
}

#[test]
fn presenting_requires_an_interactive_client_an_approved_request_and_matching_receipt() {
    let doc = service::schema(ROUTES);
    let api = Api::discover(&doc).unwrap();
    let session = open(&api);
    let batch = form("ses_1");
    assert!(
        session
            .ask(&batch, false, |_| panic!(), |_| panic!())
            .is_err()
    );
    assert!(
        session
            .ask(&form("ses_2"), true, |_| panic!(), |_| panic!())
            .is_err()
    );
    assert!(session.ask(&batch, true, |_| false, |_| panic!()).is_err());
    session
        .ask(
            &batch,
            true,
            |shown| {
                let check = shown.check();
                assert_eq!(check.action, "question");
                assert!(matches!(check.resource, Resource::Literal("*")));
                true
            },
            |req| {
                assert_eq!(req.path, "/api/session/ses_1/form");
                let body = req.body.unwrap();
                assert_eq!(body["fields"][0]["type"], "string");
                assert_eq!(body["fields"][1]["type"], "multiselect");
                assert_eq!(body["fields"][0]["custom"], true);
                assert_eq!(body["fields"][1]["custom"], true);
                assert_eq!(body["fields"][1]["options"][0]["value"], "Docs");
                assert_eq!(&body, batch.body());
                Ok(ok(&info(&batch)))
            },
        )
        .unwrap();
    let mut wrong = info(&batch);
    wrong["fields"][1]["description"] = "Different".into();
    assert!(
        session
            .ask(&batch, true, |_| true, |_| Ok(ok(&wrong)))
            .is_err()
    );
}

#[test]
fn selection_validation_precedes_transport_and_preserves_free_text_in_question_order() {
    let doc = service::schema(ROUTES);
    let api = Api::discover(&doc).unwrap();
    let session = open(&api);
    let batch = form("ses_1");
    for invalid in [
        json!({"q1":["Docs"]}),
        json!({"q0":"Worktree","q1":[]}),
        json!({"q0":"A","q1":["Docs","Docs"]}),
        json!({"q0":["Worktree"],"q1":["Docs"]}),
        json!({"q0":" ","q1":["Docs"]}),
        json!({"q0":"A","q1":"Code"}),
        json!({"q0":"A","q1":["Code"],"q2":"X"}),
    ] {
        assert!(
            session
                .answer(&batch, Some(&invalid), |_| panic!())
                .is_err()
        );
    }
    let answer = json!({"q1":["Code","new tests"],"q0":"Here "});
    let mut detail = info(&batch);
    detail["state"] = json!({"status":"pending"});
    let mut calls = Vec::new();
    session
        .answer(&batch, Some(&answer), |req| {
            calls.push(req.method.to_owned());
            if req.method == "GET" {
                return Ok(ok(&detail));
            }
            assert_eq!(req.path, "/api/session/ses_1/form/frm_one/reply");
            assert_eq!(req.body, Some(json!({"answer":answer})));
            Ok(Response {
                status: 204,
                body: None,
            })
        })
        .unwrap();
    assert_eq!(calls, ["GET", "GET", "POST"]);
    detail["state"] = json!({"status":"answered","answer":answer});
    let restored = form("ses_1");
    let state = session.question(&restored, |_| Ok(ok(&detail))).unwrap();
    let State::Answered(selections) = state else {
        panic!();
    };
    assert_eq!(selections, [vec!["Here "], vec!["Code", "new tests"]]);
    assert!(
        session
            .answer(&restored, None, |req| {
                assert_eq!(req.method, "GET");
                Ok(ok(&detail))
            })
            .is_err()
    );
}

#[test]
fn changed_questions_stop_delivery_and_dismissal_restores_as_cancelled() {
    let doc = service::schema(ROUTES);
    let api = Api::discover(&doc).unwrap();
    let session = open(&api);
    let batch = form("ses_1");
    let mut detail = info(&batch);
    detail["state"] = json!({"status":"pending"});
    assert!(matches!(
        session.question(&batch, |_| Ok(ok(&detail))),
        Ok(State::Pending)
    ));
    let mut stale = detail.clone();
    stale["metadata"] = json!({"source":"other"});
    assert!(batch.observe(&stale).is_err());
    let snapshots = [&detail, &stale];
    let mut pending = snapshots.iter().copied();
    assert!(
        session
            .answer(&batch, None, |req| {
                assert_eq!(req.method, "GET");
                Ok(ok(pending.next().unwrap()))
            })
            .is_err()
    );
    assert_eq!(pending.len(), 0);
    let mut cancelled = false;
    session
        .answer(&batch, None, |req| {
            if req.method == "GET" {
                return Ok(ok(&detail));
            }
            assert_eq!(req.method, "DELETE");
            assert_eq!(req.path, "/api/session/ses_1/form/frm_one");
            assert!(req.body.is_none());
            cancelled = true;
            Ok(Response {
                status: 204,
                body: None,
            })
        })
        .unwrap();
    assert!(cancelled);
    detail["state"] = json!({"status":"cancelled"});
    assert!(matches!(batch.observe(&detail), Ok(State::Cancelled)));
    detail["sessionID"] = "ses_other".into();
    assert!(batch.observe(&detail).is_err());
}

#[test]
fn ambiguous_choices_empty_batches_and_invalid_identities_are_rejected() {
    let mut duplicate = prompt();
    duplicate["questions"][1]["options"][1]["label"] = "Docs".into();
    for input in [
        duplicate,
        json!({"questions":[]}),
        json!({"questions":[{"question":"A","header":"B","multiple":false}]}),
    ] {
        assert!(Form::new("ses_a", "frm_one", "Title", input).is_err());
    }
    assert!(Form::new("ses_a", "frm_../other", "Title", prompt()).is_err());
}
