#![cfg(feature = "opencode")]
use canonic_agent_kit::opencode::{
    api::{
        Api, Error, Request, Response,
        session::{
            Session,
            subagent::{Claim, Options, Report, Task},
        },
    },
    config::Settings,
    definitions::{Catalog, Resource},
};
use serde_json::{Value, json};
use std::collections::BTreeSet;

#[path = "fixtures/service.rs"]
mod service;

#[path = "opencode_subagent/completion.rs"]
mod completion;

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
        "session.prompt",
        "post",
        "/api/session/{sessionID}/prompt",
        "",
        true,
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
    (
        "session.interrupt",
        "post",
        "/api/session/{sessionID}/interrupt",
        "resume",
        false,
        200,
    ),
];

fn info(id: &str) -> Value {
    let mut value = json!({"id":id,"projectID":"p","location":{"directory":"/work"},
        "agent":"build","time":{"created":1,"updated":2}});
    if id == "ses_child" {
        value["agent"] = "general".into();
        value["parentID"] = "ses_actor".into();
    }
    value
}

fn reply(value: &Value) -> Response {
    Response {
        status: 200,
        body: Some(json!({"data":value})),
    }
}

fn open<'a>(api: &'a Api<'a>, id: &str) -> Session<'a> {
    api.open_session(id, |_| Ok(reply(&info(id))))
        .expect("fixture actor")
}

fn options<'a>(agents: &'a Catalog, message: &'a str) -> Options<'a> {
    Options {
        child: "ses_child",
        message,
        max_depth: 1,
        agents,
    }
}

fn task() -> Task {
    Task::parse(json!({"agent":"general","description":"Inventory","prompt":"List files."}))
        .expect("valid task")
}

#[test]
fn delegation_catalog_includes_dual_mode_roles_and_omits_hidden_ones() {
    let mut roles = Catalog::default();
    roles
        .layer(&json!({"agents":{
            "primary":{"mode":"primary"},
            "dual":{"mode":"all","description":"Review"},
            "helper":{"mode":"subagent"},
            "internal":{"mode":"subagent","hidden":true},
            "disabled":{"mode":"subagent","disabled":true}
        }}))
        .unwrap();
    assert_eq!(
        Task::available(&roles).collect::<Vec<_>>(),
        [("dual", Some("Review")), ("helper", None)]
    );
}

#[derive(Default)]
struct Service {
    writes: Vec<Request>,
    idle: Option<u64>,
    busy: Option<u64>,
    parent: Option<String>,
}

impl Service {
    fn send(&mut self, req: Request) -> Result<Response, Error> {
        let mut child = info("ses_child");
        if let Some(parent) = &self.parent {
            child["parentID"] = parent.as_str().into();
        }
        if let Some(time) = self.idle {
            child["time"]["idle"] = time.into();
            child["outcome"] = "succeeded".into();
        }
        if let Some(time) = self.busy {
            child["time"]["busy"] = time.into();
        }
        let response = match (req.method, req.path.as_str()) {
            ("GET", "/api/session/ses_actor") => return Ok(reply(&info("ses_actor"))),
            ("GET", "/api/session/ses_child") => return Ok(reply(&child)),
            ("POST", "/api/session") => reply(&child),
            ("POST", "/api/session/ses_child/interrupt") => Response {
                status: 200,
                body: Some(json!({"interrupted":true})),
            },
            ("POST", "/api/session/ses_child/prompt" | "/api/session/ses_actor/synthetic") => {
                let input = req.body.as_ref().ok_or(Error::Parameters)?;
                let (id, kind) = if req.path.ends_with("prompt") {
                    ("ses_child", "user")
                } else {
                    ("ses_actor", "synthetic")
                };
                reply(
                    &json!({"id":input["id"],"sessionID":id,"type":kind,"delivery":input["delivery"],
                    "payload":{"text":input["text"],"metadata":input["metadata"]},"time":{"created":10}}),
                )
            }
            _ => return Err(Error::Parameters),
        };
        self.writes.push(req);
        Ok(response)
    }
}

#[test]
fn create_admission_precedes_dispatch_and_followups_join_the_same_child() {
    let doc = service::schema(ROUTES);
    let api = Api::discover(&doc).unwrap();
    let settings = Settings::with_builtin_roles([]).unwrap();
    let actor = open(&api, "ses_actor");
    let mut server = Service::default();
    let mut claims = Vec::new();
    let (child,journal)=actor.delegate(&task(),&options(settings.catalog(),"msg_new"),|t|{
        let check=t.check();
        assert_eq!(check.action,"subagent");
        assert!(matches!(check.resource,Resource::Literal("general")));
        true
    },|claim|{
        match claim{
            Claim::Create{parent,body}=>{
                assert_eq!(parent,"ses_actor");
                assert_eq!(body,&json!({"id":"ses_child","agent":"general","parentID":"ses_actor","title":"Inventory"}));
                claims.push("create");
            }
            Claim::Prompt(journal)=>{
                assert_eq!(journal.message(),"msg_new");
                claims.push("prompt");
            }
            Claim::Result{..}=>panic!(),
        }
        true
    },|r|server.send(r)).unwrap();
    assert_eq!(child.session().id(), "ses_child");
    assert_eq!(journal.session(), "ses_child");
    assert_eq!(claims, ["create", "prompt"]);
    assert_eq!(
        server.writes[1].body,
        Some(json!({"id":"msg_new","text":"List files.","delivery":"queue","resume":true}))
    );
    let mut follow = task();
    follow.session = Some("ses_child".into());
    follow.prompt = "Now check tests.".into();
    server.busy = Some(11);
    actor
        .delegate(
            &follow,
            &options(settings.catalog(), "msg_next"),
            |_| true,
            |claim| matches!(claim, Claim::Prompt(_)),
            |r| server.send(r),
        )
        .unwrap();
    assert_eq!(server.writes.len(), 3);
    assert_eq!(
        server.writes[2].body,
        Some(json!({"id":"msg_next","text":"Now check tests.","delivery":"steer","resume":true}))
    );
}

#[test]
fn primary_agents_deep_nesting_foreign_children_and_reused_creation_keys_cannot_start_work() {
    let doc = service::schema(ROUTES);
    let api = Api::discover(&doc).unwrap();
    let settings = Settings::with_builtin_roles([]).unwrap();
    let actor = open(&api, "ses_actor");
    let mut server = Service::default();
    let config = options(settings.catalog(), "msg_new");
    let mut wrong = task();
    wrong.agent = "build".into();
    assert!(
        actor
            .delegate(&wrong, &config, |_| panic!(), |_| panic!(), |_| panic!())
            .is_err()
    );
    assert!(
        actor
            .delegate(&task(), &config, |_| false, |_| panic!(), |_| panic!())
            .is_err()
    );
    assert!(
        actor
            .delegate(&task(), &config, |_| true, |_| false, |r| server.send(r))
            .is_err()
    );
    let nested = open(&api, "ses_child");
    let deep = Options {
        child: "ses_deeper",
        ..options(settings.catalog(), "msg_new")
    };
    assert!(
        nested
            .delegate(&task(), &deep, |_| true, |_| panic!(), |r| server.send(r))
            .is_err()
    );
    let mut follow = task();
    follow.session = Some("ses_child".into());
    server.parent = Some("ses_other".into());
    assert!(
        actor
            .delegate(&follow, &config, |_| true, |_| panic!(), |r| server.send(r))
            .is_err()
    );
    assert_eq!(server.writes.len(), 0);
}

#[test]
fn only_new_confirmed_idle_rounds_notify_the_parent_with_host_selected_text() {
    let doc = service::schema(ROUTES);
    let api = Api::discover(&doc).unwrap();
    let actor = open(&api, "ses_actor");
    let mut server = Service {
        idle: Some(12),
        busy: Some(13),
        ..Service::default()
    };
    let child = actor
        .child("ses_child", "general", |r| server.send(r))
        .unwrap();
    let mut received = BTreeSet::new();
    let mut admit = |claim: Claim<'_>| {
        let Claim::Result {
            child,
            idle,
            journal,
        } = claim
        else {
            panic!()
        };
        assert_eq!(journal.session(), "ses_actor");
        received.insert((child.to_owned(), idle))
    };
    let first = Report {
        idle: 12,
        received: 10,
        message: "msg_result",
        text: "Approved result",
        resume: false,
    };
    assert!(
        child
            .report(&first, &mut admit, |r| server.send(r))
            .is_err()
    );
    assert_eq!(server.writes.len(), 0);
    server.busy = Some(10);
    child
        .report(&first, &mut admit, |r| server.send(r))
        .unwrap();
    assert!(
        child
            .report(&first, &mut admit, |r| server.send(r))
            .is_err()
    );
    assert_eq!(
        server.writes[0].body,
        Some(json!({"id":"msg_result","text":"Approved result","delivery":"queue","resume":false}))
    );
    let tagged = child.tagged("x < y & z");
    assert_eq!(
        tagged,
        "<subagent sessionID=\"ses_child\">x &lt; y &amp; z</subagent>"
    );
    let second = Report {
        idle: 21,
        received: 14,
        message: "msg_result2",
        text: &tagged,
        resume: true,
    };
    assert!(
        child
            .report(&second, &mut admit, |r| server.send(r))
            .is_err()
    );
    server.idle = Some(21);
    child.report(&second, admit, |r| server.send(r)).unwrap();
    assert_eq!(server.writes.len(), 2);
    assert!(child.interrupt(false, |r| server.send(r)).unwrap());
    server.parent = Some("ses_foreign".into());
    assert!(child.interrupt(true, |r| server.send(r)).is_err());
    assert_eq!(server.writes.len(), 3);
}
