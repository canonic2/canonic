//! Append host-approved material to Codex's model-visible thread history.
//! No prompt, annotation or prior item is selected implicitly.
use crate::relay::{self, FRAME_BYTES, Result, error};
use canonic_agent_kit_context::selection::{Passage, Selection};
use serde_json::{Value, json};

fn invalid() -> relay::Error {
    error("codex_history", "Invalid or excessive Codex history input")
}

/// A host-rendered historical message. These roles cannot impart developer
/// authority to an imported message or an untrusted attachment.
pub enum Message {
    User(String),
    Assistant(String),
}

impl Message {
    fn item(self) -> Result<Value> {
        let (role, kind, text) = match self {
            Self::User(text) => ("user", "input_text", text),
            Self::Assistant(text) => ("assistant", "output_text", text),
        };
        if text.trim().is_empty() || text.len() >= FRAME_BYTES {
            return Err(invalid());
        }
        Ok(json!({"type":"message","role":role,"content":[{"type":kind,"text":text}]}))
    }
}

/// A single reviewed history write. Private material. Do not retry a write
/// if the app-server may already have received it.
#[derive(Clone)]
pub struct Injection {
    items: Vec<Value>,
    bytes: usize,
}

impl Injection {
    /// Render only entries from the caller's authorized selection. The host
    /// chooses how to represent attached notes, activity and summaries. A
    /// supplied introduction is a separate user item, before the selection.
    ///
    /// # Errors
    /// Fails on empty or oversized batches. The budget covers the encoded
    /// items array including annotations, escaping and native structure.
    pub fn from_selection(
        selected: &Selection<'_>,
        introduction: Option<String>,
        budget: usize,
        mut render: impl FnMut(&Passage<'_>) -> Result<Option<Message>>,
    ) -> Result<Self> {
        let mut batch = Self::empty();
        if let Some(text) = introduction {
            batch.push(Message::User(text).item()?, budget)?;
        }
        for passage in selected.passages() {
            if let Some(message) = render(passage)? {
                batch.push(message.item()?, budget)?;
            }
        }
        batch.finish()
    }

    /// Supply trusted native Responses items directly. Inspect all roles
    /// and item payloads before using this entry point.
    ///
    /// # Errors
    /// Rejects missing item types, empty batches, more than 1024 items or
    /// excess encoded bytes. Includes the array delimiters and separators.
    pub fn native(items: Vec<Value>, budget: usize) -> Result<Self> {
        let mut batch = Self::empty();
        for item in items {
            batch.push(item, budget)?;
        }
        batch.finish()
    }

    fn empty() -> Self {
        Self {
            items: Vec::new(),
            bytes: 2,
        }
    }

    fn push(&mut self, item: Value, budget: usize) -> Result<()> {
        if self.items.len() >= 1024 || item["type"].as_str().is_none_or(|s| s.trim().is_empty()) {
            return Err(invalid());
        }
        let bytes = serde_json::to_vec(&item).map_err(|_| invalid())?.len();
        self.bytes = self
            .bytes
            .saturating_add(bytes)
            .saturating_add(usize::from(!self.items.is_empty()));
        if self.bytes > budget || self.bytes >= FRAME_BYTES {
            return Err(invalid());
        }
        self.items.push(item);
        Ok(())
    }

    fn finish(self) -> Result<Self> {
        if self.items.is_empty() {
            return Err(invalid());
        }
        Ok(self)
    }

    /// Review the exact private items before handing them to a connection.
    #[must_use]
    pub fn items(&self) -> &[Value] {
        &self.items
    }

    #[must_use]
    pub fn encoded_bytes(&self) -> usize {
        self.bytes
    }

    /// # Errors
    /// Rejects an invalid destination thread identifier.
    pub fn params(self, thread: &str) -> Result<Value> {
        super::workspace::label(thread)?;
        let mut params = json!({"threadId":thread});
        params["items"] = Value::Array(self.items);
        Ok(params)
    }
}
