//! Bind Claude's shortened MCP tool names to exact application names.
//! The registry never executes calls or grants permission.
use super::Invalid;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
mod pending;
mod result;
pub use pending::{Calls, Delivery};
pub use result::{Batch, Options, Reply};

pub const PREFIX: &str = "mcp__opencode__";

fn allowed(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_')
}

/// # Errors
/// Refuses empty, oversized and control-bearing names.
pub fn short(name: &str) -> Result<String, Invalid> {
    if name.trim().is_empty() || name.len() > 4096 || name.chars().any(char::is_control) {
        return Err(Invalid);
    }
    let limit = 64 - PREFIX.len();
    if name.len() <= limit && name.chars().all(allowed) {
        return Ok(name.to_owned());
    }
    let stem: String = name
        .encode_utf16()
        .take(limit - 11)
        .map(|unit| {
            char::from_u32(u32::from(unit))
                .filter(|&ch| allowed(ch))
                .unwrap_or('_')
        })
        .collect();
    let hash = crate::storage::hex(&Sha256::digest(name.as_bytes())[..5]);
    Ok(format!("{stem}_{hash}"))
}

/// One approved tool set. Rebuild when tools or their grants change.
pub struct Registry {
    names: BTreeMap<String, String>,
    definitions: Vec<Value>,
}

impl Registry {
    /// Accept a list of already reviewed name, description and input schema
    /// records. Keep the generated proposals private until approved.
    ///
    /// # Errors
    /// Rejects invalid schemas, duplicates and any shortening collision.
    pub fn new(tools: &[Value]) -> Result<Self, Invalid> {
        if tools.len() > 4096 {
            return Err(Invalid);
        }
        let mut names = BTreeMap::new();
        let mut definitions = Vec::with_capacity(tools.len());
        for tool in tools {
            let name = tool["name"].as_str().ok_or(Invalid)?;
            let id = short(name)?;
            if !tool["inputSchema"].is_object()
                || names.insert(id.clone(), name.to_owned()).is_some()
            {
                return Err(Invalid);
            }
            let mut definition = json!({"name":id,"inputSchema":tool["inputSchema"]});
            if let Some(description) = tool.get("description") {
                definition["description"] =
                    Value::String(description.as_str().ok_or(Invalid)?.to_owned());
            }
            definitions.push(definition);
        }
        Ok(Self { names, definitions })
    }

    #[must_use]
    pub fn original(&self, wire: &str) -> Option<&str> {
        self.names
            .get(wire.strip_prefix(PREFIX)?)
            .map(String::as_str)
    }

    #[must_use]
    pub fn definitions(&self) -> &[Value] {
        &self.definitions
    }

    /// Optional visibility and result-size hints used by the native
    /// `OpenCode` server. Review or edit before publishing.
    #[must_use]
    pub fn opencode_definitions(&self) -> Vec<Value> {
        let mut tools = self.definitions.clone();
        for tool in &mut tools {
            tool["annotations"] = json!({"readOnlyHint":false});
            tool["_meta"] =
                json!({"anthropic/alwaysLoad":true,"anthropic/maxResultSizeChars":500_000});
        }
        tools
    }

    /// Expand short names on top-level assistant messages only when
    /// the application installed this registry's alias table on the
    /// selected session. Use before recording or translating the frame.
    pub fn expand_aliases(&self, frame: &mut Value) {
        if frame["type"] != "assistant"
            || frame.get("parent_tool_use_id") != Some(&Value::Null)
            || !frame["error"].is_null()
            || frame["message"]["model"] == "<synthetic>"
        {
            return;
        }
        if let Some(items) = frame
            .get_mut("message")
            .and_then(|m| m.get_mut("content"))
            .and_then(Value::as_array_mut)
        {
            for part in items {
                if part["type"] == "tool_use"
                    && let Some(name) = part["name"].as_str()
                    && !name.starts_with(PREFIX)
                    && self.names.contains_key(name)
                {
                    part["name"] = json!(format!("{PREFIX}{name}"));
                }
            }
        }
    }

    #[must_use]
    pub fn aliases(&self) -> BTreeMap<&str, String> {
        self.names
            .keys()
            .filter(|id| !id.starts_with(PREFIX))
            .map(|id| (id.as_str(), format!("{PREFIX}{id}")))
            .collect()
    }
}
