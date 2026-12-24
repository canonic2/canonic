//! Opt-in tracking for work that can outlive its supervisor.
use super::{Task, Tasks, busy, nonce, stale};
use crate::relay::Result;

#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Attempt {
    key: [u8; 16],
    retries: u32,
    waiting: bool,
}

/// Identifies exactly one attempt, including a wait for human input.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct TaskTurn(Attempt);

impl TaskTurn {
    /// Private key for matching a native operation to this attempt.
    #[must_use]
    pub fn key(self) -> [u8; 16] {
        self.0.key
    }

    #[must_use]
    pub fn waiting(self) -> bool {
        self.0.waiting
    }

    #[must_use]
    pub fn retries(self) -> u32 {
        self.0.retries
    }
}

/// Host decision following reconciliation of an interrupted attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recovery {
    /// Continue an eligible turn, waiting for input once the limit is reached.
    Continue { limit: u32 },
    /// Suspend work pending a user message, decision or other host signal.
    Wait,
    /// Resume a waiting turn with fresh input and a new retry budget.
    Input,
}

impl Task {
    #[must_use]
    pub fn turn(&self) -> Option<TaskTurn> {
        self.turn.map(TaskTurn)
    }
}

impl Tasks {
    fn active(&mut self, id: u64) -> Result<&mut Task> {
        self.live
            .get_mut(&id)
            .filter(|t| !t.stopping)
            .ok_or_else(stale)
    }

    /// Track one turn. Persist its claim before launching. While it is
    /// outstanding the task cannot finish normally or report a result.
    ///
    /// # Errors
    /// Refuses missing, stopped or busy tasks and unavailable randomness.
    pub fn begin_turn(&mut self, id: u64) -> Result<TaskTurn> {
        let task = self.active(id)?;
        if task.turn.is_some() {
            return Err(busy());
        }
        let attempt = Attempt {
            key: nonce()?,
            retries: 0,
            waiting: false,
        };
        task.turn = Some(attempt);
        Ok(TaskTurn(attempt))
    }

    /// Replace a reconciled attempt. Call only after confirming the old
    /// worker is no longer running. Check `waiting()` before starting work.
    /// This never sends input or starts a process.
    ///
    /// # Errors
    /// Rejects stale attempts, automatic retries of a wait, unsolicited
    /// input, unresolved read receipts, stopping tasks and unavailable randomness.
    pub fn recover_turn(&mut self, id: u64, prior: TaskTurn, action: Recovery) -> Result<TaskTurn> {
        let task = self.active(id)?;
        if task.turn != Some(prior.0) {
            return Err(stale());
        }
        if task.inbox.unread_attempt().is_some() {
            return Err(busy());
        }
        let mut attempt = prior.0;
        match action {
            Recovery::Input if attempt.waiting => {
                attempt.waiting = false;
                attempt.retries = 0;
            }
            _ if attempt.waiting => return Err(busy()),
            Recovery::Input => return Err(stale()),
            Recovery::Continue { limit } if attempt.retries < limit => attempt.retries += 1,
            Recovery::Continue { .. } | Recovery::Wait => attempt.waiting = true,
        }
        attempt.key = nonce()?;
        task.turn = Some(attempt);
        Ok(TaskTurn(attempt))
    }

    /// Confirm this attempt completed or was cancelled. When the task is
    /// done, release it with `finish` or `finish_with_result` in the same update.
    ///
    /// # Errors
    /// Refuses stopped tasks, unresolved read receipts and stale or foreign attempts.
    pub fn end_turn(&mut self, id: u64, prior: TaskTurn) -> Result<()> {
        let task = self.active(id)?;
        if task.turn != Some(prior.0) {
            return Err(stale());
        }
        if task.inbox.unread_attempt().is_some() {
            return Err(busy());
        }
        task.turn = None;
        Ok(())
    }
}
