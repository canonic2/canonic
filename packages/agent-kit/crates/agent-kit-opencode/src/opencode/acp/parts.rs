//! Optional projection of reviewed assistant text and reasoning into ACP.
//! Keep one accumulator per turn and source session. Decide which chunks
//! the recipient may see before forwarding an update.
use super::{Error, id};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Eq, PartialEq, Ord, PartialOrd)]
enum Kind {
    Text,
    Thought,
}

impl Kind {
    fn chunk(self, message: &str, ordinal: u64, text: &str) -> Value {
        let (update, key) = match self {
            Self::Text if ordinal == 0 => ("agent_message_chunk", message.to_owned()),
            Self::Text => ("agent_message_chunk", format!("{message}:text:{ordinal}")),
            Self::Thought => (
                "agent_thought_chunk",
                format!("{message}:reasoning:{ordinal}"),
            ),
        };
        json!({"sessionUpdate":update, "messageId":key, "content":{"type":"text", "text":text}})
    }
}

/// Bound both the number of parts (including completed parts) and the
/// total UTF-8 bytes of accepted text in one turn.
pub struct Parts {
    session: String,
    streamed: BTreeMap<(String, Kind, u64), Option<String>>,
    max_count: usize,
    remaining: usize,
}

impl Parts {
    /// # Errors
    /// Refuses empty or invalid source session IDs.
    pub fn new(session: &str, max_parts: usize, max_bytes: usize) -> Result<Self, Error> {
        id(&Value::from(session))?;
        Ok(Self {
            session: session.into(),
            streamed: BTreeMap::new(),
            max_count: max_parts,
            remaining: max_bytes,
        })
    }

    /// Pass each ordered `session.text` or `session.reasoning` delta or
    /// ended event exactly once. Return only new text. A final snapshot
    /// that rewrites a prefix cannot retract chunks already delivered.
    /// Retire this accumulator on cancellation, turn completion or reset.
    ///
    /// # Errors
    /// Refuses malformed, unrelated, oversized or out-of-order events.
    /// A rejected event consumes no capacity.
    pub fn accept(&mut self, event: &Value) -> Result<Option<Value>, Error> {
        let (kind, end) = match event["type"].as_str() {
            Some("session.text.delta") => (Kind::Text, false),
            Some("session.text.ended") => (Kind::Text, true),
            Some("session.reasoning.delta") => (Kind::Thought, false),
            Some("session.reasoning.ended") => (Kind::Thought, true),
            _ => return Err(Error::Invalid),
        };
        let data = &event["data"];
        if id(&data["sessionID"])? != self.session {
            return Err(Error::Scope);
        }
        let message = id(&data["assistantMessageID"])?;
        let ordinal = data["ordinal"]
            .as_u64()
            .filter(|&n| n < (1 << 53))
            .ok_or(Error::Invalid)?;
        let text = data[if end { "text" } else { "delta" }]
            .as_str()
            .ok_or(Error::Invalid)?;
        let key = (message.to_owned(), kind, ordinal);
        let prior = match self.streamed.get(&key) {
            None if self.streamed.len() >= self.max_count => return Err(Error::Limit),
            None => "",
            Some(None) if end => return Ok(None),
            Some(None) => return Err(Error::Scope),
            Some(Some(value)) => value.as_str(),
        };
        let next = if end {
            text.strip_prefix(prior).unwrap_or_default()
        } else {
            text
        };
        self.remaining = self.remaining.checked_sub(next.len()).ok_or(Error::Limit)?;
        if end {
            self.streamed.insert(key, None);
        } else {
            self.streamed
                .entry(key)
                .or_default()
                .get_or_insert_with(String::new)
                .push_str(text);
        }
        Ok((!next.is_empty()).then(|| kind.chunk(message, ordinal, next)))
    }
}

/// Project just the assistant text and reasoning in a stored message.
/// Ordinals count each kind independently. Other part kinds are left
/// to the host. Validate source, message and recipient before replay.
///
/// # Errors
/// Requires an assistant message with valid ID and text parts within
/// the caller's total part count and text byte limits.
pub fn replay(message: &Value, max_parts: usize, max_bytes: usize) -> Result<Vec<Value>, Error> {
    if message["type"] != "assistant" {
        return Err(Error::Scope);
    }
    let key = id(&message["id"])?;
    let parts = message["content"].as_array().ok_or(Error::Invalid)?;
    if parts.len() > max_parts {
        return Err(Error::Limit);
    }
    let mut remaining = max_bytes;
    let (mut said, mut thought) = (0, 0);
    let mut updates = Vec::new();
    for part in parts {
        let (kind, ordinal) = match part["type"].as_str() {
            Some("text") => (Kind::Text, &mut said),
            Some("reasoning") => (Kind::Thought, &mut thought),
            Some(_) => continue,
            None => return Err(Error::Invalid),
        };
        let text = part["text"].as_str().ok_or(Error::Invalid)?;
        remaining = remaining.checked_sub(text.len()).ok_or(Error::Limit)?;
        updates.push(kind.chunk(key, *ordinal, text));
        *ordinal += 1;
    }
    Ok(updates)
}
