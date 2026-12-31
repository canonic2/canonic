//! Route Claude Code SDK MCP messages over the caller's private control
//! channel. No registration, permission answer or tool execution is implied.
use crate::{Error, Result};
use canonic_mcp_kit::rpc::{self, Message};
use serde_json::{Value, json};

fn invalid() -> Error {
    Error::invalid("Invalid Claude MCP control exchange")
}

/// One SDK server on one supervised process. Keep a separate MCP session
/// and permission context for every server and process.
pub struct Server(String);

impl Server {
    /// # Errors
    /// Rejects ambiguous tool prefixes and invalid server names.
    pub fn new(name: &str) -> Result<Self> {
        if name.is_empty()
            || name.len() > 128
            || name.contains("__")
            || name.ends_with('_')
            || !name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
        {
            return Err(invalid());
        }
        Ok(Self(name.into()))
    }

    /// A server map to merge under `mcpServers` in the launch configuration.
    #[must_use]
    pub fn servers(&self) -> Value {
        json!({(self.0.as_str()):{"type":"sdk","name":self.0}})
    }

    /// Handle a single control request with the selected MCP session.
    /// A notification expects no JSON-RPC response. The outer control
    /// request still needs an acknowledgement. Bound both frames at I/O.
    ///
    /// # Errors
    /// Rejects other servers and control operations before dispatch.
    /// A handler error or mismatched reply after dispatch can indicate
    /// an uncertain write. Do not retry it automatically.
    pub fn respond(
        &self,
        frame: &Value,
        handle: impl FnOnce(Value) -> Result<Option<Value>>,
    ) -> Result<Value> {
        let request = &frame["request"];
        let outer = frame["request_id"]
            .as_str()
            .filter(|id| {
                !id.trim().is_empty() && id.len() <= 1024 && !id.contains(char::is_control)
            })
            .ok_or_else(invalid)?;
        if frame["type"] != "control_request"
            || request["subtype"] != "mcp_message"
            || request["server_name"] != self.0
        {
            return Err(invalid());
        }
        let message = &request["message"];
        let expected = match rpc::classify(message.clone()).map_err(|_| invalid())? {
            Message::Request { id, .. } => Some(id),
            Message::Notification { .. } => None,
            Message::Response { .. } => return Err(invalid()),
        };
        let reply = match (expected, handle(message.clone())?) {
            (Some(expected), Some(reply)) => {
                if !matches!(rpc::classify(reply.clone()),Ok(Message::Response{id,outcome:Some(_)}) if id == expected)
                {
                    return Err(invalid());
                }
                reply
            }
            (None, None) => json!({"jsonrpc":"2.0","result":{}}),
            _ => return Err(invalid()),
        };
        Ok(
            json!({"type":"control_response","response":{"subtype":"success",
            "request_id":outer,"response":{"mcp_response":reply}}}),
        )
    }
}
