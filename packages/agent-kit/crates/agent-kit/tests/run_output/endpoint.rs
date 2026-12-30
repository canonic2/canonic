//! Isolated turn tools for protocol clients and the installed CLI.
use canonic_agent_kit::dispatch::{
    Binding,
    runs::{
        Phase, Run, Source,
        context::{Context, Contract, Turn},
        output::{Request, Wait},
    },
    t3::tools::{
        DynamicTool,
        turn::{self, Caller, output},
    },
    workflow::{Store, shared::Shared},
};
use canonic_mcp_kit::{
    Catalog, Content, Inbound, ServerInfo, Session, SessionOptions, ToolResult, rpc,
};
use serde_json::{Value, json};
use std::sync::Arc;

pub(super) struct Endpoint {
    session: Session,
    db: Shared,
    run: Run,
    request: Request,
    pub(super) shown: Vec<String>,
}

impl Endpoint {
    pub(super) fn new(state: &tempfile::TempDir) -> Self {
        let mut db = Store::new(state.path().canonicalize().expect("root"))
            .expect("state")
            .shared()
            .expect("private database");
        let run = Run {
            ordinal: 1,
            session: 2,
            source: Source::Task(3),
            phase: Phase::Active,
        };
        let request = Request::new(
            &Binding {
                agent: "sample".into(),
                account: "local".into(),
                workspace: "demo".into(),
                environment: "lab".into(),
            },
            run,
        )
        .expect("request");
        db.transaction(|db|output::register(db,&request,
            &json!({"type":"object","properties":{"color":{"type":"string"}},"required":["color"]}),"Select a color",false)).expect("contract");
        let tools = Catalog::new(vec![
            turn::message_tool("Show a draft"),
            output::tool("Return data"),
        ])
        .expect("catalog");
        Self {
            session: Session::new(Arc::new(tools), SessionOptions::default()),
            db,
            run,
            request,
            shown: Vec::new(),
        }
    }

    pub(super) fn receive(&mut self, frame: Value) -> Option<Value> {
        Some(match self.session.receive_value(frame) {
            Inbound::Initialize { id, .. } => self
                .session
                .accept_initialize(id, &ServerInfo::new("acme", "1")),
            Inbound::Reply(v) => v,
            Inbound::Ignored => return None,
            Inbound::Tool { id, call } => {
                let caller = Caller {
                    thread: "one",
                    provider: "primary",
                    owner: "primary",
                    active: true,
                };
                let result = match call.name.as_str() {
                    turn::MESSAGE => caller.message(&call.arguments, "Draft shown"),
                    output::SUBMIT => {
                        let turn = Turn {
                            run: self.run,
                            fresh: false,
                            message: 40,
                            contract: Contract::Pending,
                        };
                        let context = Context::new(self.run.session, [turn]).expect("live run");
                        let submission = output::Submission {
                            caller: &caller,
                            run: self.run,
                            context: &context,
                            request: &self.request,
                        };
                        submission.submit(
                            &mut self.db,
                            &call.arguments,
                            |_| Ok(Vec::new()),
                            |_, owner| {
                                assert_eq!(owner, self.run);
                                Ok("accepted-run".into())
                            },
                        )
                    }
                    _ => panic!("unexpected call"),
                };
                let result = match result {
                    Ok(value) => ToolResult::structured(value, false),
                    Err(error) => ToolResult::error(vec![Content::text(error.to_string())]),
                };
                assert!(self.session.finish(&id));
                let item=DynamicTool::try_from(json!({"id":format!("item-{id}"),"type":"dynamic_tool","status":"completed",
                    "threadId":caller.thread,"runId":"accepted-run","toolName":call.name,"output":result})).expect("turn item");
                if let Some(text) = item.sent_message() {
                    self.shown.push(text);
                }
                rpc::success(id, json!(result))
            }
            _ => panic!("unexpected MCP frame"),
        })
    }

    pub(super) fn accepted(&mut self) -> Value {
        let Wait::Submitted { run, value } = self
            .db
            .transaction(|db| self.request.wait(db))
            .expect("saved result")
        else {
            panic!("no result")
        };
        assert_eq!(run, self.run.ordinal);
        value
    }
}
