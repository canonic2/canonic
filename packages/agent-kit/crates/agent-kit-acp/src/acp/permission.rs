//! One-shot ACP tool approval inspection. Bind the connection and session
//! independently. The agent's labels, tool kind and paths confer no authority.
mod call;
pub use call::{Call, Kind};

use super::{Client, Result, Value, invalid, json, protocol};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Scope {
    AllowOnce,
    RejectOnce,
    /// May persist across sessions.
    AllowAlways,
    /// May persist across sessions.
    RejectAlways,
}

/// Inspect the original opaque IDs. Duplicate IDs are ambiguous even if
/// one of their scopes is an unrecognized extension.
///
/// # Errors
/// Rejects malformed, excessive or ambiguous permission choices.
pub fn options(params: &Value) -> Result<BTreeMap<Scope, &str>> {
    let mut choices = BTreeMap::new();
    let mut ids = BTreeSet::new();
    let list = params["options"].as_array().ok_or_else(invalid)?;
    if !(1..=128).contains(&list.len()) {
        return Err(invalid());
    }
    for option in list {
        let id = protocol::id(option["optionId"].as_str().ok_or_else(invalid)?)?;
        if !ids.insert(id) {
            return Err(invalid());
        }
        let scope = match protocol::id(option["kind"].as_str().ok_or_else(invalid)?)? {
            "allow_once" => Scope::AllowOnce,
            "reject_once" => Scope::RejectOnce,
            "allow_always" => Scope::AllowAlways,
            "reject_always" => Scope::RejectAlways,
            _ => continue,
        };
        if choices.insert(scope, id).is_some() {
            return Err(invalid());
        }
    }
    Ok(choices)
}

/// Original proposal retained until the connection retires this input.
/// Keep the raw event to display the full request to the operator.
pub struct Request {
    call: Call,
    choices: BTreeMap<Scope, String>,
}

impl Request {
    pub(super) fn parse(params: &Value) -> Result<Self> {
        let call = Call::request(params)?;
        let choices = options(params)?
            .into_iter()
            .map(|(kind, id)| (kind, id.to_owned()))
            .collect();
        Ok(Self { call, choices })
    }

    #[must_use]
    pub fn call(&self) -> &Call {
        &self.call
    }

    #[must_use]
    pub fn option(&self, scope: Scope) -> Option<&str> {
        self.choices.get(&scope).map(String::as_str)
    }

    /// Prefer one-time consent. Include `AllowAlways` in the host's list
    /// only if it explicitly permits a persistent fallback on this agent.
    #[must_use]
    pub fn preferred_allow(&self, permitted: &[Scope]) -> Option<(Scope, &str)> {
        [Scope::AllowOnce, Scope::AllowAlways]
            .into_iter()
            .filter(|scope| permitted.contains(scope))
            .find_map(|scope| self.option(scope).map(|id| (scope, id)))
    }
}

impl Client {
    /// Look up a permission on this live connection. Vendor questions,
    /// including Antigravity interactions, require their own answer codecs.
    ///
    /// # Errors
    /// Rejects stale keys, other sessions, missing identities and ambiguous options.
    pub fn permission(&self, key: u128, session: &str) -> Result<&Request> {
        self.incoming
            .get(&key)
            .filter(|entry| entry.session.as_deref() == Some(session))
            .and_then(|entry| entry.permission.as_ref())
            .ok_or_else(invalid)
    }

    /// Consume the exact reviewed option once, or cancel with `None`.
    /// Send the frame once and retire the connection on uncertain delivery.
    ///
    /// # Errors
    /// A missing or changed request or option yields no frame.
    pub fn decide_permission(
        &mut self,
        key: u128,
        session: &str,
        choice: Option<(Scope, &str)>,
    ) -> Result<Value> {
        let request = self.permission(key, session)?;
        let answer = match choice {
            Some((scope, id)) if request.option(scope) == Some(id) => selected(id),
            Some(_) => return Err(invalid()),
            None => json!({"outcome":{"outcome":"cancelled"}}),
        };
        self.reply(key, Ok(answer))
    }
}

#[must_use]
pub fn selected(id: &str) -> Value {
    json!({"outcome":{"outcome":"selected","optionId":id}})
}
