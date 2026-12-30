#![cfg(feature = "opencode")]
use canonic_agent_kit::opencode::{
    api::{
        Api, Error, Request, Response,
        session::{
            Delivery, Session,
            command::{Background, Composer},
            subagent::{Options, Task},
        },
    },
    definitions::Catalog,
};
use serde_json::{Value, json};
#[path = "opencode_commands/invocation.rs"]
mod invocation;
#[path = "fixtures/service.rs"]
mod service;
const ROUTES: &[service::Route] = &[
    ("session.create", "post", "/api/session", "", true, 200),
    (
        "session.get",
        "get",
        "/api/session/{sessionID}",
        "",
        false,
        200,
    ),
    (
        "session.switchAgent",
        "post",
        "/api/session/{sessionID}/agent",
        "",
        true,
        204,
    ),
    (
        "session.switchModel",
        "post",
        "/api/session/{sessionID}/model",
        "",
        true,
        204,
    ),
    (
        "session.prompt",
        "post",
        "/api/session/{sessionID}/prompt",
        "",
        true,
        200,
    ),
];

#[test]
fn native_commands_preflight_reads_and_never_retry_uncertain_delivery() {
    let body = json!({"name":"review","text":"inspect","files":[{"uri":"file:///project/doc"}]});
    let mut routes = ROUTES.to_vec();
    routes.push((
        "session.command",
        "post",
        "/api/session/{sessionID}/command",
        "",
        true,
        204,
    ));
    routes.push((
        "experimental.session.wait",
        "post",
        "/api/experimental/session/{sessionID}/wait",
        "",
        false,
        204,
    ));
    let doc = service::schema(&routes);
    let api = Api::discover(&doc).unwrap();
    let server = Server::new();
    let parent = server.open(&api);
    assert!(
        parent
            .command_turn(body.clone(), |_| panic!("missing read route"))
            .is_err()
    );
    routes.push((
        "session.message.list",
        "get",
        "/api/session/{sessionID}/message",
        "order",
        false,
        200,
    ));
    let doc = service::schema(&routes);
    let api = Api::discover(&doc).unwrap();
    let parent = server.open(&api);
    for fail in 0..=3 {
        let mut calls = 0;
        let output = parent.command_turn(body.clone(), |request| {
            calls += 1;
            let response = match calls {
                1 => {
                    assert_eq!(request.path, "/api/session/ses_parent/command");
                    assert_eq!(request.body.as_ref(), Some(&body));
                    Response {
                        status: 204,
                        body: None,
                    }
                }
                2 => {
                    assert_eq!(request.path, "/api/experimental/session/ses_parent/wait");
                    Response {
                        status: 204,
                        body: None,
                    }
                }
                3 => {
                    assert_eq!(request.query, [("order".into(), "desc".into())]);
                    reply(&json!([]))
                }
                _ => panic!("resubmission"),
            };
            if fail == calls {
                Err(Error::Response)
            } else {
                Ok(response)
            }
        });
        if fail == 0 {
            assert_eq!(output.unwrap()["data"], json!([]));
            assert_eq!(calls, 3);
        } else {
            assert!(output.is_err());
            assert_eq!(calls, fail);
        }
    }
}

fn agents() -> Catalog {
    let mut roles = Catalog::default();
    roles.layer(&json!({
        "agents":{"main":{},"other":{"mode":"primary"},"helper":{"mode":"subagent","model":{"providerID":"a","model":"group/m","variant":"fast"}}},
        "commands":{
            "inspect":{"agent":"helper","subagent":false,"subtask":true,"template":"Inspect @README $1 !`show $2`"},
            "audit":{"agent":"other","subagent":true,"model":"b/review","template":"Audit"},
            "check":{"agent":"other","subagent":true,"template":"Check"}
        }
    })).expect("command fixture");
    roles
}

fn composer() -> Composer<'static> {
    Composer {
        message: "msg_one",
        delivery: Delivery::Queue,
        resume: false,
        attachments: json!({"files":[{"uri":"file:///work/approved.txt"}],"agents":[{"name":"main"}],"skills":[{"id":"skill_one"}]}),
    }
}

fn background() -> Background<'static> {
    Background {
        id: "ses_new",
        title: "Audit",
        max_depth: 1,
    }
}

fn reply(value: &Value) -> Response {
    Response {
        status: 200,
        body: Some(json!({"data":value})),
    }
}

struct Server {
    current: Value,
    child: Value,
    sent: Vec<Request>,
    stale: bool,
}

impl Server {
    fn new() -> Self {
        Self {
            current: json!({"id":"ses_parent","agent":"main","projectID":"p",
                "location":{"directory":"/work"},"model":{"providerID":"local","id":"old"}}),
            sent: vec![],
            child: Value::Null,
            stale: false,
        }
    }

    fn open<'a>(&self, api: &'a Api<'a>) -> Session<'a> {
        api.open_session("ses_parent", |_| Ok(reply(&self.current)))
            .expect("session")
    }

    fn send(&mut self, request: Request) -> Result<Response, Error> {
        if request.method == "GET" && request.path == "/api/session/ses_parent" {
            return Ok(reply(&self.current));
        }
        if request.method == "GET" && request.path == "/api/session/ses_new" {
            return Ok(reply(&self.child));
        }
        let body = request.body.as_ref().ok_or(Error::Parameters)?;
        let response = match request.path.as_str() {
            "/api/session/ses_parent/agent"
            | "/api/session/ses_parent/model"
            | "/api/session/ses_new/agent"
            | "/api/session/ses_new/model" => {
                let key = request.path.rsplit('/').next().ok_or(Error::Parameters)?;
                if !self.stale {
                    let target = if request.path.contains("/ses_new/") {
                        &mut self.child
                    } else {
                        &mut self.current
                    };
                    target[key] = body[key].clone();
                }
                Response {
                    status: 204,
                    body: None,
                }
            }
            "/api/session" => {
                let mut child = body.clone();
                child["location"] = self.current["location"].clone();
                child["projectID"] = self.current["projectID"].clone();
                if child["model"].is_object() && child["model"].get("variant").is_none() {
                    child["model"]["variant"] = "default".into();
                }
                if self.stale {
                    child["model"] = json!({"providerID":"other","id":"m"});
                }
                self.child = child;
                reply(&self.child)
            }
            "/api/session/ses_parent/prompt" | "/api/session/ses_new/prompt" => {
                let session = request.path.split('/').nth(3).ok_or(Error::Parameters)?;
                reply(
                    &json!({"type":"user","id":body["id"],"sessionID":session,"payload":{"text":body["text"]},"delivery":body["delivery"]}),
                )
            }
            _ => return Err(Error::Parameters),
        };
        self.sent.push(request);
        Ok(response)
    }
}

#[test]
fn foreground_switches_before_one_prompt_and_preserves_all_composer_inputs() {
    let doc = service::schema(ROUTES);
    let api = Api::discover(&doc).unwrap();
    let mut server = Server::new();
    let session = server.open(&api);
    let planned = session
        .prepare_command(&agents(), "inspect", "src 1", composer(), None)
        .unwrap();
    let result = planned
        .dispatch(
            |cmd| {
                assert_eq!(cmd.plan().agent, "helper");
                assert_eq!(cmd.plan().blocks().collect::<Vec<_>>(), ["show 1"]);
                assert_eq!(cmd.composer().attachments, composer().attachments);
                assert_eq!(
                    cmd.model(),
                    Some(&json!({"providerID":"a","id":"group/m","variant":"fast"}))
                );
                cmd.background().is_none()
            },
            |block| {
                assert_eq!(block, "show 1");
                Ok("ok".into())
            },
            |journal| journal.message() == "msg_one",
            |r| server.send(r),
        )
        .unwrap();
    assert!(result.child.is_none());
    assert_eq!(result.journal.session(), "ses_parent");
    assert_eq!(server.current["agent"], "helper");
    assert_eq!(server.current["model"]["variant"], "fast");
    assert_eq!(server.sent.len(), 3);
    let prompt = server.sent[2].body.as_ref().unwrap();
    for group in ["files", "agents", "skills"] {
        assert_eq!(prompt[group], composer().attachments[group]);
    }
    assert_eq!(prompt["text"], "Inspect @README src ok");
    assert_eq!(prompt["resume"].as_bool(), Some(false));
    assert_eq!(session.info()["agent"], "main");
}

#[test]
fn forced_primary_child_keeps_parent_and_uses_command_or_inherited_model() {
    let doc = service::schema(ROUTES);
    let api = Api::discover(&doc).unwrap();
    for (name, expected) in [("audit", "review"), ("check", "old")] {
        let mut server = Server::new();
        let session = server.open(&api);
        let planned = session
            .prepare_command(&agents(), name, "", composer(), Some(background()))
            .unwrap();
        let result = planned
            .dispatch(
                |cmd| cmd.background().unwrap().id == "ses_new",
                |_| panic!(),
                |_| true,
                |r| server.send(r),
            )
            .unwrap();
        let child = result.child.unwrap();
        assert_eq!(child.session().info()["agent"], "other");
        assert_eq!(child.session().info()["model"]["variant"], "default");
        assert!(
            server.sent[0].body.as_ref().unwrap()["model"]
                .get("variant")
                .is_none()
        );
        assert_eq!(result.journal.session(), "ses_new");
        assert_eq!(server.sent.len(), 2);
        assert_eq!(
            server.sent[0].body.as_ref().unwrap()["model"]["id"],
            expected
        );
        assert_eq!(
            server.sent[1].body.as_ref().unwrap()["files"],
            composer().attachments["files"]
        );
        assert_eq!(server.current, *session.info());
    }
}

#[test]
fn decline_bad_attachments_stale_state_and_failed_switches_never_send_prompts() {
    let doc = service::schema(ROUTES);
    let api = Api::discover(&doc).unwrap();
    let mut server = Server::new();
    let session = server.open(&api);
    for invalid in [
        json!({"text":"override"}),
        json!({"files":[{}]}),
        json!({"skills":false}),
    ] {
        let input = Composer {
            attachments: invalid,
            ..composer()
        };
        assert!(
            session
                .prepare_command(&agents(), "inspect", "", input, None)
                .is_err()
        );
    }
    assert!(
        session
            .prepare_command(&agents(), "audit", "", composer(), None)
            .is_err()
    );
    let actor = || {
        session
            .prepare_command(&agents(), "inspect", "", composer(), None)
            .unwrap()
    };
    assert!(
        actor()
            .dispatch(|_| false, |_| panic!(), |_| panic!(), |_| panic!())
            .is_err()
    );
    server.current["model"]["id"] = "changed".into();
    assert!(
        actor()
            .dispatch(|_| true, |_| panic!(), |_| panic!(), |r| server.send(r))
            .is_err()
    );
    server.current = session.info().clone();
    server.stale = true;
    assert!(
        actor()
            .dispatch(
                |_| true,
                |_| Ok(String::new()),
                |_| panic!(),
                |r| server.send(r)
            )
            .is_err()
    );
    let child = session
        .prepare_command(&agents(), "audit", "", composer(), Some(background()))
        .unwrap();
    assert!(
        child
            .dispatch(|_| true, |_| panic!(), |_| panic!(), |r| server.send(r))
            .is_err()
    );
    assert!(!server.sent.iter().any(|req| req.path.ends_with("prompt")));
}

#[test]
fn subagent_model_uses_explicit_role_settings_and_checks_the_creation_receipt() {
    let doc = service::schema(ROUTES);
    let api = Api::discover(&doc).unwrap();
    let roles = agents();
    let task = Task::parse(json!({"agent":"helper","description":"Review","prompt":"Go"})).unwrap();
    let options = Options {
        child: "ses_new",
        message: "msg_work",
        max_depth: 1,
        agents: &roles,
    };
    for stale in [true, false] {
        let mut server = Server::new();
        server.stale = stale;
        let session = server.open(&api);
        let result = session.delegate(&task, &options, |_| true, |_| true, |r| server.send(r));
        assert_eq!(result.is_err(), stale);
        assert_eq!(
            server.sent[0].body.as_ref().unwrap()["model"]["variant"],
            "fast"
        );
        assert_eq!(server.sent.len(), if stale { 1 } else { 2 });
    }
}
