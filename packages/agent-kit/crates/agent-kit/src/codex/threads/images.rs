//! One native turn's image generation items. Continue observing after
//! successful turn completion until each image is resolved or the thread
//! closes. Files, results, prompts and rendering policy stay with the host.

use super::{Result, Value, id, identity, invalid};
use crate::usage::Outcome;
use std::collections::BTreeMap;

/// A change to publish in order. A completed item with a saved file
/// remains pending until the host acknowledges projection.
#[derive(Debug, PartialEq, Eq)]
pub enum Change {
    Item { id: String, outcome: Outcome },
    Pending(bool),
}

#[derive(Clone, Copy)]
enum State {
    Running,
    Projecting,
    Ended(Outcome),
}

impl State {
    fn outcome(self) -> Outcome {
        match self {
            Self::Running => Outcome::Incomplete,
            Self::Projecting => Outcome::Completed,
            Self::Ended(value) => value,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Active,
    Settled,
    Closed,
}

/// Keep this tracker scoped to an authorized server, thread and turn.
/// It retains bounded item IDs and states, without native payloads.
pub struct Images {
    thread: String,
    turn: String,
    phase: Phase,
    items: BTreeMap<String, State>,
    limit: usize,
    pending: usize,
}

impl Images {
    /// # Errors
    /// Rejects invalid IDs and a zero per-turn item budget.
    pub fn new(thread: &str, turn: &str, limit: usize) -> Result<Self> {
        if limit == 0 {
            return Err(invalid());
        }
        Ok(Self {
            thread: id(thread)?.into(),
            turn: id(turn)?.into(),
            phase: Phase::Active,
            items: BTreeMap::new(),
            limit,
            pending: 0,
        })
    }

    /// Includes finished images awaiting projection.
    #[must_use]
    pub fn pending(&self) -> bool {
        self.pending > 0
    }

    /// The provider outcome, independent of projection.
    #[must_use]
    pub fn outcome(&self, item: &str) -> Option<Outcome> {
        self.items.get(item).map(|state| state.outcome())
    }

    /// Whether the host still needs to consume a successful saved result.
    #[must_use]
    pub fn needs_projection(&self, item: &str) -> bool {
        matches!(self.items.get(item), Some(State::Projecting))
    }

    /// Complete or explicitly discard a pending projection. Acknowledge
    /// only after durably saving the caller-approved output.
    ///
    /// # Errors
    /// Rejects a missing, running, failed or already acknowledged item.
    pub fn projected(&mut self, item: &str) -> Result<Vec<Change>> {
        let state = self.items.get_mut(item).ok_or_else(invalid)?;
        if !matches!(state, State::Projecting) {
            return Err(invalid());
        }
        *state = State::Ended(Outcome::Completed);
        self.pending -= 1;
        Ok(if self.pending() {
            Vec::new()
        } else {
            vec![Change::Pending(false)]
        })
    }

    /// Cancel remaining generation on a confirmed stop or thread close.
    /// Completed images remain available to the host for projection.
    pub fn close(&mut self) -> Vec<Change> {
        let pending = self.pending();
        let mut changes = Vec::new();
        self.phase = Phase::Closed;
        for (id, state) in &mut self.items {
            if matches!(state, State::Running) {
                *state = State::Ended(Outcome::Cancelled);
                self.pending -= 1;
                changes.push(Change::Item {
                    id: id.clone(),
                    outcome: Outcome::Cancelled,
                });
            }
        }
        if pending && !self.pending() {
            changes.push(Change::Pending(false));
        }
        changes
    }

    /// Apply a server notification and then publish changes in order. An
    /// unrelated frame or replay produces no changes. Only consume output
    /// from the input frame for a newly reported completed image. Inspect
    /// and authorize any saved path before reading it.
    ///
    /// # Errors
    /// Rejects unknown terminal states, malformed matching image IDs
    /// and capacity overflow without discarding earlier work.
    pub fn receive(&mut self, frame: &Value) -> Result<Vec<Change>> {
        let params = &frame["params"];
        if self.phase == Phase::Closed || params["threadId"] != self.thread {
            return Ok(Vec::new());
        }
        match frame["method"].as_str() {
            Some("thread/closed") => return Ok(self.close()),
            Some("turn/completed") if params["turn"]["id"] == self.turn => {
                if self.phase == Phase::Active {
                    match params["turn"]["status"].as_str() {
                        Some("completed") => self.phase = Phase::Settled,
                        Some("interrupted" | "failed") => return Ok(self.close()),
                        _ => return Err(invalid()),
                    }
                }
                return Ok(Vec::new());
            }
            Some("item/started" | "item/completed")
                if params["turnId"] == self.turn && params["item"]["type"] == "imageGeneration" => {
            }
            _ => return Ok(Vec::new()),
        }
        let item = &params["item"];
        let key = identity(&item["id"])?;
        let previous = self.items.get(key).copied();
        let starting = frame["method"] == "item/started";
        if matches!(previous, Some(State::Ended(_) | State::Projecting))
            || starting && previous.is_some()
            || self.phase == Phase::Settled && previous.is_none()
        {
            return Ok(Vec::new());
        }
        if previous.is_none() && self.items.len() >= self.limit {
            return Err(invalid());
        }
        let state = if starting {
            State::Running
        } else {
            match item["status"].as_str() {
                Some("cancelled") => State::Ended(Outcome::Cancelled),
                status if status == Some("failed") || !item["failure"].is_null() => {
                    State::Ended(Outcome::Failed)
                }
                Some("completed")
                    if item["savedPath"]
                        .as_str()
                        .is_some_and(|path| !path.trim().is_empty()) =>
                {
                    State::Projecting
                }
                Some("completed") => State::Ended(Outcome::Completed),
                _ => return Err(invalid()),
            }
        };
        let was_pending = self.pending();
        self.pending -= usize::from(previous.is_some());
        self.pending += usize::from(!matches!(state, State::Ended(_)));
        self.items.insert(key.into(), state);
        let mut changes = vec![Change::Item {
            id: key.into(),
            outcome: state.outcome(),
        }];
        if was_pending != self.pending() {
            changes.push(Change::Pending(self.pending()));
        }
        Ok(changes)
    }
}
