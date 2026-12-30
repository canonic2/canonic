//! Thread queue and user-input tools. Hold the host's target lock while
//! deriving the scope, reading current state and committing a command.
//! The host decides availability, visibility, persistence and delivery.
mod pending;
mod queue;

pub use pending::{Choice, Kind, Question, Reply, Request, Status, normalize, pending};
pub use queue::{Change, Lane, Message, delivery_order, queue};

use super::remote::access::{Action, Modes, Scope, caller::valid};
use crate::{Error, Result};
use canonic_mcp_kit::{Annotations, Tool};
use serde_json::{Value, json};

pub const QUEUE: &str = "t3_queue";
pub const PENDING: &str = "t3_pending_request";

fn invalid() -> Error {
    Error::invalid("Invalid or unavailable thread operation")
}

fn id(value: &Value) -> Result<&str> {
    value.as_str().filter(|v| valid(v)).ok_or_else(invalid)
}

/// An authenticated local caller or a linked display reference. A linked
/// reference never supplies an implicit local target or grants access.
#[derive(Clone, Copy, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Sender<'a> {
    pub thread_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub environment_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<&'a str>,
}

/// Trusted target after routing and visibility checks. Set `environment`
/// only for an explicitly routed target.
pub struct Context<'a> {
    pub scope: &'a Scope<'a>,
    pub caller: Option<Sender<'a>>,
    pub environment: Option<&'a str>,
    pub thread: &'a str,
    pub modes: Modes,
    pub origin: Option<&'a str>,
    pub archived: bool,
    pub native_child: bool,
}

impl Context<'_> {
    fn authorize<'a>(&self, args: &'a Value, fields: &[&str]) -> Result<&'a str> {
        let map = args.as_object().ok_or_else(invalid)?;
        let thread = map.get("threadId").map(id).transpose()?;
        let environment = map.get("environmentId").map(id).transpose()?;
        let local = self
            .caller
            .filter(|s| s.environment_id.is_none() && self.scope.link().is_none());
        if !valid(self.thread)
            || self.caller.is_some_and(|s| {
                !valid(s.thread_id) || s.environment_id.is_some_and(|env| !valid(env))
            })
            || environment != self.environment
            || thread.or(local.map(|s| s.thread_id)) != Some(self.thread)
            || (environment.is_some() && thread.is_none())
            || map.keys().any(|key| {
                !matches!(key.as_str(), "environmentId" | "threadId" | "action")
                    && !fields.contains(&key.as_str())
            })
        {
            return Err(invalid());
        }
        let action = id(&args["action"])?;
        if !matches!(action, "list" | "read") {
            if self.archived {
                return Err(invalid());
            }
            self.scope
                .control(
                    self.modes,
                    self.origin,
                    Action::Send {
                        native_child: self.native_child,
                    },
                )
                .map_err(|_| invalid())?;
        }
        Ok(action)
    }
}

fn tool(name: &str, description: &str, mut fields: Value) -> Tool {
    for key in ["threadId", "environmentId"] {
        fields[key] = json!({"type":"string","minLength":1});
    }
    let mut schema = json!({"type":"object","required":["action"],"additionalProperties":false});
    schema["properties"] = fields;
    Tool::new(name, description, schema).with_annotations(Annotations {
        destructive_hint: Some(true),
        open_world_hint: Some(name == PENDING),
        ..Annotations::default()
    })
}

/// Advertise only tools the application has enabled for this caller.
#[must_use]
pub fn tools() -> [Tool; 2] {
    let string = json!({"type":"string","minLength":1});
    [
        tool(
            QUEUE,
            "List queued messages in delivery order, read, edit text, cancel, reorder before a run (null for last), or steer an active run. Omit threadId for this thread.",
            json!({
                "action":{"enum":["list","read","edit","cancel","reorder","promote_to_steer"]},
                "queuedRunId":string,"text":{"type":"string","maxLength":100_000},
                "beforeRunId":{"anyOf":[string,{"type":"null"}]},"targetRunId":string,
                "cursor":{"type":"integer","minimum":0},"limit":{"type":"integer","minimum":1,"maximum":100}
            }),
        ),
        tool(
            PENDING,
            "List, read or answer pending user questions by question ID. Omit threadId for this thread. Permission requests are excluded.",
            json!({
                "action":{"enum":["list","read","respond"]},"requestId":string,
                "answers":{"type":"object","additionalProperties":true}
            }),
        ),
    ]
}
