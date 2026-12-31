//! Replay of completed provider checkpoints across host restarts.
use super::{Compaction, Error, Journal, Value};
use crate::opencode::compaction::Binding;

/// Resolved model and authority when the checkpoint was created.
/// The binding scope must distinguish tenant, deployment and account
/// even when the server has no credential ID (e.g. environment auth).
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct CheckpointRoute<'a> {
    pub binding: &'a Binding,
    pub credential: Option<&'a str>,
    /// Canonical provider ID used by the wire adapter.
    pub canonical: &'a str,
    pub api: &'a str,
}

impl CheckpointRoute<'_> {
    fn valid(self) -> bool {
        self.binding.valid()
            && !self.api.trim().is_empty()
            && !self.canonical.trim().is_empty()
            && self.credential.is_none_or(|key| !key.trim().is_empty())
    }

    /// Filter completed native records before reading their payloads.
    /// Pass metadata from the same private session and saved route.
    /// Check the selected payload again with [`NativeWindow::recover`].
    #[must_use]
    pub fn candidate(&self, saved: CheckpointRoute<'_>, header: &Value) -> bool {
        self == &saved
            && self.valid()
            && header["type"] == "compaction"
            && header["status"] == "completed"
            && header["model"]["providerID"] == self.binding.provider
            && header["model"]["id"] == self.binding.model
            && match (header.get("credentialID"), self.credential) {
                (Some(id), Some(key)) => id == key,
                (None, None) => true,
                _ => false,
            }
    }
}

/// An application-scoped, private native replacement history. The
/// provider SDK still validates all message parts before transmission.
pub struct NativeWindow<'a> {
    route: CheckpointRoute<'a>,
    messages: Vec<Value>,
}

impl<'a> NativeWindow<'a> {
    /// Recover from a trusted session record and the original saved
    /// route. For manual delivery supply its journal. A server receipt
    /// alone cannot establish that a checkpoint was delivered.
    ///
    /// # Errors
    /// Refuses unfinished compactions, mismatched identities, incomplete
    /// checkpoints, or empty and ambiguous replacement histories.
    pub fn recover(
        route: CheckpointRoute<'a>,
        message: &Value,
        manual: Option<&Journal>,
    ) -> Result<Self, Error> {
        let state = match manual {
            Some(log) => log.compaction(message)?,
            None => Compaction::automatic(message)?,
        };
        let Compaction::Completed {
            native: Some(native),
            ..
        } = state
        else {
            return Err(Error::Response);
        };
        if !route.valid() {
            return Err(Error::Parameters);
        }
        if !route.candidate(route, message) {
            return Err(Error::Response);
        }
        let mut messages = native["messages"]
            .as_array()
            .ok_or(Error::Response)?
            .clone();
        let mut found = false;
        for item in &mut messages {
            upgrade(item);
            let assistant = match item["role"].as_str() {
                Some("assistant") => true,
                Some("user" | "system" | "tool") => false,
                _ => return Err(Error::Response),
            };
            for part in item["content"].as_array_mut().ok_or(Error::Response)? {
                upgrade(part);
                match part
                    .get("type")
                    .and_then(Value::as_str)
                    .ok_or(Error::Response)?
                {
                    "compaction" => {
                        if !assistant || part["provider"] != route.canonical || !complete(part) {
                            return Err(Error::Response);
                        }
                        found = true;
                    }
                    "media" => upgrade(part.get_mut("media").ok_or(Error::Response)?),
                    _ => {}
                }
            }
        }
        if !found {
            return Err(Error::Response);
        }
        Ok(Self { route, messages })
    }

    /// Request fresh approval for this exact route. Keep the returned
    /// messages private and check the final request before dispatch.
    ///
    /// # Errors
    /// Refuses a changed binding, protocol or authority, or denied replay.
    pub fn replay(
        &self,
        current: CheckpointRoute<'_>,
        approve: impl FnOnce(CheckpointRoute<'_>) -> bool,
    ) -> Result<&[Value], Error> {
        if current != self.route || !approve(current) {
            return Err(Error::Parameters);
        }
        Ok(&self.messages)
    }
}

fn complete(part: &Value) -> bool {
    if part
        .get("id")
        .is_some_and(|id| id.as_str().is_none_or(|s| s.trim().is_empty()))
    {
        return false;
    }
    let ((Some(payload), None) | (None, Some(payload))) = (part.get("encrypted"), part.get("text"))
    else {
        return false;
    };
    payload.as_str().is_some_and(|s| !s.trim().is_empty())
}

fn upgrade(item: &mut Value) {
    if let Some(fields) = item.as_object_mut()
        && let Some(old) = fields.remove("providerMetadata")
    {
        fields.entry("native").or_insert(old);
    }
}
