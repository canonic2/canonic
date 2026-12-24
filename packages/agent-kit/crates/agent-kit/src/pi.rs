//! Pi RPC over private JSON lines. Use one client per process and discard
//! it after protocol errors or uncertain delivery. No automatic UI responses.
pub mod history;
pub mod models;
pub mod sessions;
pub mod tiers;

use crate::{
    dispatch::context::input::{Commands, Prepared},
    relay::{FRAME_BYTES, Result, error},
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

const LIMIT: usize = 128;

#[derive(Default)]
pub struct Client {
    origin: std::sync::Arc<()>,
    pending: BTreeMap<String, String>,
    questions: BTreeMap<u128, Value>,
    active: bool,
}

/// All fields stay available, including extension notifications and usage.
pub enum Event {
    Response(Value),
    Question { key: u128, request: Value },
    Settled { aborted: bool, record: Value },
    Notification(Value),
}

/// Drive each returned command on the same private process. Other events
/// still belong to the caller, including any extension prompt.
pub enum Progress {
    Send(Value),
    Other(Event),
    Ready,
}

fn busy() -> crate::relay::Error {
    error("pi_busy", "Pi controls require an idle session")
}

fn check_idle(data: &Value) -> Result<()> {
    if data["isStreaming"] != false
        || data["isCompacting"] != false
        || data["pendingMessageCount"].as_u64() != Some(0)
    {
        return Err(busy());
    }
    Ok(())
}

#[derive(Clone, Copy)]
pub enum Answer<'a> {
    Confirm(bool),
    Value(&'a str),
    Cancel,
}

#[derive(Clone, Copy)]
pub enum Input {
    Prompt,
    Steer,
    FollowUp,
}

fn invalid() -> crate::relay::Error {
    error("pi_protocol", "Invalid or unexpected Pi RPC record")
}

fn random() -> Result<u128> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|_| invalid())?;
    Ok(u128::from_be_bytes(bytes))
}

/// Frame a single record for stdin, retaining embedded newlines as JSON escapes.
///
/// # Errors
/// Rejects invalid or oversized records.
pub fn line(record: &Value) -> Result<Vec<u8>> {
    if !record["type"].is_string() {
        return Err(invalid());
    }
    let mut data = serde_json::to_vec(record).map_err(|_| invalid())?;
    if data.len() >= FRAME_BYTES {
        return Err(invalid());
    }
    data.push(b'\n');
    Ok(data)
}

impl Client {
    fn control_event(&mut self, record: Value) -> Result<Event> {
        let event = self.receive(record)?;
        match &event {
            Event::Response(_) if !self.idle() => Err(busy()),
            Event::Response(reply) if reply["success"] != true => {
                Err(error("pi_refused", "Pi refused the requested operation"))
            }
            Event::Notification(frame)
                if matches!(
                    frame["type"].as_str(),
                    Some("agent_start" | "auto_retry_start" | "auto_compaction_start")
                ) =>
            {
                Err(busy())
            }
            _ => Ok(event),
        }
    }

    /// The binding from one child cannot be reused on another. Set model,
    /// tool policy, storage, environment and cwd on the trusted command.
    ///
    /// # Errors
    /// Returns the native launch error if spawning fails.
    #[cfg(feature = "sessions")]
    pub fn spawn(
        mut command: std::process::Command,
    ) -> std::result::Result<(Self, crate::sessions::NativeProcess), crate::sessions::Error> {
        command.args(["--mode", "rpc"]);
        Ok((
            Self::default(),
            crate::sessions::NativeProcess::spawn(command.into())?,
        ))
    }

    /// For any reviewed RPC command, including model, thinking, compaction,
    /// session, history, fork, queue and extension operations.
    ///
    /// # Errors
    /// Refuses reserved keys, capacity overflow or invalid command names.
    pub fn command(&mut self, name: &str, mut fields: Value) -> Result<Value> {
        if self.pending.len() >= LIMIT
            || name.is_empty()
            || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            || name == "extension_ui_response"
            || !fields.is_object()
            || fields.get("type").is_some()
            || fields.get("id").is_some()
        {
            return Err(invalid());
        }
        let id = format!("{:032x}", random()?);
        if self.pending.contains_key(&id) {
            return Err(invalid());
        }
        fields["type"] = json!(name);
        fields["id"] = json!(id);
        line(&fields)?;
        self.pending.insert(id, name.into());
        Ok(fields)
    }

    /// # Errors
    /// Requires text or at least one native image block and available capacity.
    pub fn input(&mut self, kind: Input, message: &str, images: &[Value]) -> Result<Value> {
        if message.is_empty() && images.is_empty() {
            return Err(invalid());
        }
        let mut fields = json!({"message":message});
        if !images.is_empty() {
            if images.iter().any(|v| {
                v["type"] != "image" || !v["mimeType"].is_string() || !v["data"].is_string()
            }) {
                return Err(invalid());
            }
            fields["images"] = json!(images);
        }
        self.command(
            match kind {
                Input::Prompt => "prompt",
                Input::Steer => "steer",
                Input::FollowUp => "follow_up",
            },
            fields,
        )
    }

    /// Prepare an ordinary prompt and, only for a nonempty history prefix,
    /// an explicitly authorized Pi extension command carrying its UTF-16
    /// length and the total UTF-16 length. Use an idle, trusted extension
    /// session with the one-shot inline context protocol. Recheck the
    /// current menu and serialize writes to this process. Send the records
    /// in order without interleaving and correlate both replies. Discard
    /// the process on partial delivery or an unhandled marker.
    ///
    /// # Errors
    /// Refuses a busy client, ambiguous or missing marker, command with
    /// images, or invalid input. Neither request becomes pending on error.
    pub fn inline_prompt(
        &mut self,
        input: &Prepared,
        images: &[Value],
        commands: &Commands,
        marker: &str,
    ) -> Result<Vec<Value>> {
        if !self.idle() {
            return Err(busy());
        }
        if input.is_command() && !images.is_empty() {
            return Err(invalid());
        }
        if input.history().is_empty() {
            return Ok(vec![self.input(Input::Prompt, input.text(), images)?]);
        }
        if !commands.extension(marker) {
            return Err(invalid());
        }
        let prefix = input.history().encode_utf16().count();
        let total = prefix + input.message().encode_utf16().count();
        let hint = self.input(Input::Prompt, &format!("/{marker} {prefix} {total}"), &[])?;
        match self.input(Input::Prompt, input.text(), images) {
            Ok(prompt) => Ok(vec![hint, prompt]),
            Err(cause) => {
                self.pending.clear();
                Err(cause)
            }
        }
    }

    /// True only when there is no command awaiting a receipt, pending dialog
    /// or automatic work. A low-level agent end can be followed by retries.
    #[must_use]
    pub fn idle(&self) -> bool {
        !self.active && self.pending.is_empty() && self.questions.is_empty()
    }

    /// # Errors
    /// Rejects unmatched or repeated replies, duplicate live dialogs and bad frames.
    pub fn receive(&mut self, record: Value) -> Result<Event> {
        line(&record)?;
        match record["type"].as_str().ok_or_else(invalid)? {
            "response" => {
                let id = record["id"].as_str().ok_or_else(invalid)?;
                let command = self.pending.get(id).ok_or_else(invalid)?;
                if record["command"].as_str() != Some(command.as_str()) {
                    return Err(invalid());
                }
                if record["success"].as_bool().ok_or_else(invalid)?
                    && matches!(command.as_str(), "prompt" | "steer" | "follow_up")
                {
                    match record["data"]["disposition"].as_str() {
                        Some("handled") => {}
                        Some("started" | "queued") => self.active = true,
                        _ => return Err(invalid()),
                    }
                }
                self.pending.remove(id);
                Ok(Event::Response(record))
            }
            "agent_start" => {
                self.active = true;
                Ok(Event::Notification(record))
            }
            "agent_settled" => {
                let aborted = record["aborted"].as_bool().ok_or_else(invalid)?;
                self.active = false;
                Ok(Event::Settled { aborted, record })
            }
            "extension_ui_request"
                if matches!(
                    record["method"].as_str(),
                    Some("confirm" | "input" | "editor" | "select")
                ) =>
            {
                let key = random()?;
                if !record["id"].is_string()
                    || self.questions.len() >= LIMIT
                    || self.questions.contains_key(&key)
                    || self.questions.values().any(|r| r["id"] == record["id"])
                {
                    return Err(invalid());
                }
                self.questions.insert(key, record.clone());
                Ok(Event::Question {
                    key,
                    request: record,
                })
            }
            _ => Ok(Event::Notification(record)),
        }
    }

    /// Submit one host-authorized answer. It has no command receipt.
    ///
    /// # Errors
    /// Rejects unknown keys, incompatible answers and unoffered choices.
    pub fn answer(&mut self, key: u128, answer: Answer<'_>) -> Result<Value> {
        let request = self.questions.get(&key).ok_or_else(invalid)?;
        let mut reply = json!({"type":"extension_ui_response","id":request["id"]});
        match (request["method"].as_str(), answer) {
            (_, Answer::Cancel) => reply["cancelled"] = json!(true),
            (Some("confirm"), Answer::Confirm(value)) => reply["confirmed"] = json!(value),
            (Some("input" | "editor" | "select"), Answer::Value(value)) => {
                if request["method"] == "select"
                    && !request["options"]
                        .as_array()
                        .is_some_and(|a| a.iter().any(|v| v == value))
                {
                    return Err(invalid());
                }
                reply["value"] = json!(value);
            }
            _ => return Err(invalid()),
        }
        line(&reply)?;
        self.questions.remove(&key);
        Ok(reply)
    }
}
