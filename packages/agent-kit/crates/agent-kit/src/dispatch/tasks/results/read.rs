//! Track a queued steer until the provider confirms consumption.
use super::{Batch, Inbox, Receipt, State, Task, Tasks, stale};
use crate::{dispatch::TaskTurn, relay::Result};

/// Evidence for one previously queued result batch. Silence, a lost
/// connection and an interrupted process alone establish neither outcome.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Consumption {
    /// The parent consumed the notification, including the entire batch.
    Read,
    /// The parent did not read this batch and it can no longer arrive.
    Dropped,
}

impl Inbox {
    pub(in crate::dispatch::tasks) fn unread_attempt(&self) -> Option<[u8; 16]> {
        match self.state {
            State::Unread { attempt, .. } => Some(attempt),
            _ => None,
        }
    }

    pub(in crate::dispatch::tasks) fn receipt_key(&self) -> Option<[u8; 16]> {
        match self.state {
            State::Idle => None,
            State::Offered { receipt, .. }
            | State::Unread { receipt, .. }
            | State::Held { receipt, .. } => Some(receipt),
        }
    }
}

impl Task {
    /// An accepted batch awaiting the parent's read receipt. The host
    /// reconciles this exact turn and batch before any further delivery.
    #[must_use]
    pub fn unread(&self) -> Option<(TaskTurn, Batch<'_>)> {
        let State::Unread { receipt, count, .. } = self.inbox.state else {
            return None;
        };
        if self.stopping {
            return None;
        }
        Some((
            self.turn()?,
            Batch {
                receipt: Receipt(receipt),
                results: self.inbox.results.get(..count)?,
            },
        ))
    }
}

impl Tasks {
    /// Enumerate outstanding read receipts after reauthorizing a group.
    /// Each item carries the parent, original attempt and ordered batch.
    pub fn unread_results(&self) -> impl Iterator<Item = (u64, TaskTurn, Batch<'_>)> {
        self.live.iter().filter_map(|(&id, task)| {
            let (turn, batch) = task.unread()?;
            Some((id, turn, batch))
        })
    }

    fn receiving(&mut self, parent: u64, turn: TaskTurn) -> Result<&mut Inbox> {
        if turn.waiting() || self.get(parent).and_then(Task::turn) != Some(turn) {
            return Err(stale());
        }
        self.inbox(parent)
    }

    /// Record explicit provider acceptance into an unread queue. Commit
    /// the original offer before sending. Keep an ambiguous write offered.
    ///
    /// # Errors
    /// Requires the current active attempt and this parent's outstanding offer.
    pub fn wait_for_read(&mut self, parent: u64, turn: TaskTurn, sent: Receipt) -> Result<()> {
        let inbox = self.receiving(parent, turn)?;
        let State::Offered { receipt, count } = inbox.state else {
            return Err(stale());
        };
        if receipt != sent.0 {
            return Err(stale());
        }
        inbox.state = State::Unread {
            receipt,
            count,
            attempt: turn.key(),
        };
        Ok(())
    }

    /// Consume exactly the confirmed prefix or return a definitively
    /// dropped prefix to the queue. A new send needs a new claim.
    ///
    /// # Errors
    /// Refuses stopped parents, stale attempts, cross-parent and duplicate receipts.
    pub fn confirm_read(
        &mut self,
        parent: u64,
        turn: TaskTurn,
        sent: Receipt,
        evidence: Consumption,
    ) -> Result<()> {
        let inbox = self.receiving(parent, turn)?;
        let State::Unread {
            receipt,
            count,
            attempt,
        } = inbox.state
        else {
            return Err(stale());
        };
        if receipt != sent.0 || attempt != turn.key() {
            return Err(stale());
        }
        if evidence == Consumption::Read {
            inbox.consume(count);
        }
        inbox.state = State::Idle;
        Ok(())
    }
}
