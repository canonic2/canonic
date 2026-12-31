//! Collect authoritative Claude message IDs for checkpoints. The caller
//! decides whether and when a completed or interrupted turn may be saved.
use super::{
    Invalid,
    sync::Capture,
    tools::{PREFIX, Registry},
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// Private state for one child turn. Discard on a protocol failure.
pub struct Recorder<'a> {
    tools: &'a Registry,
    seen: BTreeSet<String>,
    reply: Vec<Value>,
    last: Option<String>,
    user_messages: BTreeMap<String, String>,
    waiting: Vec<String>,
    synthetic: bool,
    stop: Option<Stop>,
}

/// A process can remain parked while waiting for host tool replies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    Tools,
    Result,
}

/// Bind native IDs to the tool registry without dispatching anything.
pub struct Proposal {
    pub id: String,
    pub wire: String,
    /// A removed tool has no current application name. The host must
    /// refuse it without running it.
    pub original: Option<String>,
}

fn identifier(value: &Value) -> Result<&str, Invalid> {
    value
        .as_str()
        .filter(|id| !id.trim().is_empty() && id.len() <= 1024 && !id.chars().any(char::is_control))
        .ok_or(Invalid)
}

impl<'a> Recorder<'a> {
    #[must_use]
    pub fn new(tools: &'a Registry) -> Self {
        Self {
            tools,
            seen: BTreeSet::new(),
            reply: Vec::new(),
            last: None,
            user_messages: BTreeMap::new(),
            waiting: Vec::new(),
            synthetic: false,
            stop: None,
        }
    }

    /// Follow complete top-level messages on the bound SDK stream.
    /// Call alongside `stream::Turn` when collecting a native checkpoint.
    ///
    /// # Errors
    /// Rejects malformed frames, duplicate call IDs and a disconnected
    /// tool service when the turn requires one.
    pub fn observe(&mut self, frame: &Value) -> Result<Vec<Proposal>, Invalid> {
        if self.stop.is_some() {
            return Err(Invalid);
        }
        match frame["type"].as_str() {
            Some("result") => self.stop = Some(Stop::Result),
            Some("stream_event") if frame.get("parent_tool_use_id") == Some(&Value::Null) => {
                let event = &frame["event"];
                if event["type"] == "message_start" {
                    self.synthetic = event["message"]["model"] == "<synthetic>";
                } else if event["type"] == "message_stop" {
                    if !self.synthetic && !self.waiting.is_empty() {
                        self.stop = Some(Stop::Tools);
                    }
                    self.synthetic = false;
                }
            }
            Some("system")
                if frame["subtype"] == "init" && !self.tools.definitions().is_empty() =>
            {
                let ready = frame["mcp_servers"].as_array().is_some_and(|servers| {
                    servers
                        .iter()
                        .any(|s| s["name"] == "opencode" && s["status"] == "connected")
                });
                if !ready {
                    return Err(Invalid);
                }
            }
            Some("user") if frame["uuid"].is_string() && frame["parent_tool_use_id"].is_null() => {
                if let Some(parts) = frame["message"]["content"].as_array() {
                    let native = identifier(&frame["uuid"])?;
                    for part in parts.iter().filter(|part| part["type"] == "tool_result") {
                        let call = identifier(&part["tool_use_id"])?;
                        if self
                            .user_messages
                            .get(call)
                            .is_some_and(|old| old != native)
                        {
                            return Err(Invalid);
                        }
                        self.user_messages.insert(call.into(), native.into());
                    }
                }
            }
            Some("assistant")
                if frame.get("parent_tool_use_id") == Some(&Value::Null)
                    && frame["error"].is_null()
                    && frame["message"]["model"] != "<synthetic>" =>
            {
                return self.assistant(frame);
            }
            _ => {}
        }
        Ok(Vec::new())
    }

    fn assistant(&mut self, frame: &Value) -> Result<Vec<Proposal>, Invalid> {
        let id = identifier(&frame["uuid"])?;
        if !self.seen.insert(id.into()) {
            return Ok(Vec::new());
        }
        self.last = Some(id.into());
        let mut proposals = Vec::new();
        for part in frame["message"]["content"].as_array().ok_or(Invalid)? {
            if part["type"] == "text" {
                self.reply
                    .push(json!({"type":"text","text":part["text"].as_str().ok_or(Invalid)?}));
                continue;
            }
            if part["type"] != "tool_use" {
                continue;
            }
            let wire = identifier(&part["name"])?;
            if !wire.starts_with(PREFIX) {
                continue;
            }
            let call = identifier(&part["id"])?;
            let original = self.tools.original(wire);
            if let Some(name) = original {
                if self.waiting.len() >= 4096 || self.waiting.iter().any(|item| item == call) {
                    return Err(Invalid);
                }
                self.waiting.push(call.into());
                self.reply
                    .push(json!({"type":"tool-call","toolCallId":call,"toolName":name,
                    "input":part.get("input").ok_or(Invalid)?}));
            }
            proposals.push(Proposal {
                id: call.into(),
                wire: wire.into(),
                original: original.map(str::to_owned),
            });
        }
        Ok(proposals)
    }

    #[must_use]
    pub fn stop(&self) -> Option<Stop> {
        self.stop
    }

    #[must_use]
    pub fn waiting(&self) -> &[String] {
        &self.waiting
    }

    #[must_use]
    pub fn capture<'s>(&'s self, user_id: Option<&'s str>, interrupted: bool) -> Capture<'s> {
        Capture {
            user_id,
            interrupted,
            reply: &self.reply,
            message_id: self.last.as_deref(),
            tool_messages: self
                .user_messages
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect(),
        }
    }
}
