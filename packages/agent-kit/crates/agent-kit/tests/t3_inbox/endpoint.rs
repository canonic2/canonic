//! A host that applies queue changes and saves admitted answer commands.
use canonic_agent_kit::{
    dispatch::t3::{
        inbox::{self, Context, Kind, Lane, Message, PENDING, QUEUE, Request, Sender, Status},
        policy::Mode,
        remote::access::{Access, Grant, Interaction, Modes, Scope},
    },
    mcp::Wire,
    relay,
};
use canonic_mcp_kit::{
    Catalog, Inbound, ModernOptions, ServerInfo, Session, SessionOptions, ToolResult, rpc,
};
use serde_json::{Value, json};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

pub(super) fn grant(access: Access) -> Grant {
    Grant::new(access, None, Instant::now() + Duration::from_secs(60))
}

pub(super) fn context<'a>(scope: &'a Scope<'a>) -> Context<'a> {
    Context {
        scope,
        thread: "one",
        caller: Some(Sender {
            thread_id: "one",
            environment_id: None,
            title: None,
        }),
        environment: None,
        origin: None,
        modes: Modes {
            runtime: Mode::Auto,
            interaction: Interaction::Default,
        },
        archived: false,
        native_child: false,
    }
}

pub(super) fn message(run: &str, ordinal: u64, requested_ms: u64, lane: Lane) -> Message {
    Message {
        run: run.into(),
        ordinal,
        position: None,
        requested_ms,
        lane,
        text: "original".into(),
        attachments: Vec::new(),
        held: false,
    }
}

pub(super) fn requests() -> Vec<Request> {
    let questions = serde_json::from_value(json!([{
        "id":"0","header":"Choice","question":"Choose a color","required":true,
        "options":[{"label":"Green","description":"Leaf","value":"green","preview":"sample"}],
        "multiSelect":false,"allowCustomAnswer":true,"initialAnswer":"blue",
        "private":"secret"
    }]))
    .expect("questions");
    vec![
        Request {
            id: "allow".into(),
            kind: Kind::Approval,
            status: Status::Pending,
        },
        Request {
            id: "ask".into(),
            kind: Kind::UserInput {
                item_request_id: "ask".into(),
                questions,
            },
            status: Status::Pending,
        },
        Request {
            id: "old".into(),
            kind: Kind::UnloadedInput,
            status: Status::Withdrawn,
        },
    ]
}

pub(super) struct Endpoint {
    session: Session,
    grant: Grant,
    pub(super) queue: Vec<Message>,
    pub(super) requests: Vec<Request>,
    pub(super) commands: Vec<Value>,
}

impl Endpoint {
    pub(super) fn new() -> Self {
        let tools = Catalog::new(inbox::tools().to_vec()).expect("tools");
        let options = SessionOptions {
            modern: Some(ModernOptions::new(ServerInfo::new("acme", "1"))),
            ..SessionOptions::default()
        };
        Self {
            session: Session::new(Arc::new(tools), options),
            grant: grant(Access::Write(Mode::Auto)),
            queue: vec![
                message("first", 1, 3, Lane::Message),
                message("second", 2, 4, Lane::Message),
            ],
            requests: requests(),
            commands: Vec::new(),
        }
    }
}

impl Wire for Endpoint {
    fn exchange(&mut self, frame: Value) -> relay::Result<Option<Value>> {
        let response = match self.session.receive_value(frame) {
            Inbound::Initialize { id, .. } => self
                .session
                .accept_initialize(id, &ServerInfo::new("acme", "1")),
            Inbound::Reply(v) => v,
            Inbound::Ignored => return Ok(None),
            Inbound::Tool { id, call } => {
                let scope = self
                    .grant
                    .scope(Instant::now(), None, None)
                    .expect("live grant");
                let caller = context(&scope);
                let result = match call.name.as_str() {
                    QUEUE => inbox::queue(
                        &caller,
                        &mut self.queue,
                        Some("active"),
                        &call.arguments,
                        |_| Ok(21),
                    ),
                    PENDING => {
                        inbox::pending(&caller, &mut self.requests, &call.arguments, |reply| {
                            self.commands.push(reply.command("cmd-1"));
                            Ok(22)
                        })
                    }
                    _ => panic!("unregistered operation"),
                };
                assert!(self.session.finish(&id));
                let result = match result {
                    Ok(v) => ToolResult::structured(v, false),
                    Err(_) => ToolResult::structured(json!({"code":"invalid_request"}), true),
                };
                rpc::success(id, json!(result))
            }
            _ => panic!("unexpected frame"),
        };
        Ok(Some(response))
    }
}
