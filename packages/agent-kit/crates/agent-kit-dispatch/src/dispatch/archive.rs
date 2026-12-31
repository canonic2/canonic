//! Archive a reviewed thread without treating a stop request as completion.
//! The host serializes admission and cancellation, persists the change before
//! sending stops and checks other users before releasing a native session.
use super::{
    Draft, Record, Thread, busy,
    queue::{Item, Schedule},
    stale,
};
use crate::relay::{Result, error};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

pub(super) fn version(archived: bool) -> u8 {
    if archived { 2 } else { 1 }
}

fn key() -> Result<[u8; 16]> {
    let mut value = [0; 16];
    getrandom::fill(&mut value)
        .map_err(|_| error("agent_receipt", "Cannot issue archive receipt"))?;
    Ok(value)
}

/// Share only between threads explicitly included in one archive operation.
/// Restoring a parent need not reopen an independently archived side chat.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Group([u8; 16]);

impl Group {
    /// # Errors
    /// Fails if the OS cannot supply an operation identity.
    pub fn new() -> Result<Self> {
        Ok(Self(key()?))
    }
}

/// Unique to one member of a group. Persist with native cleanup work.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ticket([u8; 16]);

/// Persisted stop intent. Confirmation means the host observed all required
/// cleanup, including any command or approval still running on this thread.
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Status {
    pub group: Group,
    pub ticket: Ticket,
    #[serde(deserialize_with = "Option::deserialize")]
    pub turn: Option<u64>,
    pub confirmed: bool,
    scheduled: bool,
}

impl Status {
    pub(super) fn schedule(self) -> Option<Ticket> {
        self.scheduled.then_some(self.ticket)
    }

    pub(super) fn matches(self, high: u64, last: u64) -> bool {
        self.turn.is_none_or(|id| id == high && id > last)
    }
}

/// Choose the scope explicitly. For self-archive the host must also check
/// children, unread results, background work and queued external events.
#[derive(Clone, Copy)]
pub enum Request {
    /// Cancel queued work only if no provider turn has been claimed.
    Idle,
    /// Stop this precise starting or running attempt, never its successor.
    Stop(u64),
    /// Wait for a specific settled turn with no queued follow-ups.
    After(u64),
}

/// Withdrawn work, for private reconciliation. Save anything needed after
/// restart separately. The journal never treats interrupted input as sent.
pub struct Withdrawn<S> {
    pub ticket: Ticket,
    pub interrupted: Option<Record>,
    pub continuation: Option<S>,
    pub drafts: VecDeque<Draft>,
    pub scheduled: VecDeque<Item>,
}

impl<S> Thread<S> {
    /// Read the intent after restart. Reconcile an unconfirmed ticket with
    /// the provider before deciding whether another stop is necessary.
    #[must_use]
    pub fn archive_status(&self) -> Option<Status> {
        self.archive
    }

    /// Withdraw local work in one change. Pass the thread's schedule, if
    /// any. Persist the journal, schedule, withdrawals and cleanup together.
    /// Stop active native work separately and confirm only after it settles.
    ///
    /// # Errors
    /// Refuses duplicate requests, a changed attempt, pending maintenance or
    /// an automatic archive with queued work. Failure preserves all work.
    pub fn begin_archive(
        &mut self,
        group: Group,
        request: Request,
        schedule: Option<&mut Schedule>,
    ) -> Result<Withdrawn<S>> {
        if self.archive.is_some()
            || schedule.as_ref().is_some_and(|q| {
                q.archive.is_some() || q.pending().is_some() || q.compaction().is_some()
            })
        {
            return Err(busy());
        }
        if schedule
            .as_ref()
            .and_then(|q| q.limit())
            .is_some_and(|(id, _)| id != self.next || self.history.last().map(|r| r.id) != Some(id))
        {
            return Err(stale());
        }
        let turn = self.active.as_ref().map(|a| a.record.id);
        match request {
            Request::Stop(id) => {
                self.current(id)?;
            }
            Request::Idle | Request::After(_) if turn.is_some() => return Err(busy()),
            Request::After(id) => {
                if id != self.next || self.history.last().map(|r| r.id) != Some(id) {
                    return Err(stale());
                }
                if !self.queue.is_empty()
                    || self
                        .guest
                        .as_ref()
                        .is_some_and(|share| share.has_requests())
                    || schedule
                        .as_ref()
                        .is_some_and(|q| q.items().next().is_some())
                {
                    return Err(busy());
                }
            }
            Request::Idle => {}
        }
        let ticket = Ticket(key()?);
        self.guest = None;
        self.archive = Some(Status {
            group,
            ticket,
            turn,
            confirmed: false,
            scheduled: schedule.is_some(),
        });
        Ok(Withdrawn {
            ticket,
            interrupted: self.active.take().map(|a| a.record),
            continuation: self.continuation.take().map(|(_, s)| s),
            drafts: std::mem::take(&mut self.queue),
            scheduled: schedule.map_or_default(|q| q.freeze(ticket)),
        })
    }

    /// Record the host's confirmation of native settlement or proof that
    /// the withdrawn launch never reached the provider.
    ///
    /// # Errors
    /// Refuses a stale, foreign or duplicate acknowledgement.
    pub fn confirm_archive(&mut self, ticket: Ticket) -> Result<()> {
        let current = self
            .archive
            .as_mut()
            .filter(|a| a.ticket == ticket && !a.confirmed)
            .ok_or_else(stale)?;
        current.confirmed = true;
        Ok(())
    }

    /// Reopen only a confirmed member of this operation. Previously queued
    /// drafts and interrupted attempts are never replayed. A quota gate
    /// remains in place. Persist both states atomically.
    ///
    /// # Errors
    /// Refuses another operation, outstanding work, an unmatched schedule
    /// or raw drafts inserted after the archive began.
    pub fn restore_archive(&mut self, group: Group, schedule: Option<&mut Schedule>) -> Result<()> {
        let status = self
            .archive
            .filter(|a| a.confirmed && a.group == group)
            .ok_or_else(stale)?;
        if !self.queue.is_empty() {
            return Err(busy());
        }
        match (status.schedule(), schedule) {
            (Some(ticket), Some(q)) if q.archive == Some(ticket) => q.archive = None,
            (None, None) => {}
            _ => return Err(stale()),
        }
        self.archive = None;
        Ok(())
    }
}
