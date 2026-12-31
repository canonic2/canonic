//! Move a foreground tool call without interrupting its turn.
use super::{Result, Value, invalid, wire};
use serde_json::json;

pub struct Background {
    request: String,
    tool: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackgroundReply {
    Moved,
    NoMatch,
    /// Older peers may acknowledge the request without identifying a move.
    Acknowledged,
    Rejected,
}

impl Background {
    /// Target the originating tool use, which can precede the task start.
    /// Check ownership and foreground state on this stream before sending.
    ///
    /// # Errors
    /// Rejects an invalid request or tool use ID.
    pub fn tool(request: &str, tool_use: &str) -> Result<Self> {
        wire::check_id(request)?;
        wire::check_id(tool_use)?;
        Ok(Self {
            request: request.into(),
            tool: Some(tool_use.into()),
        })
    }

    /// Explicitly request every foreground task on this stream.
    ///
    /// # Errors
    /// Rejects an invalid request ID.
    pub fn all(request: &str) -> Result<Self> {
        wire::check_id(request)?;
        Ok(Self {
            request: request.into(),
            tool: None,
        })
    }

    #[must_use]
    pub fn frame(&self) -> Value {
        let mut command = json!({"subtype":"background_tasks"});
        if let Some(id) = &self.tool {
            command["tool_use_id"] = json!(id);
        }
        json!({"type":"control_request","request_id":self.request,"request":command})
    }

    /// Read the matching control response. Continue feeding task events
    /// to the tracker. Only those events establish background membership.
    ///
    /// # Errors
    /// Refuses a malformed, contradictory or foreign response.
    pub fn finish(self, frame: &Value) -> Result<BackgroundReply> {
        let (id, accepted) = super::response(frame)?;
        if id != self.request {
            return Err(invalid());
        }
        if !accepted {
            return Ok(BackgroundReply::Rejected);
        }
        let Some(result) = frame["response"].get("response") else {
            return Ok(BackgroundReply::Acknowledged);
        };
        let object = result.as_object().ok_or_else(invalid)?;
        match object.get("backgrounded") {
            None => Ok(BackgroundReply::Acknowledged),
            Some(Value::Bool(true)) => Ok(BackgroundReply::Moved),
            Some(Value::Bool(false)) => Ok(BackgroundReply::NoMatch),
            Some(_) => Err(invalid()),
        }
    }
}
