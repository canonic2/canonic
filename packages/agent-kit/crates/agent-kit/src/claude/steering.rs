//! Reconcile Claude's native steering receipts with a host-owned draft queue.
//! No writes to Claude, message content or automatic retries.
use crate::{
    dispatch::{
        Thread,
        queue::{
            Schedule,
            routing::{Offer, Outcome},
        },
    },
    relay::{Result, error},
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

pub mod recovery;

/// A result is private. The application retains at most one while waiting.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Action {
    #[default]
    Continue,
    /// Retain this result in place of any previous one until the steer settles.
    Hold,
    /// Claude started a follow-up. Discard the previous result as a turn ending.
    Absorb,
    /// Every remaining follow-up was declined. Use the saved result.
    FinishHeld,
    /// This result ends the turn, superseding any previous one.
    Finish,
}

/// Settlement evidence when the stream ends without another record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// The turn already supplied a terminal action.
    Settled,
    /// The last successful result still applies.
    FinishHeld,
    /// No definitive ending. Reconcile the turn and unresolved drafts.
    Disconnected,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Update {
    /// Host draft IDs in native consumption order. Persist their user
    /// entries before settling the turn, even on a terminal echo.
    pub delivered: Vec<u64>,
    /// Draft restored at its reserved position. Existing pauses still apply.
    pub declined: Option<u64>,
    pub action: Action,
}

fn invalid() -> crate::relay::Error {
    error("claude_steering", "Invalid Claude steering evidence")
}

fn id(value: &str) -> Result<&str> {
    if value.trim() != value
        || value.is_empty()
        || value.len() > 512
        || value.chars().any(char::is_control)
    {
        return Err(invalid());
    }
    Ok(value)
}

fn field(value: &Value) -> Result<&str> {
    id(value.as_str().ok_or_else(invalid)?)
}

fn echoes(frame: &Value) -> Result<Vec<&str>> {
    let mut ids = Vec::new();
    let batch = &frame["user_message_uuids"];
    if !batch.is_null() {
        let list = batch
            .as_array()
            .filter(|list| !list.is_empty() && list.len() <= 64)
            .ok_or_else(invalid)?;
        for item in list {
            let key = field(item)?;
            if !ids.contains(&key) {
                ids.push(key);
            }
        }
    }
    let single = &frame["user_message_uuid"];
    if !single.is_null() {
        let key = field(single)?;
        if ids.is_empty() {
            ids.push(key);
        } else if !ids.contains(&key) {
            return Err(invalid());
        }
    }
    Ok(ids)
}

fn reserved(queue: &Schedule, offer: Offer) -> bool {
    queue.items().any(|item| item.offer() == Some(offer))
}

fn on_hold(frame: &Value, echoed: bool) -> Option<End> {
    match frame["terminal_reason"].as_str() {
        Some("aborted_streaming" | "aborted_tools") => Some(End::Disconnected),
        _ if echoed
            && frame["subtype"] == "success"
            && frame["is_error"] == false
            && (frame["terminal_reason"].is_null() || frame["terminal_reason"] == "completed") =>
        {
            Some(End::FinishHeld)
        }
        _ => None,
    }
}

/// One active turn on an ordered, authenticated stream. Never share a
/// tracker across connections. A restart requires receipt reconciliation.
pub struct Tracker {
    session: String,
    turn: u64,
    read: BTreeSet<String>,
    pending: BTreeMap<String, Offer>,
    refused: BTreeSet<String>,
    held_results: BTreeSet<String>,
    held: Option<End>,
    finished: bool,
}

impl Tracker {
    /// Bind the original user message UUID before processing any replies.
    ///
    /// # Errors
    /// Rejects invalid identifiers and inactive or stopping attempts.
    pub fn new<S>(thread: &Thread<S>, turn: u64, session: &str, prompt: &str) -> Result<Self> {
        thread.check_attempt(turn)?;
        Ok(Self {
            session: id(session)?.into(),
            turn,
            read: BTreeSet::from([id(prompt)?.into()]),
            pending: BTreeMap::new(),
            refused: BTreeSet::new(),
            held_results: BTreeSet::new(),
            held: None,
            finished: false,
        })
    }

    /// Bind a fresh client UUID to a reserved draft before sending.
    /// Commit the mapping, draft revision and queue together. Check
    /// authorization and attempt again under the host lock at write time.
    ///
    /// # Errors
    /// Rejects a revoked attempt, stale receipt, reused ID, duplicate
    /// reservation or more than 4096 offers in a single turn.
    pub fn register<S>(
        &mut self,
        thread: &Thread<S>,
        queue: &Schedule,
        uuid: &str,
        offer: Offer,
    ) -> Result<()> {
        thread.check_attempt(self.turn)?;
        let uuid = id(uuid)?;
        if self.finished
            || offer.turn() != self.turn
            || !reserved(queue, offer)
            || self.pending.contains_key(uuid)
            || self.read.contains(uuid)
            || self.refused.contains(uuid)
            || self.pending.values().any(|p| *p == offer)
            || self.read.len() + self.refused.len() + self.pending.len() > 4096
        {
            return Err(invalid());
        }
        self.pending.insert(uuid.into(), offer);
        Ok(())
    }

    /// Observe an ordered native record. A result only waits for unread
    /// input while the connection can still supply a response. On lost
    /// transport call [`Self::end`] and preserve any unresolved receipts.
    ///
    /// # Errors
    /// Rejects a stale turn, another session, mismatched queue receipts,
    /// conflicting echoes and unbounded evidence before applying the batch.
    pub fn observe<S>(
        &mut self,
        thread: &Thread<S>,
        queue: &mut Schedule,
        frame: &Value,
    ) -> Result<Update> {
        let stopping = thread.stopping(self.turn)?;
        if self.finished {
            return Err(invalid());
        }
        let mut update = Update::default();
        let Some(kind @ ("command_lifecycle" | "assistant" | "stream_event" | "result")) =
            frame["type"].as_str()
        else {
            return Ok(update);
        };
        if frame["session_id"] != self.session
            && !(kind == "command_lifecycle" && frame["session_id"].is_null())
        {
            return Err(invalid());
        }
        if !frame["parent_tool_use_id"].is_null() {
            return Ok(update);
        }
        let keys = if kind == "command_lifecycle" {
            let key = field(&frame["command_uuid"])?;
            match frame["state"].as_str() {
                Some("started") => vec![key],
                Some("cancelled" | "discarded" | "refused") => return self.decline(queue, key),
                _ => return Ok(update),
            }
        } else {
            echoes(frame)?
        };
        if keys.iter().any(|k| self.refused.contains(*k)) {
            return Err(invalid());
        }
        let result = if kind == "result" {
            if !self.owns_result(frame, &keys) {
                return Ok(update);
            }
            let key = field(&frame["uuid"])?;
            if self.held_results.contains(key) {
                return Ok(update);
            }
            if self.held_results.len() >= 4096 {
                return Err(invalid());
            }
            Some(key)
        } else {
            None
        };
        update.delivered = self.consume(queue, &keys)?;
        if let Some(key) = result {
            self.held =
                on_hold(frame, !keys.is_empty()).filter(|_| !stopping && !self.pending.is_empty());
            update.action = if self.held.is_some() {
                self.held_results.insert(key.into());
                Action::Hold
            } else {
                self.finished = true;
                Action::Finish
            };
        } else if !update.delivered.is_empty() && self.held.take().is_some() {
            update.action = Action::Absorb;
        }
        Ok(update)
    }

    fn owns_result(&self, frame: &Value, keys: &[&str]) -> bool {
        if keys.is_empty() {
            return frame["origin"].is_null() || frame["origin"]["kind"] == "human";
        }
        keys.iter()
            .any(|k| self.pending.contains_key(*k) || self.read.contains(*k))
    }

    fn consume(&mut self, queue: &mut Schedule, keys: &[&str]) -> Result<Vec<u64>> {
        let receipts: Vec<_> = keys
            .iter()
            .filter_map(|&key| self.pending.get(key).map(|&offer| (key, offer)))
            .collect();
        // Validate the complete batch before removing any draft.
        if receipts.iter().any(|(_, offer)| !reserved(queue, *offer)) {
            return Err(invalid());
        }
        let mut delivered = Vec::with_capacity(receipts.len());
        for (key, offer) in receipts {
            queue.settle_steer(offer, Outcome::Delivered)?;
            self.pending.remove(key);
            self.read.insert(key.to_owned());
            delivered.push(offer.draft());
        }
        Ok(delivered)
    }

    fn decline(&mut self, queue: &mut Schedule, key: &str) -> Result<Update> {
        let Some(&offer) = self.pending.get(key) else {
            return Ok(Update::default());
        };
        queue.settle_steer(offer, Outcome::Declined)?;
        self.pending.remove(key);
        self.refused.insert(key.to_owned());
        let mut update = Update {
            declined: Some(offer.draft()),
            ..Update::default()
        };
        if self.pending.is_empty() && self.held.take().is_some() {
            self.finished = true;
            update.action = Action::FinishHeld;
        }
        Ok(update)
    }

    /// Consume the tracker at end of stream. An abort while waiting
    /// for unread input does not prove that the input was handled.
    #[must_use]
    pub fn end(self) -> End {
        if self.finished {
            End::Settled
        } else {
            self.held.unwrap_or(End::Disconnected)
        }
    }
}
