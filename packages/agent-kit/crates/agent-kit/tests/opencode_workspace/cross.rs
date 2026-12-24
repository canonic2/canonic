use super::{
    Api, Error, Host, Inspection, Request, Resource, Response, Review, Value, json, reply, service,
    workspace,
};
use canonic_agent_kit::opencode::{
    api::session::{
        Delivery,
        workspace::cross::{self, Claim, Create, Options, Tool},
    },
    definitions::Catalog,
};
use std::collections::BTreeSet;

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
        "session.list",
        "get",
        "/api/session",
        "parentID cursor",
        false,
        200,
    ),
    ("session.create", "post", "/api/session", "", true, 200),
    (
        "session.prompt",
        "post",
        "/api/session/{sessionID}/prompt",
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

fn options(agents: &Catalog) -> Options<'_> {
    Options {
        max_depth: 2,
        max_sessions: 6,
        max_pages: 2,
        create: Some(Create {
            id: "ses_new",
            agents,
            default_agent: "main",
            inherit_model: true,
            inherit_permissions: true,
        }),
        message: Some("msg_first"),
        resume: false,
    }
}

fn catalog() -> Catalog {
    let mut agents = Catalog::default();
    agents.layer(&json!({"agents":{"main":{"mode":"primary"},"worker":{"mode":"subagent"},"secret":{"hidden":true}}})).expect("role configuration");
    agents
}

#[derive(Default)]
struct Peer {
    deny: Option<&'static str>,
    parent: Option<&'static str>,
    wrong: Option<&'static str>,
    reserved: BTreeSet<String>,
    effects: Vec<String>,
    selected: Vec<String>,
    writes: Vec<Value>,
}

impl Peer {
    fn info(&self, id: &str) -> Value {
        let mut row = json!({"id":id,"projectID":"p","location":{"directory":"/root"},
            "permissions":[{"action":"edit","resource":"*","effect":"deny"}],
            "model":{"id":"fallback","providerID":"host"}});
        if id == "ses_actor" {
            if let Some(parent) = self.parent {
                row["parentID"] = parent.into();
            }
        } else if id == "ses_child" || id == "ses_second" {
            row["parentID"] = "ses_peer".into();
        }
        if self.wrong == Some("changed") && id == "ses_peer" {
            // Change the agent during each review, including a fresh attempt.
            row["agent"] = format!("agent-{}", self.effects.len()).into();
        }
        row
    }

    fn read(&self, req: &Request) -> Response {
        if req.path == "/api/session" {
            if req.query.contains(&("parentID".into(), "ses_peer".into())) {
                if req.query.contains(&("cursor".into(), "next".into())) {
                    return reply(&json!({"data":[self.info("ses_second")]}));
                }
                return reply(&json!({"data":[self.info("ses_child")],"cursor":{"next":"next"}}));
            }
            return reply(&json!({"data":[]}));
        }
        let id = req
            .path
            .strip_prefix("/api/session/")
            .expect("session read");
        reply(&json!({"data":self.info(id)}))
    }
}

impl Host for Peer {
    fn approve(&mut self, review: Review<'_>) -> bool {
        let Review::Select { actor, target } = review else {
            return false;
        };
        assert_eq!(actor, "ses_actor");
        self.selected.push(target.into());
        self.deny != Some("select")
    }

    fn resolve(&mut self, base: &str, path: &str) -> Result<String, Error> {
        assert_eq!(base, "/root");
        Ok(if path == "." {
            base.into()
        } else {
            path.into()
        })
    }

    fn inspect(&mut self, _: &Value, _: &Value) -> Result<Inspection, Error> {
        Err(Error::Parameters)
    }

    fn send(&mut self, req: Request) -> Result<Response, Error> {
        if req.method == "GET" {
            return Ok(self.read(&req));
        }
        assert_eq!(req.method, "POST");
        let path = req
            .path
            .strip_prefix("/api/session")
            .expect("session write");
        self.effects.push(path.into());
        if path.ends_with("/interrupt") {
            assert_eq!(req.query, [("resume".into(), "false".into())]);
            if self.wrong == Some("lost") {
                return Err(Error::Transport);
            }
            return Ok(reply(&json!({"interrupted":false})));
        }
        let mut body = req.body.expect("write body");
        self.writes.push(body.clone());
        if path.is_empty() {
            body["projectID"] = "other".into();
            if self.wrong == Some("permissions") {
                body["permissions"] = json!([]);
            }
            return Ok(reply(&json!({"data":body})));
        }
        assert!(path.ends_with("/prompt"));
        if self.wrong == Some("lost") {
            return Err(Error::Transport);
        }
        let target = path.split('/').nth(1).expect("prompt target");
        if self.wrong == Some("origin") {
            body["metadata"] = json!({});
        }
        Ok(reply(
            &json!({"data":{"type":"user","sessionID":target,"id":body["id"],
            "payload":{"text":body["text"],"metadata":body["metadata"]},"delivery":body["delivery"]}}),
        ))
    }
}

impl cross::Host for Peer {
    fn allow(&mut self, review: cross::Review<'_>) -> bool {
        let (check, kind) = match review {
            cross::Review::Create {
                check,
                actor,
                body,
                prompt,
                resume,
            } => {
                assert_eq!(actor["id"], "ses_actor");
                assert_eq!(body["agent"], "main");
                assert!(body.get("parentID").is_none());
                assert!(
                    matches!(check.resource, Resource::Path(path) if path == body["location"]["directory"])
                );
                assert!(!resume);
                assert!(prompt.is_none_or(|p| p == "one\ntwo"));
                (check, "create")
            }
            cross::Review::Prompt {
                check,
                target,
                text,
                delivery,
                ..
            } => {
                assert!(matches!(check.resource,Resource::Literal(id) if target["id"] == id));
                assert_eq!(text, "follow up");
                assert_eq!(delivery, Delivery::Queue);
                (check, "prompt")
            }
            cross::Review::Interrupt { check, target, .. } => {
                assert!(matches!(check.resource,Resource::Literal(id) if target["id"] == id));
                (check, "interrupt")
            }
        };
        assert_eq!(check.action, format!("opencode_session_{kind}"));
        assert_eq!(check.remember, Some("*"));
        self.effects.push(kind.into());
        self.deny != Some(kind)
    }

    fn claim(&mut self, claim: Claim<'_>) -> bool {
        let id = match claim {
            Claim::Prompt(journal) => journal.message(),
            Claim::Create(info) | Claim::Interrupt(info) => info["id"].as_str().expect("claim ID"),
        };
        self.reserved.insert(id.into())
    }

    fn cancel_jobs(&mut self, session: &str) -> Result<(), Error> {
        self.effects.push(format!("cancel:{session}"));
        Ok(())
    }
}

#[test]
fn independent_creation_honors_the_app_and_preserves_multiline_text() {
    let doc = service::schema(ROUTES);
    let api = Api::discover(&doc).unwrap();
    let mut batch = workspace(&api);
    let mut app = Peer::default();
    let agents = catalog();
    let mut opts = options(&agents);
    let args =
        json!({"title":"Topic","directory":"/other","prompt":"one\ntwo","model":"local/a/b#deep"});
    let result = batch
        .run_cross(Tool::Create.path(), &args, &opts, &mut app)
        .unwrap();
    assert_eq!(result, json!({"sessionID":"ses_new","directory":"/other"}));
    assert_eq!(
        app.writes[0]["permissions"],
        app.info("ses_actor")["permissions"]
    );
    assert_eq!(
        app.writes[0]["model"],
        json!({"providerID":"local","id":"a/b","variant":"deep"})
    );
    assert_eq!(
        app.writes[1],
        json!({"id":"msg_first","text":"one\ntwo","delivery":"steer","resume":false,
        "metadata":{"sessionOrigin":{"sessionID":"ses_actor"}}})
    );
    let mut user = app.writes[1].clone();
    user["role"] = "user".into();
    assert_eq!(cross::origin(&user), Some("ses_actor"));
    user["role"] = "assistant".into();
    assert_eq!(cross::origin(&user), None);
    assert_eq!(app.reserved.len(), 2);
    let create = opts.create.as_mut().unwrap();
    create.inherit_permissions = false;
    let mut next = Peer::default();
    batch
        .run_cross(&Tool::Create.direct(), &json!({}), &opts, &mut next)
        .unwrap();
    assert_eq!(next.writes[0]["model"]["id"], "fallback");
    assert!(next.writes[0].get("permissions").is_none());
    assert_eq!(next.writes.len(), 1);
}

#[test]
fn queued_prompts_check_selection_and_never_replay_a_lost_write() {
    let doc = service::schema(ROUTES);
    let api = Api::discover(&doc).unwrap();
    let mut batch = workspace(&api);
    let agents = catalog();
    let opts = options(&agents);
    let args = json!({"sessionID":"ses_peer","text":"follow up","queue":true});
    for (deny, wrong, sent) in [
        (Some("select"), None, 0),
        (Some("prompt"), None, 0),
        (None, Some("changed"), 0),
        (None, Some("origin"), 1),
        (None, Some("lost"), 1),
        (None, None, 1),
    ] {
        let mut app = Peer {
            deny,
            wrong,
            ..Peer::default()
        };
        let result = batch.run_cross(&Tool::Prompt.direct(), &args, &opts, &mut app);
        if wrong.is_none() && deny.is_none() {
            assert_eq!(result.unwrap(), json!({"delivered":true}));
            assert_eq!(app.writes[0]["delivery"], "queue");
        } else {
            assert!(result.is_err());
        }
        assert!(
            batch
                .run_cross(Tool::Prompt.path(), &args, &opts, &mut app)
                .is_err()
        );
        assert_eq!(app.writes.len(), sent);
    }
}

#[test]
fn creation_denies_unknown_settings_unsafe_roles_and_unconfirmed_peers() {
    let doc = service::schema(ROUTES);
    let api = Api::discover(&doc).unwrap();
    let mut batch = workspace(&api);
    let agents = catalog();
    let opts = options(&agents);
    for args in [
        json!({"agent":"worker"}),
        json!({"agent":"secret"}),
        json!({"agent":"absent"}),
        json!({"model":"bad"}),
        json!({"directory":"../escape"}),
        json!({"permissions":[]}),
        json!({"id":"ses_peer"}),
        json!({"prompt":null}),
    ] {
        let mut app = Peer::default();
        assert!(
            batch
                .run_cross(Tool::Create.path(), &args, &opts, &mut app)
                .is_err()
        );
        assert_eq!(app.effects.len(), 0);
    }
    let args = json!({"prompt":"one\ntwo"});
    for (deny, wrong, sent) in [
        (Some("create"), None, 0),
        (None, Some("permissions"), 1),
        (None, Some("lost"), 2),
    ] {
        let mut app = Peer {
            deny,
            wrong,
            ..Peer::default()
        };
        assert!(
            batch
                .run_cross(Tool::Create.path(), &args, &opts, &mut app)
                .is_err()
        );
        assert!(
            batch
                .run_cross(Tool::Create.path(), &args, &opts, &mut app)
                .is_err()
        );
        assert_eq!(app.writes.len(), sent);
        assert_eq!(app.reserved.len(), sent);
    }
}

#[test]
fn depth_and_ancestry_guard_the_caller_and_every_parent() {
    let doc = service::schema(ROUTES);
    let api = Api::discover(&doc).unwrap();
    let mut batch = workspace(&api);
    let agents = catalog();
    let mut opts = options(&agents);
    opts.max_depth = 1;
    let mut app = Peer {
        parent: Some("ses_parent"),
        ..Peer::default()
    };
    for (tool, args) in [
        (Tool::Create, json!({})),
        (
            Tool::Prompt,
            json!({"sessionID":"ses_peer","text":"follow up","queue":true}),
        ),
        (Tool::Interrupt, json!({"sessionID":"ses_actor"})),
        (Tool::Interrupt, json!({"sessionID":"ses_parent"})),
    ] {
        assert!(
            batch
                .run_cross(tool.path(), &args, &opts, &mut app)
                .is_err()
        );
    }
    assert_eq!(app.effects.len(), 0);
}

#[cfg(feature = "opencode-execute")]
#[test]
fn both_tool_sets_register_without_name_collisions() {
    use canonic_agent_kit::opencode::tools::execute;
    let regular = super::Tool::ALL
        .into_iter()
        .map(|tool| tool.definition(tool.path().into()));
    let peers = Tool::ALL
        .into_iter()
        .map(|tool| tool.definition(tool.path().into()));
    let catalog = execute::Catalog::new(regular.chain(peers).collect(), false).unwrap();
    assert_eq!(catalog.direct(false).count(), 8);
    assert_eq!(catalog.nested().count(), 8);
}

#[test]
fn interrupts_drain_jobs_twice_and_follow_only_confirmed_children_across_pages() {
    let doc = service::schema(ROUTES);
    let api = Api::discover(&doc).unwrap();
    let mut batch = workspace(&api);
    let agents = catalog();
    let opts = options(&agents);
    let args = json!({"sessionID":"ses_peer"});
    for (deny, wrong, started) in [
        (Some("interrupt"), None, 0),
        (None, Some("lost"), 1),
        (None, None, 3),
    ] {
        let mut app = Peer {
            deny,
            wrong,
            ..Peer::default()
        };
        let result = batch.run_cross(Tool::Interrupt.path(), &args, &opts, &mut app);
        assert_eq!(result.is_ok(), started == 3);
        assert_eq!(app.reserved.len(), started);
        assert_eq!(app.effects.len(), 1 + started * 3);
        for group in app.effects[1..].as_chunks::<3>().0 {
            let id = group[0].strip_prefix("cancel:").unwrap();
            assert!(app.selected.iter().any(|s| s == id));
            assert_eq!(group[1], format!("/{id}/interrupt"));
            assert_eq!(group[2], group[0]);
        }
    }
}
