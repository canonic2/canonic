//! Optional thread-local messages and structured output tools.
//! Recheck the caller against the host's active provider under its
//! dispatch lock. These operations require no workspace write access.
mod display;
#[cfg(feature = "workflow-sqlite")]
pub mod output;

use super::DynamicTool;
use crate::{Error, Result, dispatch::t3::remote::access::caller::valid};
use canonic_mcp_kit::{Annotations, Tool};
use serde_json::{Value, json};

pub const MESSAGE: &str = "send_to_user";
const MESSAGE_LIMIT: usize = 4000;

fn invalid() -> Error {
    Error::invalid("Invalid or inactive turn request")
}

fn tool(name: &str, description: &str, key: &str, max: usize, min: usize) -> Tool {
    Tool::new(
        name,
        description,
        json!({
            "type":"object","properties":{(key):{"type":"string","minLength":min,"maxLength":max}},
            "required":[key],"additionalProperties":false
        }),
    )
    .with_annotations(Annotations {
        read_only_hint: Some(true),
        destructive_hint: Some(false),
        ..Annotations::default()
    })
}

/// Register only on a provider session. The application chooses how the
/// tool is described and how to render the resulting Markdown safely.
#[must_use]
pub fn message_tool(description: &str) -> Tool {
    tool(MESSAGE, description, "message", MESSAGE_LIMIT, 1)
}

/// Trusted live caller and the current owner of the selected thread.
/// Recreate on each operation. Never read these fields from tool input.
pub struct Caller<'a> {
    pub thread: &'a str,
    pub provider: &'a str,
    pub owner: &'a str,
    pub active: bool,
}

impl Caller<'_> {
    fn check(&self) -> Result<()> {
        if !self.active
            || !valid(self.thread)
            || !valid(self.provider)
            || self.provider != self.owner
        {
            return Err(invalid());
        }
        Ok(())
    }

    /// Return the original text and a host-selected acknowledgement.
    /// Publish the successful result as one ordered item in this thread.
    ///
    /// # Errors
    /// Rejects unrelated or inactive callers, extra fields, empty text
    /// and messages over 4,000 UTF-16 units.
    pub fn message(&self, args: &Value, acknowledgement: &str) -> Result<Value> {
        self.check()?;
        let text = args["message"].as_str().ok_or_else(invalid)?;
        if !canonic_mcp_kit::rpc::only(args, &["message"])
            || text.is_empty()
            || text.encode_utf16().count() > MESSAGE_LIMIT
        {
            return Err(invalid());
        }
        Ok(json!({"sentMessage":text,"message":acknowledgement}))
    }
}

impl DynamicTool {
    /// Recover a completed inline message from a trusted native tool
    /// observation. Tool labels are display evidence only.
    #[must_use]
    pub fn sent_message(&self) -> Option<String> {
        let row = self.item();
        if row["status"] != "completed" {
            return None;
        }
        display::message(row["toolName"].as_str()?, &row["output"])
    }
}
