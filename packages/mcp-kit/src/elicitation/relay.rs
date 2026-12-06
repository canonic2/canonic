//! Correlates bounded questions and answers within one consumer-owned route.

use super::{Request, Requests, invalid};
use crate::RpcError;
use std::collections::BTreeMap;

/// Pending elicitation on one route. Consumers authenticate both endpoints and
/// drop the route when either endpoint disconnects. Source IDs are opaque to MCP Kit.
pub struct Relay<S> {
    sequence: u64,
    pending: BTreeMap<String, (S, Request)>,
}

impl<S> Default for Relay<S> {
    fn default() -> Self {
        Self {
            sequence: 0,
            pending: BTreeMap::new(),
        }
    }
}

impl<S> Relay<S> {
    /// Registers a question with a fresh key that is never reused on this route.
    ///
    /// # Errors
    /// Refuses a duplicate source or a question that would exceed the round limits.
    pub fn offer(&mut self, source: S, question: Request) -> Result<(), RpcError>
    where
        S: PartialEq,
    {
        if self
            .pending
            .values()
            .any(|(existing, _)| *existing == source)
        {
            return Err(invalid("duplicate source request"));
        }
        let sequence = self
            .sequence
            .checked_add(1)
            .ok_or_else(|| invalid("relay key exhausted"))?;
        let key = format!("input-{sequence:020}");
        Requests::new(
            self.pending
                .iter()
                .map(|(key, (_, question))| (key.clone(), question.clone()))
                .chain([(key.clone(), question.clone())]),
        )?;
        self.sequence = sequence;
        self.pending.insert(key, (source, question));
        Ok(())
    }

    /// Returns the ordered first question for hosts with a single pending slot.
    #[must_use]
    pub fn first(&self) -> Option<(&str, &S, &Request)> {
        self.pending
            .first_key_value()
            .map(|(key, (source, question))| (key.as_str(), source, question))
    }

    /// Returns the current definitions for publication and validation as a round.
    #[must_use]
    pub fn requests(&self) -> Option<Requests> {
        (!self.pending.is_empty()).then(|| {
            // `offer` validates the whole round. Settling and withdrawing only remove entries.
            Requests(
                self.pending
                    .iter()
                    .map(|(key, (_, question))| (key.clone(), question.clone()))
                    .collect(),
            )
        })
    }

    /// Withdraws any question whose source has ended, without producing a decision.
    pub fn withdraw(&mut self, matches: impl Fn(&S) -> bool) {
        self.pending.retain(|_, (source, _)| !matches(source));
    }

    /// Settles a still-pending question once and returns its source. Callers answer
    /// the source only with a response validated against that exact question, using
    /// `Request::answer` or `Requests::answers`.
    pub fn settle(&mut self, key: &str) -> Option<S> {
        self.pending.remove(key).map(|(source, _)| source)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn relay_keys_are_single_use_and_stay_bound_to_their_source() {
        let mut relay = Relay::default();
        let prompt = Request::from_params(
            &json!({"message":"Continue?","requestedSchema":{
            "type":"object","properties":{}}}),
            None,
        )
        .unwrap();
        relay.offer("first", prompt.clone()).unwrap();
        let original = relay.first().unwrap().0.to_owned();
        assert!(relay.offer("first", prompt.clone()).is_err());
        relay.offer("second", prompt.clone()).unwrap();
        relay.withdraw(|source| *source == "first");
        assert!(relay.settle(&original).is_none());
        let next = relay.first().unwrap().0.to_owned();
        assert_eq!(relay.settle(&next), Some("second"));
        assert!(relay.settle(&next).is_none());
        relay.offer("first", prompt).unwrap();
        assert!(relay.settle(&original).is_none());
    }

    #[test]
    fn source_capabilities_never_downgrade_a_multiple_selection_or_url() {
        let multi = json!({"message":"Choose","requestedSchema":{"type":"object","properties":{
            "items":{"type":"array","items":{"type":"string","enum":["a","b"]}}}}});
        let form = Request::from_params(&multi, None).unwrap();
        assert_eq!(
            form.as_value()["params"]["requestedSchema"],
            multi["requestedSchema"]
        );
        assert!(
            form.legacy_params("2025-06-18", &json!({"elicitation":{}}))
                .is_err()
        );
        assert!(
            form.legacy_params("2025-11-25", &json!({"elicitation":{"form":{}}}))
                .is_ok()
        );
        let url = Request::from_params(
            &json!({"mode":"url","message":"Open the portal","url":"https://example.com"}),
            Some("parent"),
        )
        .unwrap();
        assert!(url.require_capability(&json!({"elicitation":{}})).is_err());
        assert_eq!(
            url.legacy_params("2025-11-25", &json!({"elicitation":{"url":{}}}))
                .unwrap()["elicitationId"],
            "parent"
        );
        assert_eq!(
            url.answer(&json!({"action":"accept"})).unwrap().as_value(),
            json!({"action":"accept"})
        );
    }
}
