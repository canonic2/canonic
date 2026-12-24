//! Select a result owner from a consistent, authorized thread observation.
//! Payloads, assistant text, tools and reasoning are never needed here.
use super::{Phase, Run};
use crate::{Error, Result};
use std::collections::{BTreeMap, BTreeSet};

/// Whether this run had an output contract. A terminal run can be
/// `Pending` only after successful completion without a submitted value.
/// Failed, abandoned and already satisfied contracts are `Closed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Contract {
    None,
    Pending,
    Closed,
}

#[derive(Clone, Copy)]
pub struct Turn {
    pub run: Run,
    pub fresh: bool,
    pub message: u64,
    pub contract: Contract,
}

/// Select only user message rows for these runs or current message IDs.
/// A steering restart can replace the current message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Filter {
    pub run: u64,
    pub message: u64,
}

/// Prompt provenance within a session, without any message content.
/// The run is absent for an unbound message.
#[derive(Clone, Copy)]
pub struct Prompt {
    pub session: u64,
    pub run: Option<u64>,
    pub ordinal: u64,
    pub message: u64,
    pub scheduled_task: Option<u64>,
}

fn stale() -> Error {
    Error::Conflict("Structured output context changed".into())
}

fn started(turn: &Turn) -> bool {
    !matches!(
        turn.run.phase,
        Phase::Held | Phase::Queued | Phase::CancelledBeforeStart
    )
}

/// One thread's run metadata from a single authorized projection. Rebuild
/// inside the transaction that accepts a result. Omit unrelated sessions.
pub struct Context {
    session: u64,
    turns: BTreeMap<u64, Turn>,
}

impl Context {
    /// # Errors
    /// Refuses mixed sessions and duplicate ordinals.
    pub fn new(session: u64, turns: impl IntoIterator<Item = Turn>) -> Result<Self> {
        let mut indexed = BTreeMap::new();
        for turn in turns {
            if turn.run.session != session || indexed.insert(turn.run.ordinal, turn).is_some() {
                return Err(stale());
            }
        }
        Ok(Self {
            session,
            turns: indexed,
        })
    }

    /// The most recent started, non-scheduled fresh context. Supply all
    /// matching user rows from the same read transaction. The original
    /// prompt takes precedence over a steering replacement.
    ///
    /// # Errors
    /// Rejects foreign sessions, duplicate evidence and read failures.
    pub fn boundary(
        &self,
        read: impl FnOnce(&[Filter]) -> Result<Vec<Prompt>>,
    ) -> Result<Option<u64>> {
        self.latest_reset(None, read)
    }

    fn latest_reset(
        &self,
        after: Option<u64>,
        read: impl FnOnce(&[Filter]) -> Result<Vec<Prompt>>,
    ) -> Result<Option<u64>> {
        let fresh: Vec<_> = self
            .turns
            .values()
            .filter(|turn| {
                turn.fresh && started(turn) && after.is_none_or(|id| turn.run.ordinal > id)
            })
            .map(|turn| Filter {
                run: turn.run.ordinal,
                message: turn.message,
            })
            .collect();
        if fresh.is_empty() {
            return Ok(None);
        }
        let mut by_run = BTreeMap::new();
        let mut by_message = BTreeMap::new();
        let mut positions = BTreeSet::new();
        for prompt in read(&fresh)? {
            if prompt.session != self.session
                || by_message
                    .insert(prompt.message, prompt.scheduled_task)
                    .is_some()
            {
                return Err(stale());
            }
            if let Some(run) = prompt.run {
                if !positions.insert((run, prompt.ordinal)) {
                    return Err(stale());
                }
                let first = by_run.entry(run).or_insert(prompt);
                if prompt.ordinal < first.ordinal {
                    *first = prompt;
                }
            }
        }
        for filter in fresh.into_iter().rev() {
            let task = match by_run.get(&filter.run) {
                Some(first) => first.scheduled_task,
                None => by_message.get(&filter.message).copied().flatten(),
            };
            if task.is_none() {
                return Ok(Some(filter.run));
            }
        }
        Ok(None)
    }

    /// Select the latest active caller's own pending contract, or the newest
    /// started contract if it is still owed after successful completion.
    /// Read only the prompt metadata of later fresh turns, if any.
    ///
    /// # Errors
    /// Rejects stale callers, closed or absent contracts, read failures
    /// and outstanding results superseded by a fresh conversation.
    pub fn recipient(
        &self,
        caller: Run,
        read: impl FnOnce(&[Filter]) -> Result<Vec<Prompt>>,
    ) -> Result<Run> {
        let active = self
            .turns
            .values()
            .rev()
            .find(|turn| matches!(turn.run.phase, Phase::Active | Phase::Waiting))
            .filter(|turn| turn.run == caller)
            .ok_or_else(stale)?;
        match active.contract {
            Contract::Pending => return Ok(caller),
            Contract::Closed => return Err(stale()),
            Contract::None => {}
        }
        let owner = self
            .turns
            .values()
            .rev()
            .find(|turn| started(turn) && turn.contract != Contract::None)
            .filter(|turn| {
                turn.run.phase == Phase::Terminal
                    && turn.contract == Contract::Pending
                    && turn.run.ordinal < caller.ordinal
            })
            .ok_or_else(stale)?;
        if self.latest_reset(Some(owner.run.ordinal), read)?.is_some() {
            return Err(stale());
        }
        Ok(owner.run)
    }
}
