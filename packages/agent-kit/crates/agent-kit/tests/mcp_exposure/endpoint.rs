//! Private server exercised by both Agent Kit and native Claude clients.
use canonic_agent_kit::{
    mcp::{
        Changes, Wire,
        exposure::{self, Audience, Exposure, Mode},
    },
    relay,
};
use canonic_mcp_kit::{
    Catalog, Inbound, ModernOptions, ServerInfo, Session, SessionOptions, Tool, ToolResult, rpc,
};
use serde_json::{Value, json};
use std::sync::Arc;

pub(super) const SET: &str = "record_set";
pub(super) const LIST: &str = "record_list";
pub(super) const DELETE: &str = "record_delete";

pub(super) struct Endpoint {
    session: Session,
    pub(super) record: Option<String>,
    pub(super) calls: Vec<String>,
    pub(super) changes: Changes,
    audience: Audience<'static>,
    exposure: Exposure,
}

impl Endpoint {
    pub(super) fn open(mode: Mode) -> Self {
        let mut tools = vec![
            Tool::new(
                SET,
                "Store a record",
                json!({"type":"object","properties":{"title":{"type":"string"}},"required":["title"],"additionalProperties":false}),
            ),
            Tool::new(
                LIST,
                "Read a record",
                json!({"type":"object","properties":{},"additionalProperties":false}),
            ),
            Tool::new(
                DELETE,
                "Clear a record",
                json!({"type":"object","properties":{},"additionalProperties":false}),
            ),
        ];
        tools.extend(exposure::tools());
        let catalog = Catalog::new(tools).expect("record catalog");
        let options = SessionOptions {
            modern: Some(ModernOptions::new(ServerInfo::new("acme", "1"))),
            ..SessionOptions::default()
        };
        Self {
            session: Session::new(Arc::new(catalog), options),
            record: None,
            calls: Vec::new(),
            changes: Changes::default(),
            exposure: Exposure::default(),
            audience: Audience::new("instance-a", mode, &[]),
        }
    }

    pub(super) fn receive(&mut self, frame: Value) -> Option<Value> {
        let (notice, event) = self
            .exposure
            .receive(&mut self.session, self.audience, None, frame);
        if let Some(notice) = notice {
            self.changes
                .record(notice["method"].as_str().expect("method"));
        }
        match event {
            Inbound::Initialize { id, .. } => Some(self.audience.accept_initialize(
                &mut self.session,
                id,
                &ServerInfo::new("acme", "1"),
            )),
            Inbound::Reply(reply) => Some(reply),
            Inbound::Ignored => None,
            Inbound::Tool { id, call } => {
                let content = match call.name.as_str() {
                    SET => {
                        self.record =
                            Some(call.arguments["title"].as_str().expect("title").to_owned());
                        json!({"saved":self.record})
                    }
                    LIST => json!({"current":self.record}),
                    DELETE => json!({"cleared":self.record.take()}),
                    _ => panic!("unknown tool"),
                };
                self.calls.push(call.name);
                assert!(self.session.finish(&id));
                let output = ToolResult::structured(content, false);
                Some(rpc::success(id, json!(output)))
            }
            _ => panic!("unexpected inbound request"),
        }
    }
}

impl Wire for Endpoint {
    fn take_changes(&mut self) -> Changes {
        std::mem::take(&mut self.changes)
    }

    fn exchange(&mut self, frame: Value) -> relay::Result<Option<Value>> {
        Ok(self.receive(frame))
    }
}
