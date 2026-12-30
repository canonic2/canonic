//! Native goal reads, stream ordering and command acknowledgement.
#![cfg(all(feature = "opencode", feature = "relay"))]
use canonic_agent_kit::opencode::api::{
    Api, Error, Location, Request, Response,
    events::Event,
    session::{
        Session,
        goals::{Command, State, Status},
    },
};
use serde_json::{Value, json};

#[path = "fixtures/service.rs"]
mod service;

fn schema() -> Value {
    service::schema(&[
        ("session.get", "get", "/session/{sessionID}", "", false, 200),
        (
            "session.message.list",
            "get",
            "/session/{sessionID}/message",
            "order limit",
            false,
            200,
        ),
        (
            "session.command",
            "post",
            "/session/{sessionID}/command",
            "",
            true,
            204,
        ),
        ("command.list", "get", "/command", "location", false, 200),
        (
            "rpc.call",
            "post",
            "/rpc/{rpcID}/{method}",
            "location",
            true,
            200,
        ),
    ])
}

fn ok(body: Value) -> Response {
    Response {
        status: 200,
        body: Some(body),
    }
}
fn scope<'a>(api: &'a Api<'a>, directory: &str, project: &str) -> Location<'a> {
    api.location(None, |_| {
        Ok(ok(json!({"directory":directory,"project":{
            "directory":directory,"id":project,"canonical":directory
        }})))
    })
    .expect("resolved test location")
}
fn session<'a>(api: &'a Api<'a>) -> Session<'a> {
    api.open_session("ses_a", |_| {
        Ok(ok(
            json!({"data":{"id":"ses_a","location":{"directory":"/demo"},"projectID":"p"}}),
        ))
    })
    .expect("confirmed session")
}
fn goal(status: &str) -> Value {
    json!({"objective":"deliver","rounds":3,"status":status,"reason":"pending","future":true})
}
fn change(directory: &str, id: &str, goal: &Value) -> Event {
    Event::parse(json!({"id":"evt_a","created":1,"type":"rpc.opencode.goal.changed","location":{"directory":directory},"data":{"sessionID":id,"goal":goal}})).expect("goal event")
}

#[test]
fn native_reads_require_the_same_server_project_directory_and_version() {
    let schema = schema();
    let api = Api::discover(&schema).unwrap();
    let other = Api::discover(&schema).unwrap();
    let session = session(&api);
    let location = scope(&api, "/demo", "p");
    for version in ["", "2.2.4", "2.2.5-beta.2"] {
        assert!(session.goals(&location, version).is_err());
    }
    for wrong in [
        scope(&other, "/demo", "p"),
        scope(&api, "/demo", "wrong"),
        scope(&api, "/else", "p"),
    ] {
        assert!(session.goals(&wrong, "2.2.5").is_err());
    }
    let mut tracker = session.goals(&location, "2.2.5").unwrap();
    let (read, request) = tracker.read().unwrap();
    assert_eq!(request.method, "POST");
    assert_eq!(request.path, "/rpc/opencode.goal/get");
    assert_eq!(
        request.query,
        [("location[directory]".into(), "/demo".into())]
    );
    assert_eq!(request.body, Some(json!({"input":{"sessionID":"ses_a"}})));
    assert!(tracker.holds_turn());
    assert!(
        tracker
            .finish(read, Ok(ok(json!({"output":goal("active")}))))
            .unwrap()
    );
    let State::Present(snapshot) = tracker.state() else {
        panic!("expected native goal")
    };
    assert_eq!(snapshot.objective, "deliver");
    assert_eq!(snapshot.reason.as_deref(), Some("pending"));
    assert_eq!(snapshot.rounds, 3);
    assert!(tracker.holds_turn());
    let (refresh, _) = tracker.read().unwrap();
    assert!(
        tracker
            .finish(refresh, Ok(ok(json!({"output":goal("paused")}))))
            .unwrap()
    );
    assert!(!tracker.holds_turn());
    assert!(matches!(tracker.state(),State::Present(g) if g.status==Status::Paused));
}

#[test]
fn latest_scoped_observation_wins_even_when_older_requests_fail() {
    let schema = schema();
    let api = Api::discover(&schema).unwrap();
    let session = session(&api);
    let location = scope(&api, "/demo", "p");
    let mut tracker = session.goals(&location, "2.6.7").unwrap();
    let (old, _) = tracker.read().unwrap();
    let (current, _) = tracker.read().unwrap();
    assert!(!tracker.finish(old, Err(Error::Transport)).unwrap());
    assert!(
        !tracker
            .observe(&change("/demo", "ses_b", &Value::Null))
            .unwrap()
    );
    assert!(
        !tracker
            .observe(&change("/other", "ses_a", &Value::Null))
            .unwrap()
    );
    assert!(tracker.holds_turn());
    assert!(
        tracker
            .observe(&change("/demo", "ses_a", &goal("complete")))
            .unwrap()
    );
    assert!(
        !tracker
            .finish(current, Ok(ok(json!({"output":goal("active")}))))
            .unwrap()
    );
    assert!(matches!(tracker.state(),State::Present(g) if g.status==Status::Complete));
    assert!(!tracker.holds_turn());
    let (late, _) = tracker.read().unwrap();
    tracker
        .observe(&change("/demo", "ses_a", &Value::Null))
        .unwrap();
    assert!(!tracker.finish(late, Err(Error::Transport)).unwrap());
    assert!(matches!(tracker.state(), State::Absent));
    let (cleared, _) = tracker.read().unwrap();
    tracker
        .finish(cleared, Ok(ok(json!({"output":null}))))
        .unwrap();
    assert!(matches!(tracker.state(), State::Absent));
}

#[test]
fn invalidation_timeouts_and_failed_refresh_release_without_reporting_absence() {
    let schema = schema();
    let api = Api::discover(&schema).unwrap();
    let session = session(&api);
    let location = scope(&api, "/demo", "p");
    let mut tracker = session.goals(&location, "2.2.5").unwrap();
    for failure in [
        Err(Error::Transport),
        Ok(Response {
            status: 401,
            body: None,
        }),
        Ok(ok(json!({}))),
        Ok(ok(
            json!({"output":{"objective":"x","rounds":-1,"status":"active"}}),
        )),
        Ok(ok(json!({"output":goal("unknown")}))),
    ] {
        tracker
            .observe(&change("/demo", "ses_a", &goal("active")))
            .unwrap();
        let (read, _) = tracker.read().unwrap();
        assert!(tracker.finish(read, failure).is_err());
        assert!(matches!(tracker.state(), State::Unknown));
        assert!(!tracker.holds_turn());
    }
    let (read, _) = tracker.read().unwrap();
    assert!(
        tracker
            .observe(&change("/demo", "ses_a", &json!({})))
            .is_err()
    );
    assert!(
        !tracker
            .finish(read, Ok(ok(json!({"output":null}))))
            .unwrap()
    );
    assert!(matches!(tracker.state(), State::Unknown));
    let (timeout, _) = tracker.read().unwrap();
    drop(timeout);
    assert!(!tracker.holds_turn());
    let (read, _) = tracker.read().unwrap();
    api.invalidate_locations();
    assert!(!tracker.holds_turn());
    assert!(
        tracker
            .finish(read, Ok(ok(json!({"output":null}))))
            .is_err()
    );
    assert!(tracker.read().is_err());
}

fn inventory(data: &Value) -> Response {
    ok(json!({"location":{"directory":"/demo"},"data":data}))
}

fn fetch(request: &Request) -> Result<Response, Error> {
    assert_eq!(request.method, "GET");
    match request.path.as_str() {
        "/command" => {
            assert_eq!(
                request.query,
                [("location[directory]".into(), "/demo".into())]
            );
            Ok(inventory(&json!([{"name":"goal"}])))
        }
        "/session/ses_a/message" => {
            assert_eq!(
                request.query,
                [
                    ("order".into(), "desc".into()),
                    ("limit".into(), "1".into())
                ]
            );
            Ok(ok(
                json!({"data":[{"id":"msg_before","sessionID":"ses_a"}],"cursor":{"previous":"history"}}),
            ))
        }
        _ => Err(Error::Operation),
    }
}

#[test]
fn only_a_redundant_pause_or_clear_accepts_a_native_missing_goal_error() {
    let schema = schema();
    let api = Api::discover(&schema).unwrap();
    let session = session(&api);
    let location = scope(&api, "/demo", "p");
    let mut tracker = session.goals(&location, "2.2.5").unwrap();
    for (command, text, allow) in [
        (Command::Set("a\nb"), "a\nb", false),
        (Command::Resume, "resume", false),
        (Command::Pause, "pause", true),
        (Command::Clear, "clear", true),
    ] {
        let plan = tracker.prepare(command, |r| fetch(&r)).unwrap();
        assert_eq!(plan.before.as_deref(), Some("msg_before"));
        assert_eq!(plan.previous.as_deref(), Some("history"));
        let (request, receipt) = plan.submit().unwrap();
        assert_eq!(request.method, "POST");
        assert_eq!(request.path, "/session/ses_a/command");
        assert_eq!(request.body, Some(json!({"name":"goal","text":text})));
        assert!(
            receipt
                .finish(&Response {
                    status: 204,
                    body: None
                })
                .unwrap()
        );
        for (status, name, tag, message, exact) in [
            (
                500,
                "goal",
                "CommandExecutionError",
                "No goal is set.",
                true,
            ),
            (
                401,
                "goal",
                "CommandExecutionError",
                "No goal is set.",
                false,
            ),
            (
                500,
                "other",
                "CommandExecutionError",
                "No goal is set.",
                false,
            ),
            (500, "goal", "Unrelated", "No goal is set.", false),
            (500, "goal", "CommandExecutionError", "failed", false),
        ] {
            let (_, receipt) = tracker
                .prepare(command, |r| fetch(&r))
                .unwrap()
                .submit()
                .unwrap();
            let result = receipt.finish(&Response {
                status,
                body: Some(json!({"_tag":tag,"command":name,"message":message})),
            });
            if exact && allow {
                assert!(!result.unwrap());
            } else {
                assert!(result.is_err());
            }
        }
    }
}

#[test]
fn no_mutation_without_command_discovery_history_and_a_current_location() {
    let schema = schema();
    let api = Api::discover(&schema).unwrap();
    let session = session(&api);
    let location = scope(&api, "/demo", "p");
    let mut tracker = session.goals(&location, "2.2.5").unwrap();
    for text in [" ", "clear", " pause ", "RESUME"] {
        assert!(
            tracker
                .prepare(Command::Set(text), |_| panic!("unexpected request"))
                .is_err()
        );
    }
    assert!(
        tracker
            .prepare(Command::Pause, |_| Ok(inventory(&json!([]))))
            .is_err()
    );
    for page in [
        json!({"data":[{"id":"msg_b","sessionID":"ses_b"}]}),
        json!({"data":[{"id":"msg_a"},{"id":"msg_b"}]}),
        json!({"data":[{"id":"invalid"}]}),
        json!({"data":[],"cursor":true}),
    ] {
        assert!(
            tracker
                .prepare(Command::Resume, |r| if r.path == "/command" {
                    fetch(&r)
                } else {
                    Ok(ok(page.clone()))
                })
                .is_err()
        );
    }
    let plan = tracker
        .prepare(Command::Pause, |r| {
            if r.path == "/command" {
                fetch(&r)
            } else {
                Ok(ok(json!({"data":[]})))
            }
        })
        .unwrap();
    assert!(plan.before.is_none() && plan.previous.is_none());
    tracker
        .observe(&change("/demo", "ses_a", &goal("active")))
        .unwrap();
    assert!(plan.submit().is_err());
    let plan = tracker.prepare(Command::Pause, |r| fetch(&r)).unwrap();
    location.invalidate();
    assert!(plan.submit().is_err());
}
