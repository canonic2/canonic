//! Recognize provider-driven goal turns on one exclusively owned thread.
use super::{Call, Goal, Notice, Update, id, identity, invalid};
use crate::relay::Result;
use serde_json::Value;
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision<'a> {
    /// Observe this native turn, including while pausing its goal.
    Running(&'a str),
    /// The latest turn completed. A goal read or update is still required.
    Unknown,
    /// Keep the run open under the host's continuation deadline.
    Waiting,
    /// The host's allowance is exhausted. Pause or hand off explicitly.
    LimitReached,
    /// No further turn is owed by this run. Inspect the terminal native
    /// status separately. A failed turn does not mean the objective succeeded.
    Ended(&'a str),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Unknown,
    Active,
    Inactive,
}

/// One live operation. Begin with an authorized native turn, then observe
/// each notification in stream order. Discard on loss of thread ownership.
/// Never start a new turn just because a goal is active.
pub struct Run {
    thread: String,
    turn: String,
    turns: BTreeSet<String>,
    limit: usize,
    state: State,
    completed: Option<bool>,
}

impl Run {
    /// # Errors
    /// Requires valid thread and initial turn identifiers and a positive
    /// turn allowance, including the first turn.
    pub fn new(thread: &str, turn: &str, limit: usize) -> Result<Self> {
        if limit == 0 {
            return Err(invalid());
        }
        Ok(Self {
            thread: id(thread)?.into(),
            turn: id(turn)?.into(),
            turns: BTreeSet::from([turn.to_owned()]),
            limit,
            state: State::Unknown,
            completed: None,
        })
    }

    /// Incorporate a current read on an attached thread. A newer notice
    /// takes precedence over a read that was started before it arrived.
    ///
    /// # Errors
    /// Rejects evidence from another thread.
    pub fn initial(&mut self, goal: Option<Goal<'_>>) -> Result<()> {
        if goal.is_some_and(|g| g.thread != self.thread) {
            return Err(invalid());
        }
        if self.state == State::Unknown {
            self.state = classify(goal);
        }
        Ok(())
    }

    #[must_use]
    pub fn decision(&self) -> Decision<'_> {
        match (self.completed, self.state) {
            (None, _) => Decision::Running(&self.turn),
            (Some(true), State::Active) if self.turns.len() >= self.limit => Decision::LimitReached,
            (Some(true), State::Active) => Decision::Waiting,
            (Some(true), State::Unknown) => Decision::Unknown,
            _ => Decision::Ended(&self.turn),
        }
    }

    /// Request a pause before interrupting a live goal or after a host
    /// continuation timeout. Review it, then confirm through the account
    /// client. Recheck the current turn after any interleaved events.
    ///
    /// # Errors
    /// An unknown goal needs a read first.
    pub fn pause(&self) -> Result<Option<Call>> {
        match self.state {
            State::Unknown => Err(invalid()),
            State::Inactive => Ok(None),
            State::Active => Call::set_goal(
                &self.thread,
                Update {
                    status: Some("paused"),
                    ..Update::default()
                },
            )
            .map(Some),
        }
    }

    /// Ignore other threads and requests. The host must explicitly approve
    /// each new turn as a continuation of the same goal. A refusal changes
    /// nothing. Treat a protocol error as a reason to reconcile the thread.
    ///
    /// # Errors
    /// Rejects conflicting turns, a refused continuation, duplicate terminal
    /// events, malformed records and foreign goal identities.
    pub fn observe(&mut self, frame: &Value, accept: impl FnOnce(&str) -> bool) -> Result<bool> {
        let params = &frame["params"];
        if frame.get("id").is_some() || params["threadId"] != self.thread {
            return Ok(false);
        }
        if let Some(notice) = Notice::parse(frame)? {
            if notice.turn.is_some_and(|turn| turn != self.turn) {
                return Ok(false);
            }
            self.state = classify(notice.goal);
            return Ok(true);
        }
        let turn = &params["turn"];
        match frame["method"].as_str() {
            Some("turn/started") => {
                let next = identity(&turn["id"])?;
                if self.completed.is_none() && next == self.turn {
                    return Ok(true);
                }
                if self.decision() != Decision::Waiting
                    || self.turns.contains(next)
                    || !accept(next)
                {
                    return Err(invalid());
                }
                self.turns.insert(next.into());
                next.clone_into(&mut self.turn);
                self.completed = None;
            }
            Some("turn/completed") => {
                if identity(&turn["id"])? != self.turn || self.completed.is_some() {
                    return Err(invalid());
                }
                self.completed = Some(match turn["status"].as_str() {
                    Some("completed") => true,
                    Some("interrupted" | "failed") => false,
                    _ => return Err(invalid()),
                });
            }
            _ => return Ok(false),
        }
        Ok(true)
    }
}

fn classify(goal: Option<Goal<'_>>) -> State {
    match goal.map(|g| g.status) {
        Some("active") => State::Active,
        None | Some("paused" | "complete" | "blocked" | "usageLimited" | "budgetLimited") => {
            State::Inactive
        }
        Some(_) => State::Unknown,
    }
}
