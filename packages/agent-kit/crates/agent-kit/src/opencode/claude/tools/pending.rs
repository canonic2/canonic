//! Correlate assistant tool requests, hook notifications and MCP replies.
use super::{Invalid, Registry, Reply};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub struct Delivery {
    pub id: String,
    pub mcp: Value,
}

enum Phase {
    Waiting(Option<Reply>),
    Requested,
    Delivered(Option<Vec<Value>>),
    Done,
}

struct Call {
    wire: String,
    phase: Phase,
}

/// One turn on a private child. Discard with the child on any
/// correlation failure. The host separately verifies tool arguments,
/// permissions, principal and grant generation before dispatch.
pub struct Calls<'a> {
    registry: &'a Registry,
    entries: BTreeMap<String, Call>,
    next: Option<String>,
}

impl<'a> Calls<'a> {
    #[must_use]
    pub fn new(registry: &'a Registry) -> Self {
        Self {
            registry,
            entries: BTreeMap::new(),
            next: None,
        }
    }

    /// Register an observed assistant tool request. Allow its hook to
    /// arrive first. Return the original application name.
    ///
    /// # Errors
    /// Rejects unregistered names, conflicting IDs and finished calls.
    pub fn expect(&mut self, id: &str, wire: &str) -> Result<&'a str, Invalid> {
        let original = self.registry.original(wire).ok_or(Invalid)?;
        if let Some(call) = self.entries.get(id) {
            if call.wire != wire || matches!(call.phase, Phase::Delivered(_) | Phase::Done) {
                return Err(Invalid);
            }
        } else {
            if id.trim().is_empty()
                || id.len() > 512
                || id.chars().any(char::is_control)
                || self.entries.len() >= 4096
            {
                return Err(Invalid);
            }
            self.entries.insert(
                id.into(),
                Call {
                    wire: wire.into(),
                    phase: Phase::Waiting(None),
                },
            );
        }
        Ok(original)
    }

    /// Reserve the next MCP invocation for this pre-tool hook.
    ///
    /// # Errors
    /// Rejects overlapping hooks, unknown tools and repeated invocation.
    pub fn before(&mut self, id: &str, wire: &str) -> Result<(), Invalid> {
        if self.next.is_some() {
            return Err(Invalid);
        }
        self.expect(id, wire)?;
        if !matches!(self.entries[id].phase, Phase::Waiting(_)) {
            return Err(Invalid);
        }
        self.next = Some(id.into());
        Ok(())
    }

    /// Match a server-side short name, consuming the pre-hook exactly
    /// once. Keep the MCP request pending under this ID if no reply
    /// is available yet.
    ///
    /// # Errors
    /// Refuses missing, mismatched or out-of-order requests.
    pub fn begin(&mut self, short: &str) -> Result<(String, Option<Delivery>), Invalid> {
        let id = self.next.take().ok_or(Invalid)?;
        let call = self.entries.get_mut(&id).ok_or(Invalid)?;
        if call.wire.strip_prefix(super::PREFIX) != Some(short) {
            return Err(Invalid);
        }
        let Phase::Waiting(reply) = &mut call.phase else {
            return Err(Invalid);
        };
        let reply = reply.take();
        call.phase = Phase::Requested;
        let delivery = reply.map(|value| deliver(&id, call, value));
        Ok((id, delivery))
    }

    /// Resolve one call, before or after the SDK invokes its MCP tool.
    /// A waiting server request receives the reply immediately.
    ///
    /// # Errors
    /// Rejects unknown IDs and duplicate replies.
    pub fn resolve(&mut self, id: &str, reply: Reply) -> Result<Option<Delivery>, Invalid> {
        let call = self.entries.get_mut(id).ok_or(Invalid)?;
        match &mut call.phase {
            Phase::Waiting(saved) if saved.is_none() => {
                *saved = Some(reply);
                Ok(None)
            }
            Phase::Requested => Ok(Some(deliver(id, call, reply))),
            _ => Err(Invalid),
        }
    }

    /// Build the post-tool hook result, including original blocks that
    /// did not fit in the MCP response.
    ///
    /// # Errors
    /// Rejects early, unknown or repeated hooks.
    pub fn after(&mut self, id: &str) -> Result<Value, Invalid> {
        let call = self.entries.get_mut(id).ok_or(Invalid)?;
        let Phase::Delivered(blocks) = &mut call.phase else {
            return Err(Invalid);
        };
        let reply=blocks.take().map_or_else(||json!({}),|parts|json!({
            "hookSpecificOutput":{"hookEventName":"PostToolUse","updatedMCPToolOutput":parts}
        }));
        call.phase = Phase::Done;
        Ok(reply)
    }

    /// Retire the turn and return all pending server request IDs to
    /// the host. The host decides how to report cancellation.
    #[must_use]
    pub fn cancel(self) -> Vec<String> {
        self.entries
            .into_iter()
            .filter_map(|(id, call)| matches!(call.phase, Phase::Requested).then_some(id))
            .collect()
    }
}

fn deliver(id: &str, call: &mut Call, reply: Reply) -> Delivery {
    call.phase = Phase::Delivered(reply.replacement);
    Delivery {
        id: id.to_owned(),
        mcp: reply.mcp,
    }
}
