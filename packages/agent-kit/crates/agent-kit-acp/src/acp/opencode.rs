//! Opt-in extensions for the `OpenCode` v1 connection. The application
//! chooses the agent and grants. A steering receipt is separate from
//! the original prompt's stop reason.
use super::{Client, Content, Event, Steering, invalid, unsupported};
use crate::relay::Result;
use serde_json::Value;

pub(super) const STEER: &str = "_session/steering";
const CHILDREN: &str = "opencode/child-session-updates";

/// Merge the child update flag into a handshake without losing other
/// extension metadata. No additional tools or permissions are granted.
///
/// # Errors
/// Rejects malformed capability objects and conflicting flags.
pub fn child_updates(mut capabilities: Value) -> Result<Value> {
    if !capabilities.is_object() || capabilities.get("_meta").is_some_and(|m| !m.is_object()) {
        return Err(invalid());
    }
    if capabilities["_meta"]
        .get(CHILDREN)
        .is_some_and(|v| v != true)
    {
        return Err(invalid());
    }
    capabilities["_meta"][CHILDREN] = true.into();
    Ok(capabilities)
}

impl Client {
    /// Check the peer's acknowledgement separately from the client's opt-in.
    #[must_use]
    pub fn supports_opencode_children(&self) -> bool {
        self.version() == Some(1)
            && self
                .capabilities()
                .is_some_and(|caps| caps["_meta"][CHILDREN] == true)
    }

    #[must_use]
    pub fn supports_opencode_steering(&self) -> bool {
        self.version() == Some(1)
            && self
                .agent_metadata()
                .is_some_and(|meta| meta["steering"]["supported"] == true)
    }

    /// Start a primary turn eligible for ordered follow-up blocks.
    ///
    /// # Errors
    /// Requires an advertised extension, idle session and valid prompt.
    pub fn prompt_opencode(&mut self, session: &str, blocks: &[Content<'_>]) -> Result<Value> {
        if !self.supports_opencode_steering() {
            return Err(unsupported());
        }
        let frame = self.prompt(session, blocks)?;
        self.pending
            .get_mut(&self.next)
            .ok_or_else(invalid)?
            .steering = Steering::OpenCode;
        Ok(frame)
    }

    /// Address the original request. A follow-up cannot open a turn.
    /// Keep its ID and check [`Delivery::read`] even if the primary ends first.
    ///
    /// # Errors
    /// Rejects foreign sessions, ordinary prompts, ended or cancelled
    /// requests and invalid or oversized content.
    pub fn steer_opencode(
        &mut self,
        session: &str,
        first: u64,
        blocks: &[Content<'_>],
    ) -> Result<Value> {
        let pending = self.pending.get(&first).ok_or_else(invalid)?;
        if !matches!(pending.steering, Steering::OpenCode)
            || pending.session.as_deref() != Some(session)
        {
            return Err(invalid());
        }
        let params = self.prompt_params(session, blocks)?;
        self.send(STEER, params)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    /// Accepted by the agent. Input can still be queued if the turn
    /// finished during submission. Do not infer model consumption.
    Injected,
    /// The peer observed no running turn. The application may start
    /// a new prompt after reconciling the primary.
    PromptRequired,
}
impl Delivery {
    /// Classify only a correlated successful steering reply. Keep the
    /// original event to handle RPC failures according to host policy.
    ///
    /// # Errors
    /// Refuses a different request, failure or unknown outcome.
    pub fn read(event: &Event, session: &str, request: u64) -> Result<Self> {
        let Event::Reply {
            id,
            method: STEER,
            session: Some(target),
            result: Ok(value),
        } = event
        else {
            return Err(invalid());
        };
        if *id != request || target != session {
            return Err(invalid());
        }
        match (value["outcome"].as_str(), value.get("reason")) {
            (Some("injected"), None) => Ok(Self::Injected),
            (Some("promptRequired"), Some(reason)) if reason == "noRunningTurn" => {
                Ok(Self::PromptRequired)
            }
            _ => Err(invalid()),
        }
    }
}
