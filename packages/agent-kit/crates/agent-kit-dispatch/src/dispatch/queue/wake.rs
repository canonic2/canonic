//! Withdraw a superseded, never-started automation message without
//! replacing the outcome of the turn that did run. Keep the host's
//! event identities, question IDs and draft bodies in its own store.

use super::{Schedule, stale};
use crate::relay::{Result, error};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Automation,
    DelegatedQuestion,
}

/// Save with the exact draft, including every trigger in a combined batch.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ticket {
    draft: u64,
    source: Source,
    pub(super) nonce: [u8; 16],
}

impl Ticket {
    #[must_use]
    pub fn draft(self) -> u64 {
        self.draft
    }

    #[must_use]
    pub fn source(self) -> Source {
        self.source
    }
}

/// Host classification of finished runs in creation order. Use the
/// same clock for execution and cancellation. A user cancellation of
/// a queued draft retains its actual time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    Executed(u64),
    CancelledBeforeStart(u64),
    /// For example, successful idle compaction without a visible turn.
    Silent,
}

/// Select the latest presented result. A never-started cancellation
/// can replace the last visible run only if it ended later. Ignore
/// maintenance and preserve earlier user cancellations on a stale wake.
#[must_use]
pub fn latest(history: &[End]) -> Option<usize> {
    let mut visible = None;
    let mut cancelled = None;
    for (index, &end) in history.iter().enumerate() {
        match end {
            End::Executed(time) => {
                visible = Some((time, index));
                cancelled = None;
            }
            End::CancelledBeforeStart(time) => {
                cancelled = cancelled.max(Some((time, index)));
            }
            End::Silent => {}
        }
    }
    match (visible, cancelled) {
        (Some((time, index)), Some((later, _))) if later <= time => Some(index),
        (_, Some((_, index))) | (Some((_, index)), None) => Some(index),
        (None, None) => None,
    }
}

impl Schedule {
    /// Reserve a wake at the back without releasing any holds. Upgrade
    /// schedule readers to version 5 before using this operation.
    ///
    /// # Errors
    /// Refuses an archived schedule, ID exhaustion or unavailable entropy.
    pub fn enqueue_wake(&mut self, route: u64, source: Source) -> Result<Ticket> {
        let mut nonce = [0; 16];
        getrandom::fill(&mut nonce)
            .map_err(|_| error("agent_receipt", "Cannot issue wake receipt"))?;
        let draft = self.enqueue(route)?;
        let ticket = Ticket {
            draft,
            source,
            nonce,
        };
        self.items.back_mut().ok_or_else(stale)?.wake = Some(ticket);
        Ok(ticket)
    }

    /// Withdraw only after all constituent notices have become obsolete
    /// or the original question is no longer open. Persist the returned
    /// cancellation with this schedule in the same host transaction.
    /// For a user removal use ordinary [`Self::remove`] and the actual time.
    ///
    /// # Errors
    /// Refuses foreign, stale, already claimed or unsettled steer receipts.
    pub fn withdraw_wake(&mut self, ticket: Ticket, history: &[End], now_ms: u64) -> Result<End> {
        let index = self.available(ticket.draft).ok_or_else(stale)?;
        if self.items[index].wake != Some(ticket) {
            return Err(stale());
        }
        let anchor = history.iter().rev().find_map(|end| match end {
            End::Executed(time) => Some(*time),
            End::Silent | End::CancelledBeforeStart(_) => None,
        });
        self.items.remove(index);
        Ok(End::CancelledBeforeStart(anchor.unwrap_or(now_ms)))
    }
}
