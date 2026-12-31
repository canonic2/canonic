//! Translate Claude Agent SDK events into provider stream parts.
use super::{ID, tools::Registry};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
mod usage;

/// No provider text, account metadata or diagnostic bodies enter errors.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("invalid Claude Agent stream")]
    Protocol,
    #[error("Claude Agent limit reached")]
    Limited { retry_after_ms: Option<u64> },
    #[error("Claude Agent request failed")]
    Failed { status: Option<u16> },
}

#[derive(Default)]
struct Events {
    active: Option<String>,
    hidden: bool,
    blocks: BTreeMap<u64, &'static str>,
    streamed: BTreeSet<String>,
    metadata: Option<Value>,
    tools: bool,
}

#[derive(Default)]
struct Outcome {
    rate: Option<Value>,
    limited: bool,
}

impl Outcome {
    fn check(&self, frame: &Value, now_ms: u64) -> Result<(), Error> {
        let success = frame["subtype"] == "success";
        let status = if success {
            frame["api_error_status"]
                .as_u64()
                .and_then(|n| n.try_into().ok())
        } else {
            None
        };
        if success && frame["is_error"] != true && status.is_none_or(|code: u16| code < 400) {
            return Ok(());
        }
        let rejected = self.rate.as_ref().filter(|v| v["status"] == "rejected");
        if self.limited || (status == Some(429) && rejected.is_some()) {
            let retry_after_ms = rejected
                .and_then(|v| v["resetsAt"].as_u64())
                .filter(|n| *n > 0)
                .and_then(|t| t.checked_mul(1000))
                .map(|t| t.saturating_sub(now_ms));
            return Err(Error::Limited { retry_after_ms });
        }
        Err(Error::Failed { status })
    }
}

/// One response, attached to its exact approved tool registry. Use
/// separate instances for child sessions. Never log the returned parts.
pub struct Turn<'a> {
    registry: &'a Registry,
    events: Events,
    outcome: Outcome,
    ledger: usage::Ledger,
    done: bool,
}

fn identity(value: &Value) -> Result<&str, Error> {
    value
        .as_str()
        .filter(|s| !s.trim().is_empty() && s.len() <= 1024 && !s.chars().any(char::is_control))
        .ok_or(Error::Protocol)
}

fn block(kind: &str, id: &str, metadata: Option<&Value>) -> Value {
    let mut value = json!({"type":kind,"id":id});
    if let Some(meta) = metadata {
        value["providerMetadata"] = meta.clone();
    }
    value
}

fn delta(kind: &str, id: &str, text: &str) -> Value {
    json!({"type":format!("{kind}-delta"),"id":id,"delta":text})
}

fn contents(part: &Value) -> Option<(&'static str, &str)> {
    match part["type"].as_str()? {
        "text" => Some(("text", part["text"].as_str()?)),
        "thinking" => Some(("reasoning", part["thinking"].as_str()?)),
        _ => None,
    }
}

impl<'a> Turn<'a> {
    #[must_use]
    pub fn new(registry: &'a Registry) -> Self {
        Self {
            registry,
            events: Events::default(),
            outcome: Outcome::default(),
            ledger: usage::Ledger::default(),
            done: false,
        }
    }

    /// Supply the host clock as Unix milliseconds for quota estimates.
    /// The returned tool calls are proposals requiring separate admission.
    ///
    /// # Errors
    /// A malformed, failed or exhausted response retires the turn.
    pub fn push(&mut self, frame: &Value, now_ms: u64) -> Result<Vec<Value>, Error> {
        if self.done {
            return Err(Error::Protocol);
        }
        let result = self.read(frame, now_ms);
        if result.is_err() {
            self.done = true;
        }
        result
    }

    fn read(&mut self, frame: &Value, now_ms: u64) -> Result<Vec<Value>, Error> {
        let mut parts = Vec::new();
        match frame["type"].as_str().ok_or(Error::Protocol)? {
            "rate_limit_event" => self.outcome.rate = Some(frame["rate_limit_info"].clone()),
            "result" => {
                self.outcome.check(frame, now_ms)?;
                self.ledger.result(frame)?;
                let reason = frame["stop_reason"].as_str();
                let unified = if reason == Some("max_tokens") {
                    "length"
                } else {
                    "stop"
                };
                parts.push(self.finish(unified, reason)?);
                self.done = true;
            }
            "assistant" if frame.get("parent_tool_use_id") == Some(&Value::Null) => {
                if let Some(code) = frame["error"].as_str().filter(|s| !s.is_empty()) {
                    self.outcome.limited = code == "rate_limit";
                } else if frame["message"]["model"] != "<synthetic>" {
                    self.assistant(frame, &mut parts)?;
                }
            }
            "stream_event" if frame.get("parent_tool_use_id") == Some(&Value::Null) => {
                self.event(&frame["event"], &mut parts)?;
            }
            _ => {}
        }
        Ok(parts)
    }

    fn finish(&self, reason: &str, raw: Option<&str>) -> Result<Value, Error> {
        let mut part = json!({"type":"finish","finishReason":{"unified":reason},"usage":self.ledger.snapshot()?});
        if let Some(raw) = raw {
            part["finishReason"]["raw"] = json!(raw);
        }
        if let Some(rate) = &self.outcome.rate {
            part["providerMetadata"] = json!({(ID):{"rateLimit":rate}});
        }
        Ok(part)
    }

    fn assistant(&mut self, frame: &Value, out: &mut Vec<Value>) -> Result<(), Error> {
        let message = &frame["message"];
        let id = identity(&message["id"])?;
        let uuid = identity(&frame["uuid"])?;
        let session = identity(&frame["session_id"])?;
        let meta = json!({(ID):{"sessionID":session,"messageID":uuid}});
        self.ledger.update(id, &message["usage"])?;
        let blocks = message["content"].as_array().ok_or(Error::Protocol)?;
        for item in blocks {
            if item["type"] != "tool_use" {
                continue;
            }
            let Some(name) = self.registry.original(identity(&item["name"])?) else {
                continue;
            };
            let call = identity(&item["id"])?;
            let input = item.get("input").ok_or(Error::Protocol)?;
            self.events.tools = true;
            out.push(json!({"type":"tool-call","toolCallId":call,"toolName":name,
                "input":input.to_string(),"providerMetadata":meta}));
        }
        if !self.events.streamed.contains(id) {
            for (index, item) in blocks.iter().enumerate() {
                let Some((kind, text)) = contents(item) else {
                    continue;
                };
                let key = format!("{uuid}:{index}");
                out.push(block(&format!("{kind}-start"), &key, None));
                out.push(delta(kind, &key, text));
                out.push(block(
                    &format!("{kind}-end"),
                    &key,
                    (kind == "text").then_some(&meta),
                ));
            }
        }
        self.events.metadata = Some(meta);
        Ok(())
    }

    fn event(&mut self, event: &Value, out: &mut Vec<Value>) -> Result<(), Error> {
        let tag = event["type"].as_str().ok_or(Error::Protocol)?;
        if tag == "message_start" {
            let head = &event["message"];
            self.events.hidden = head["model"] == "<synthetic>";
            self.events.active = None;
            self.events.metadata = None;
            self.events.blocks.clear();
            if !self.events.hidden {
                let id = identity(&head["id"])?;
                self.ledger.update(id, &head["usage"])?;
                self.events.streamed.insert(id.to_owned());
                self.events.active = Some(id.to_owned());
                out.push(json!({"type":"response-metadata","id":id,"modelId":head["model"]}));
            }
            return Ok(());
        }
        if self.events.hidden {
            if tag == "message_stop" {
                self.events.hidden = false;
            }
            return Ok(());
        }
        if tag == "message_stop" {
            self.events.active = None;
            if self.events.tools {
                out.push(self.finish("tool-calls", Some("tool_use"))?);
            }
            return Ok(());
        }
        let id = self.events.active.as_deref().ok_or(Error::Protocol)?;
        if tag == "message_delta" {
            return self.ledger.update(id, &event["usage"]);
        }
        if !tag.starts_with("content_block_") {
            return Ok(());
        }
        let index = event["index"].as_u64().ok_or(Error::Protocol)?;
        let key = format!("{id}:{index}");
        match tag {
            "content_block_start" => {
                if let Some((kind, text)) = contents(&event["content_block"]) {
                    if self.events.blocks.insert(index, kind).is_some() {
                        return Err(Error::Protocol);
                    }
                    out.push(block(&format!("{kind}-start"), &key, None));
                    if !text.is_empty() {
                        out.push(delta(kind, &key, text));
                    }
                }
            }
            "content_block_delta" => {
                let change = &event["delta"];
                let (kind, value) = match change["type"].as_str() {
                    Some("text_delta") => ("text", &change["text"]),
                    Some("thinking_delta") => ("reasoning", &change["thinking"]),
                    _ => return Ok(()),
                };
                if self.events.blocks.get(&index).copied() != Some(kind) {
                    return Err(Error::Protocol);
                }
                let text = value.as_str().ok_or(Error::Protocol)?;
                if kind == "text" || !text.is_empty() {
                    out.push(delta(kind, &key, text));
                }
            }
            "content_block_stop" => {
                if let Some(kind) = self.events.blocks.remove(&index) {
                    out.push(block(
                        &format!("{kind}-end"),
                        &key,
                        self.events.metadata.as_ref(),
                    ));
                }
            }
            _ => {}
        }
        Ok(())
    }
}
