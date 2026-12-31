//! Dynamic tool observations and optional provider discovery. Display
//! and replay never confer permission to invoke a tool.
pub use crate::mcp::exposure::t3 as exposure;
pub mod turn;

use crate::relay::{self, Result, error};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

fn invalid() -> relay::Error {
    error("t3_tool", "Invalid or unrelated tool observation")
}

fn identifier(value: &Value) -> Result<&str> {
    value
        .as_str()
        .filter(|id| !id.trim().is_empty() && !id.contains(char::is_control))
        .ok_or_else(invalid)
}

/// One private turn item. Deserializing a stored item repairs only an
/// absent input. Preserve explicit values and unknown presentation fields.
#[derive(Serialize, Deserialize)]
#[serde(try_from = "Value")]
pub struct DynamicTool(Value);

impl TryFrom<Value> for DynamicTool {
    type Error = relay::Error;

    fn try_from(mut row: Value) -> Result<Self> {
        if row["type"] != "dynamic_tool" {
            return Err(invalid());
        }
        for key in ["id", "threadId", "status", "toolName"] {
            identifier(&row[key])?;
        }
        if !row["runId"].is_null() {
            identifier(&row["runId"])?;
        }
        if row.get("input").is_none() {
            row["input"] = json!({});
        }
        Ok(Self(row))
    }
}

impl DynamicTool {
    /// Project a host-classified Claude tool into a new running item.
    /// Pass the native content block and the host's item metadata. The
    /// returned native ID lets the host correlate later tool events.
    ///
    /// # Errors
    /// Rejects invalid identities, non-tool blocks and conflicting fields.
    pub fn claude_start(mut base: Value, block: &Value) -> Result<(Self, &str)> {
        if block["type"] != "tool_use"
            || !base.is_object()
            || ["type", "status", "toolName", "input", "output"]
                .iter()
                .any(|key| base.get(*key).is_some())
        {
            return Err(invalid());
        }
        let id = identifier(&block["id"])?;
        base["type"] = json!("dynamic_tool");
        base["status"] = json!("running");
        base["toolName"].clone_from(&block["name"]);
        if let Some(input) = block.get("input") {
            base["input"].clone_from(input);
        }
        Ok((Self::try_from(base)?, id))
    }

    /// Replace this observation from the next ordered full turn item.
    /// The host checks stream order and binds the source environment.
    ///
    /// # Errors
    /// Refuses a different tool, item, thread or run without changing the view.
    pub fn update(&mut self, next: Self) -> Result<()> {
        if ["id", "threadId", "runId", "toolName"]
            .iter()
            .any(|key| self.0[*key] != next.0[*key])
        {
            return Err(invalid());
        }
        *self = next;
        Ok(())
    }

    #[must_use]
    pub fn item(&self) -> &Value {
        &self.0
    }
}
