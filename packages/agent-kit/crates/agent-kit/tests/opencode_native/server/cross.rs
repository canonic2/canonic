//! Exercise the workspace dispatcher against the authenticated process.
//! Both submissions stay in the real server inbox without starting a turn.
use super::{Api, Error, Request, Response, Server, Value, json};
use canonic_agent_kit::opencode::{
    api::session::{
        Session,
        workspace::{
            self, Inspection, Review,
            cross::{self, Claim, Create, Options, Tool},
        },
    },
    definitions::Catalog,
};
use std::collections::BTreeSet;

struct App<'a> {
    server: &'a Server,
    claimed: BTreeSet<String>,
    drains: usize,
}

impl workspace::Host for App<'_> {
    fn approve(&mut self, review: Review<'_>) -> bool {
        matches!(
            review,
            Review::Select {
                target: "ses_peer",
                ..
            }
        )
    }

    fn resolve(&mut self, base: &str, input: &str) -> Result<String, Error> {
        let root = std::path::Path::new(base);
        workspace::Directories {
            location: root,
            home: None,
            worktrees: &[],
        }
        .resolve(root, input, |_| false)
    }

    fn inspect(&mut self, _: &Value, _: &Value) -> Result<Inspection, Error> {
        Err(Error::Parameters)
    }

    fn send(&mut self, request: Request) -> Result<Response, Error> {
        self.server.call(&request)
    }
}

impl cross::Host for App<'_> {
    fn allow(&mut self, review: cross::Review<'_>) -> bool {
        match review {
            cross::Review::Create { body, resume, .. } => !resume && body["id"] == "ses_peer",
            cross::Review::Prompt { target, resume, .. } => !resume && target["id"] == "ses_peer",
            cross::Review::Interrupt { target, .. } => target["id"] == "ses_peer",
        }
    }

    fn claim(&mut self, claim: Claim<'_>) -> bool {
        let key = match claim {
            Claim::Create(body) => format!("create:{}", body["id"]),
            Claim::Prompt(journal) => journal.message().to_owned(),
            Claim::Interrupt(info) => format!("stop:{}", info["id"]),
        };
        self.claimed.insert(key)
    }

    fn cancel_jobs(&mut self, session: &str) -> Result<(), Error> {
        // Neither pending message can have started a job in this private profile.
        assert_eq!(session, "ses_peer");
        self.drains += 1;
        Ok(())
    }
}

pub(super) fn exercise(server: &Server, api: &Api<'_>, actor: &Session<'_>) {
    let mut workspace = actor.workspace().expect("confirmed workspace");
    let mut app = App {
        server,
        claimed: BTreeSet::new(),
        drains: 0,
    };
    let mut agents = Catalog::default();
    agents
        .layer(&json!({"agents":{"plan":{"mode":"primary"}}}))
        .expect("plan role");
    let mut options = Options {
        max_depth: 1,
        max_pages: 2,
        max_sessions: 4,
        create: Some(Create {
            id: "ses_peer",
            agents: &agents,
            default_agent: "plan",
            inherit_model: false,
            inherit_permissions: false,
        }),
        message: Some("msg_first"),
        resume: false,
    };
    let created = workspace
        .run_cross(
            Tool::Create.path(),
            &json!({"directory":"./unused/..","prompt":"first\nline"}),
            &options,
            &mut app,
        )
        .expect("create and enqueue");
    assert_eq!(created["sessionID"], "ses_peer");
    options.message = Some("msg_followup");
    workspace
        .run_cross(
            &Tool::Prompt.direct(),
            &json!({"sessionID":"ses_peer","text":"second","queue":true}),
            &options,
            &mut app,
        )
        .expect("enqueue");
    let peer = api
        .open_session("ses_peer", |r| server.call(&r))
        .expect("reopen peer");
    let inbox = peer.inbox(|r| server.call(&r)).expect("pending messages");
    assert_eq!(inbox.len(), 2);
    for (id, text, mode) in [
        ("msg_first", "first\nline", "steer"),
        ("msg_followup", "second", "queue"),
    ] {
        let receipt = inbox.iter().find(|i| i["id"] == id).expect("inbox item");
        assert_eq!(receipt["payload"]["text"], text);
        assert_eq!(
            receipt["payload"]["metadata"]["sessionOrigin"]["sessionID"],
            actor.id()
        );
        assert_eq!(receipt["delivery"], mode);
    }
    workspace
        .run_cross(
            Tool::Interrupt.path(),
            &json!({"sessionID":"ses_peer"}),
            &options,
            &mut app,
        )
        .expect("interrupt idle peer");
    assert_eq!(app.drains, 2);
    assert_eq!(app.claimed.len(), 4);
    peer.remove(|r| server.call(&r)).expect("remove peer");
}
